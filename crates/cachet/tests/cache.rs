// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Integration tests for Cache API.

#![cfg(feature = "memory")]

// Integration binaries link the library with `cfg(test)` false, so the crate-root
// tracing initialization does not run here. Install it directly. See docs/tracing-tests.md.
testing::init_tracing!();

use std::future::ready;

use cachet::{Cache, CacheEntry, Error, InsertOutcome, InsertPolicy};
use cachet_tier::MockCache;
use tick::Clock;

#[cfg_attr(
    miri,
    ignore = "Moka enters crossbeam-epoch operations rejected by Miri Stacked Borrows; native and cargo careful runs cover backing-cache behavior"
)]
#[test]
fn builder_creates_cache() {
    let clock = Clock::new_frozen();
    let cache: Cache<String, String> = Cache::builder(clock).memory().build();

    assert!(!cache.name().is_empty());
}

#[cfg_attr(
    miri,
    ignore = "Moka enters crossbeam-epoch operations rejected by Miri Stacked Borrows; native and cargo careful runs cover backing-cache behavior"
)]
#[test]
fn name_returns_non_empty_string() {
    let clock = Clock::new_frozen();
    let cache = Cache::builder::<String, i32>(clock).memory().build();

    let name = cache.name();
    assert!(!name.is_empty());
}

#[cfg_attr(
    miri,
    ignore = "Moka enters crossbeam-epoch operations rejected by Miri Stacked Borrows; native and cargo careful runs cover backing-cache behavior"
)]
#[test]
fn clock_returns_reference() {
    let clock = Clock::new_frozen();
    let cache = Cache::builder::<String, i32>(clock).memory().build();

    let clock_ref = cache.clock();
    // Verify we can use the clock
    let _ = clock_ref.instant();
}

#[cfg_attr(
    miri,
    ignore = "Moka enters crossbeam-epoch operations rejected by Miri Stacked Borrows; native and cargo careful runs cover backing-cache behavior"
)]
#[test]
fn get_insert_operations() {
    futures::executor::block_on(async {
        let clock = Clock::new_frozen();
        let cache = Cache::builder::<String, i32>(clock).memory().build();

        let key = "test_key".to_string();

        assert!(cache.get(&key).await.unwrap().is_none());

        cache.insert(key.clone(), CacheEntry::new(42)).await.unwrap();

        let entry = cache.get(&key).await.unwrap().expect("entry should exist");
        assert_eq!(*entry.value(), 42);
    });
}

#[cfg_attr(
    miri,
    ignore = "Moka enters crossbeam-epoch operations rejected by Miri Stacked Borrows; native and cargo careful runs cover backing-cache behavior"
)]
#[test]
fn invalidate_removes_entry() {
    futures::executor::block_on(async {
        let clock = Clock::new_frozen();
        let cache = Cache::builder::<String, i32>(clock).memory().build();

        let key = "key".to_string();

        cache.insert(key.clone(), CacheEntry::new(42)).await.unwrap();
        assert!(cache.get(&key).await.unwrap().is_some());

        cache.invalidate(&key).await.unwrap();
        assert!(cache.get(&key).await.unwrap().is_none());
    });
}

#[cfg_attr(
    miri,
    ignore = "Moka enters crossbeam-epoch operations rejected by Miri Stacked Borrows; native and cargo careful runs cover backing-cache behavior"
)]
#[test]
fn contains_checks_existence() {
    futures::executor::block_on(async {
        let clock = Clock::new_frozen();
        let cache = Cache::builder::<String, i32>(clock).memory().build();

        let key = "key".to_string();

        assert!(!cache.contains(&key).await.unwrap());

        cache.insert(key.clone(), CacheEntry::new(42)).await.unwrap();

        assert!(cache.contains(&key).await.unwrap());
    });
}

#[cfg_attr(
    miri,
    ignore = "Moka enters crossbeam-epoch operations rejected by Miri Stacked Borrows; native and cargo careful runs cover backing-cache behavior"
)]
#[test]
fn clear_removes_all_entries() {
    futures::executor::block_on(async {
        let clock = Clock::new_frozen();
        let cache = Cache::builder::<String, i32>(clock).memory().build();

        cache.insert("k1".to_string(), CacheEntry::new(1)).await.unwrap();
        cache.insert("k2".to_string(), CacheEntry::new(2)).await.unwrap();

        // Verify entries exist before clearing
        assert!(cache.get(&"k1".to_string()).await.unwrap().is_some());
        assert!(cache.get(&"k2".to_string()).await.unwrap().is_some());

        cache.clear().await.unwrap();

        assert!(cache.get(&"k1".to_string()).await.unwrap().is_none());
        assert!(cache.get(&"k2".to_string()).await.unwrap().is_none());
    });
}

#[test]
fn len_returns_correct_count() {
    futures::executor::block_on(async {
        // Use MockCache (HashMap-backed) for immediate consistency of len()
        let clock = Clock::new_frozen();
        let cache = Cache::builder(clock).storage(MockCache::<String, i32>::new()).build();

        assert_eq!(cache.len().await.unwrap(), 0);

        cache.insert("key".to_string(), CacheEntry::new(42)).await.unwrap();

        assert_eq!(cache.len().await.unwrap(), 1);
    });
}

#[test]
fn is_empty_returns_true_if_empty() {
    futures::executor::block_on(async {
        let clock = Clock::new_frozen();
        let cache = Cache::builder(clock).storage(MockCache::<String, i32>::new()).build();

        assert!(cache.is_empty().await.unwrap());

        cache.insert("key".to_string(), CacheEntry::new(42)).await.unwrap();

        assert!(!cache.is_empty().await.unwrap());
    });
}

#[cfg_attr(
    miri,
    ignore = "Moka enters crossbeam-epoch operations rejected by Miri Stacked Borrows; native and cargo careful runs cover backing-cache behavior"
)]
#[test]
fn get_or_insert_returns_cached() {
    futures::executor::block_on(async {
        let clock = Clock::new_frozen();
        let cache = Cache::builder::<String, i32>(clock).memory().build();

        let key = "key".to_string();

        let entry = cache.get_or_insert(&key, || async { 42 }).await.unwrap();
        assert_eq!(*entry.value(), 42);

        let entry = cache.get_or_insert(&key, || async { 100 }).await.unwrap();
        assert_eq!(*entry.value(), 42);
    });
}

#[cfg_attr(
    miri,
    ignore = "Moka enters crossbeam-epoch operations rejected by Miri Stacked Borrows; native and cargo careful runs cover backing-cache behavior"
)]
#[test]
fn try_get_or_insert_success() {
    futures::executor::block_on(async {
        let clock = Clock::new_frozen();
        let cache = Cache::builder::<String, i32>(clock).memory().build();

        let key = "key".to_string();

        let entry = cache.try_get_or_insert(&key, || async { Ok::<_, Error>(42) }).await.unwrap();
        assert_eq!(*entry.value(), 42);

        // Verify caching: second call should return cached value, not 100
        let entry = cache.try_get_or_insert(&key, || async { Ok::<_, Error>(100) }).await.unwrap();
        assert_eq!(*entry.value(), 42);
    });
}

#[cfg_attr(
    miri,
    ignore = "Moka enters crossbeam-epoch operations rejected by Miri Stacked Borrows; native and cargo careful runs cover backing-cache behavior"
)]
#[test]
fn try_get_or_insert_error() {
    futures::executor::block_on(async {
        let clock = Clock::new_frozen();
        let cache = Cache::builder::<String, i32>(clock).memory().build();

        let key = "key".to_string();

        let result: Result<CacheEntry<i32>, Error> = cache
            .try_get_or_insert(&key, || async { Err(Error::from_message("test error")) })
            .await;

        result.expect_err("factory error should propagate");
    });
}

#[cfg_attr(
    miri,
    ignore = "Moka enters crossbeam-epoch operations rejected by Miri Stacked Borrows; native and cargo careful runs cover backing-cache behavior"
)]
#[test]
fn stampede_protection_returns_cached() {
    futures::executor::block_on(async {
        let clock = Clock::new_frozen();
        let cache = Cache::builder::<String, i32>(clock).memory().stampede_protection().build();

        let key = "key".to_string();

        let result = cache.get(&key).await.unwrap();
        assert!(result.is_none());

        cache.insert(key.clone(), CacheEntry::new(42)).await.unwrap();
        let entry = cache.get(&key).await.unwrap().expect("entry should exist");
        assert_eq!(*entry.value(), 42);
    });
}

#[cfg_attr(
    miri,
    ignore = "Moka enters crossbeam-epoch operations rejected by Miri Stacked Borrows; native and cargo careful runs cover backing-cache behavior"
)]
#[test]
fn stampede_protection_invalidate() {
    futures::executor::block_on(async {
        let clock = Clock::new_frozen();
        let cache = Cache::builder::<String, i32>(clock).memory().stampede_protection().build();

        let key = "key".to_string();
        cache.insert(key.clone(), CacheEntry::new(42)).await.unwrap();
        assert!(cache.get(&key).await.unwrap().is_some());

        cache.invalidate(&key).await.unwrap();
        assert!(cache.get(&key).await.unwrap().is_none());
    });
}

#[cfg_attr(
    miri,
    ignore = "Moka enters crossbeam-epoch operations rejected by Miri Stacked Borrows; native and cargo careful runs cover backing-cache behavior"
)]
#[test]
fn stampede_protection_get_or_insert() {
    futures::executor::block_on(async {
        let clock = Clock::new_frozen();
        let cache = Cache::builder::<String, i32>(clock).memory().stampede_protection().build();

        let key = "key".to_string();

        let entry = cache.get_or_insert(&key, || async { 42 }).await.unwrap();
        assert_eq!(*entry.value(), 42);

        // Second call returns cached value
        let entry = cache.get_or_insert(&key, || async { 100 }).await.unwrap();
        assert_eq!(*entry.value(), 42);
    });
}

#[cfg_attr(
    miri,
    ignore = "Moka enters crossbeam-epoch operations rejected by Miri Stacked Borrows; native and cargo careful runs cover backing-cache behavior"
)]
#[test]
fn stampede_protection_try_get_or_insert_success() {
    futures::executor::block_on(async {
        let clock = Clock::new_frozen();
        let cache = Cache::builder::<String, i32>(clock).memory().stampede_protection().build();

        let key = "key".to_string();

        let entry = cache.try_get_or_insert(&key, || async { Ok::<_, Error>(42) }).await.unwrap();
        assert_eq!(*entry.value(), 42);

        // Cached on second call
        let entry = cache.try_get_or_insert(&key, || async { Ok::<_, Error>(100) }).await.unwrap();
        assert_eq!(*entry.value(), 42);
    });
}

#[cfg_attr(
    miri,
    ignore = "Moka enters crossbeam-epoch operations rejected by Miri Stacked Borrows; native and cargo careful runs cover backing-cache behavior"
)]
#[test]
fn stampede_protection_try_get_or_insert_error() {
    futures::executor::block_on(async {
        let clock = Clock::new_frozen();
        let cache = Cache::builder::<String, i32>(clock).memory().stampede_protection().build();

        let key = "key".to_string();

        let result: Result<CacheEntry<i32>, Error> = cache
            .try_get_or_insert(&key, || async { Err(Error::from_message("test error")) })
            .await;

        result.expect_err("factory error should propagate through stampede protection");
    });
}

#[cfg_attr(
    miri,
    ignore = "Moka enters crossbeam-epoch operations rejected by Miri Stacked Borrows; native and cargo careful runs cover backing-cache behavior"
)]
#[test]
fn stampede_protection_optionally_get_or_insert_some() {
    futures::executor::block_on(async {
        let clock = Clock::new_frozen();
        let cache = Cache::builder::<String, i32>(clock).memory().stampede_protection().build();

        let key = "key".to_string();

        let entry = cache.optionally_get_or_insert(&key, || async { Some(42) }).await.unwrap();
        assert_eq!(*entry.unwrap().value(), 42);

        // Cached on second call
        let entry = cache.optionally_get_or_insert(&key, || async { Some(100) }).await.unwrap();
        assert_eq!(*entry.unwrap().value(), 42);
    });
}

#[cfg_attr(
    miri,
    ignore = "Moka enters crossbeam-epoch operations rejected by Miri Stacked Borrows; native and cargo careful runs cover backing-cache behavior"
)]
#[test]
fn stampede_protection_optionally_get_or_insert_none() {
    futures::executor::block_on(async {
        let clock = Clock::new_frozen();
        let cache = Cache::builder::<String, i32>(clock).memory().stampede_protection().build();

        let key = "key".to_string();

        // None result is not cached
        let result = cache.optionally_get_or_insert(&key, || async { None::<i32> }).await.unwrap();
        assert!(result.is_none());

        // Not cached, so second call still invokes factory
        let result = cache.optionally_get_or_insert(&key, || async { Some(42) }).await.unwrap();
        assert_eq!(*result.unwrap().value(), 42);
    });
}

#[cfg_attr(
    miri,
    ignore = "Moka enters crossbeam-epoch operations rejected by Miri Stacked Borrows; native and cargo careful runs cover backing-cache behavior"
)]
#[test]
fn optionally_get_or_insert_none_not_cached() {
    futures::executor::block_on(async {
        let clock = Clock::new_frozen();
        let cache = Cache::builder::<String, i32>(clock).memory().build();

        let key = "key".to_string();

        // None result is not cached
        let result = cache.optionally_get_or_insert(&key, || async { None::<i32> }).await.unwrap();
        assert!(result.is_none());

        // Not cached, so second call still invokes factory
        let result = cache.optionally_get_or_insert(&key, || async { Some(42) }).await.unwrap();
        assert_eq!(*result.unwrap().value(), 42);
    });
}

#[cfg_attr(
    miri,
    ignore = "Moka enters crossbeam-epoch operations rejected by Miri Stacked Borrows; native and cargo careful runs cover backing-cache behavior"
)]
#[test]
fn optionally_get_or_insert_hit_returns_cached() {
    futures::executor::block_on(async {
        let clock = Clock::new_frozen();
        let cache = Cache::builder::<String, i32>(clock).memory().build();

        let key = "key".to_string();
        cache.insert(key.clone(), CacheEntry::new(99)).await.unwrap();

        // Should return cached value without calling factory
        let result = cache.optionally_get_or_insert(&key, || async { Some(42) }).await.unwrap();
        assert_eq!(*result.unwrap().value(), 99);
    });
}

// =============================================================================
// Thread Safety Tests (per O-ABSTRACTIONS-SEND-SYNC guideline)
// =============================================================================

/// Verifies that Cache with `InMemoryCache` storage is Send.
#[test]
fn cache_with_memory_is_send() {
    fn assert_send<T: Send>() {}
    assert_send::<Cache<String, i32>>();
}

/// Verifies that Cache with `InMemoryCache` storage is Sync.
#[test]
fn cache_with_memory_is_sync() {
    fn assert_sync<T: Sync>() {}
    assert_sync::<Cache<String, i32>>();
}

// =============================================================================
// get_or_insert_with tests
// =============================================================================

#[cfg_attr(
    miri,
    ignore = "Moka enters crossbeam-epoch operations rejected by Miri Stacked Borrows; native and cargo careful runs cover backing-cache behavior"
)]
#[test]
fn get_or_insert_with_computes_and_caches() {
    futures::executor::block_on(async {
        let clock = Clock::new_frozen();
        let cache = Cache::builder::<String, i32>(clock).memory().build();

        let key = "key".to_string();

        let entry = cache
            .get_or_insert_with(&key, || async { CacheEntry::expires_after(42, std::time::Duration::from_mins(5)) })
            .await
            .unwrap();
        assert_eq!(*entry.value(), 42);
        assert_eq!(entry.ttl(), Some(std::time::Duration::from_mins(5)));

        // Second call returns cached value, not the new closure result
        let entry = cache.get_or_insert_with(&key, || async { CacheEntry::new(100) }).await.unwrap();
        assert_eq!(*entry.value(), 42);
    });
}

#[cfg_attr(
    miri,
    ignore = "Moka enters crossbeam-epoch operations rejected by Miri Stacked Borrows; native and cargo careful runs cover backing-cache behavior"
)]
#[test]
fn get_or_insert_with_preserves_per_entry_ttl() {
    futures::executor::block_on(async {
        let clock = Clock::new_frozen();
        let cache = Cache::builder::<String, i32>(clock).memory().build();

        let key = "key".to_string();
        let ttl = std::time::Duration::from_mins(1);

        let entry = cache
            .get_or_insert_with(&key, || async { CacheEntry::expires_after(7, ttl) })
            .await
            .unwrap();

        assert_eq!(*entry.value(), 7);
        assert_eq!(entry.ttl(), Some(ttl));
    });
}

#[cfg_attr(
    miri,
    ignore = "Moka enters crossbeam-epoch operations rejected by Miri Stacked Borrows; native and cargo careful runs cover backing-cache behavior"
)]
#[test]
fn or_insert_family_populates_cached_at_on_miss() {
    futures::executor::block_on(async {
        let clock = Clock::new_frozen();
        let now = clock.system_time();
        let cache = Cache::builder::<String, i32>(clock).memory().build();

        let entry = cache.get_or_insert(&"a".to_string(), || async { 1 }).await.unwrap();
        assert_eq!(entry.cached_at(), Some(now));

        let entry = cache
            .get_or_insert_with(&"b".to_string(), || async { CacheEntry::new(2) })
            .await
            .unwrap();
        assert_eq!(entry.cached_at(), Some(now));

        let entry = cache
            .try_get_or_insert(&"c".to_string(), || async { Ok::<_, Error>(3) })
            .await
            .unwrap();
        assert_eq!(entry.cached_at(), Some(now));

        let entry = cache
            .try_get_or_insert_with(&"d".to_string(), || async { Ok::<_, Error>(CacheEntry::new(4)) })
            .await
            .unwrap();
        assert_eq!(entry.cached_at(), Some(now));

        let entry = cache
            .optionally_get_or_insert(&"e".to_string(), || async { Some(5) })
            .await
            .unwrap()
            .unwrap();
        assert_eq!(entry.cached_at(), Some(now));
    });
}

#[cfg_attr(
    miri,
    ignore = "Moka enters crossbeam-epoch operations rejected by Miri Stacked Borrows; native and cargo careful runs cover backing-cache behavior"
)]
#[test]
fn or_insert_family_does_not_stamp_when_policy_rejects() {
    futures::executor::block_on(async {
        let clock = Clock::new_frozen();
        let cache = Cache::builder::<String, i32>(clock)
            .memory()
            .insert_policy(InsertPolicy::never())
            .build();

        let entry = cache.get_or_insert("a", || async { 1 }).await.unwrap();
        assert_eq!(entry.cached_at(), None);

        let entry = cache.get_or_insert_with("b", || async { CacheEntry::new(2) }).await.unwrap();
        assert_eq!(entry.cached_at(), None);

        let entry = cache.try_get_or_insert("c", || async { Ok::<_, Error>(3) }).await.unwrap();
        assert_eq!(entry.cached_at(), None);

        let entry = cache
            .try_get_or_insert_with("d", || async { Ok::<_, Error>(CacheEntry::new(4)) })
            .await
            .unwrap();
        assert_eq!(entry.cached_at(), None);

        let entry = cache.optionally_get_or_insert("e", || async { Some(5) }).await.unwrap().unwrap();
        assert_eq!(entry.cached_at(), None);

        for key in ["a", "b", "c", "d", "e"] {
            assert!(cache.get(key).await.unwrap().is_none());
        }
    });
}

#[cfg_attr(
    miri,
    ignore = "Moka enters crossbeam-epoch operations rejected by Miri Stacked Borrows; native and cargo careful runs cover backing-cache behavior"
)]
#[test]
fn rejected_insert_preserves_caller_cached_at() {
    futures::executor::block_on(async {
        let clock = Clock::new_frozen();
        let cached_at = clock.system_time() - std::time::Duration::from_secs(30);
        let cache = Cache::builder::<String, i32>(clock)
            .memory()
            .insert_policy(InsertPolicy::never())
            .build();

        let entry = cache
            .get_or_insert_with("key", || async {
                let mut entry = CacheEntry::new(42);
                entry.ensure_cached_at(cached_at);
                entry
            })
            .await
            .unwrap();

        assert_eq!(entry.cached_at(), Some(cached_at));
        assert!(cache.get("key").await.unwrap().is_none());
    });
}

#[cfg_attr(
    miri,
    ignore = "Moka enters crossbeam-epoch operations rejected by Miri Stacked Borrows; native and cargo careful runs cover backing-cache behavior"
)]
#[test]
fn accepted_insert_returns_stored_timestamp() {
    futures::executor::block_on(async {
        let clock = Clock::new_frozen();
        let cache = Cache::builder::<String, i32>(clock).memory().build();

        let returned = cache.get_or_insert_with("key", || async { CacheEntry::new(42) }).await.unwrap();
        let stored = cache.get("key").await.unwrap().unwrap();

        assert_eq!(returned.cached_at(), stored.cached_at());
    });
}

#[cfg_attr(
    miri,
    ignore = "Moka enters crossbeam-epoch operations rejected by Miri Stacked Borrows; native and cargo careful runs cover backing-cache behavior"
)]
#[test]
fn stampede_protection_get_or_insert_with() {
    futures::executor::block_on(async {
        let clock = Clock::new_frozen();
        let cache = Cache::builder::<String, i32>(clock).memory().stampede_protection().build();

        let key = "key".to_string();

        let entry = cache
            .get_or_insert_with(&key, || async { CacheEntry::expires_after(42, std::time::Duration::from_mins(2)) })
            .await
            .unwrap();
        assert_eq!(*entry.value(), 42);

        // Second call returns cached value
        let entry = cache.get_or_insert_with(&key, || async { CacheEntry::new(100) }).await.unwrap();
        assert_eq!(*entry.value(), 42);
    });
}

// =============================================================================
// try_get_or_insert_with tests
// =============================================================================

#[cfg_attr(
    miri,
    ignore = "Moka enters crossbeam-epoch operations rejected by Miri Stacked Borrows; native and cargo careful runs cover backing-cache behavior"
)]
#[test]
fn try_get_or_insert_with_success() {
    futures::executor::block_on(async {
        let clock = Clock::new_frozen();
        let cache = Cache::builder::<String, i32>(clock).memory().build();

        let key = "key".to_string();
        let ttl = std::time::Duration::from_mins(10);

        let entry = cache
            .try_get_or_insert_with(&key, || async { Ok::<_, Error>(CacheEntry::expires_after(42, ttl)) })
            .await
            .unwrap();
        assert_eq!(*entry.value(), 42);
        assert_eq!(entry.ttl(), Some(ttl));

        // Cached on second call
        let entry = cache
            .try_get_or_insert_with(&key, || async { Ok::<_, Error>(CacheEntry::new(100)) })
            .await
            .unwrap();
        assert_eq!(*entry.value(), 42);
    });
}

#[cfg_attr(
    miri,
    ignore = "Moka enters crossbeam-epoch operations rejected by Miri Stacked Borrows; native and cargo careful runs cover backing-cache behavior"
)]
#[test]
fn try_get_or_insert_with_error_not_cached() {
    futures::executor::block_on(async {
        let clock = Clock::new_frozen();
        let cache = Cache::builder::<String, i32>(clock).memory().build();

        let key = "key".to_string();

        let result: Result<CacheEntry<i32>, Error> = cache
            .try_get_or_insert_with(&key, || async { Err(Error::from_message("computation failed")) })
            .await;
        result.expect_err("error should propagate");

        // Not cached — second call with success should work
        let entry = cache
            .try_get_or_insert_with(&key, || async { Ok::<_, Error>(CacheEntry::new(99)) })
            .await
            .unwrap();
        assert_eq!(*entry.value(), 99);
    });
}

#[cfg_attr(
    miri,
    ignore = "Moka enters crossbeam-epoch operations rejected by Miri Stacked Borrows; native and cargo careful runs cover backing-cache behavior"
)]
#[test]
fn stampede_protection_try_get_or_insert_with_success() {
    futures::executor::block_on(async {
        let clock = Clock::new_frozen();
        let cache = Cache::builder::<String, i32>(clock).memory().stampede_protection().build();

        let key = "key".to_string();

        let entry = cache
            .try_get_or_insert_with(&key, || async {
                Ok::<_, Error>(CacheEntry::expires_after(42, std::time::Duration::from_mins(1)))
            })
            .await
            .unwrap();
        assert_eq!(*entry.value(), 42);

        // Cached on second call
        let entry = cache
            .try_get_or_insert_with(&key, || async { Ok::<_, Error>(CacheEntry::new(100)) })
            .await
            .unwrap();
        assert_eq!(*entry.value(), 42);
    });
}

#[cfg_attr(
    miri,
    ignore = "Moka enters crossbeam-epoch operations rejected by Miri Stacked Borrows; native and cargo careful runs cover backing-cache behavior"
)]
#[test]
fn stampede_protection_try_get_or_insert_with_error() {
    futures::executor::block_on(async {
        let clock = Clock::new_frozen();
        let cache = Cache::builder::<String, i32>(clock).memory().stampede_protection().build();

        let key = "key".to_string();

        let result: Result<CacheEntry<i32>, Error> = cache
            .try_get_or_insert_with(&key, || async { Err(Error::from_message("test error")) })
            .await;
        result.expect_err("error should propagate through stampede protection");
    });
}

/// Verifies that `CacheEntry` is Send.
#[test]
fn cache_entry_is_send() {
    fn assert_send<T: Send>() {}
    assert_send::<CacheEntry<i32>>();
    assert_send::<CacheEntry<String>>();
}

/// Verifies that `CacheEntry` is Sync.
#[test]
fn cache_entry_is_sync() {
    fn assert_sync<T: Sync>() {}
    assert_sync::<CacheEntry<i32>>();
    assert_sync::<CacheEntry<String>>();
}

/// Verifies that Error is Send.
#[test]
fn error_is_send() {
    fn assert_send<T: Send>() {}
    assert_send::<Error>();
}

/// Verifies that Error is Sync.
#[test]
fn error_is_sync() {
    fn assert_sync<T: Sync>() {}
    assert_sync::<Error>();
}

/// Verifies that with stampede protection, storage errors are propagated (not hidden).
#[test]
fn stampede_protection_propagates_storage_errors() {
    futures::executor::block_on(async {
        use cachet_tier::{CacheOp, MockCache};

        let clock = Clock::new_frozen();
        let mock = MockCache::<String, i32>::new();
        mock.fail_when(|op| matches!(op, CacheOp::Get(_)));

        let cache = Cache::builder(clock).storage(mock).stampede_protection().build();

        let result: Result<Option<CacheEntry<i32>>, Error> = cache.get(&"key".to_string()).await;
        assert!(result.is_err(), "storage error should propagate through stampede protection");
    });
}

/// Verifies that with stampede protection, panics are converted to errors (not hidden as misses).
#[test]
fn stampede_protection_converts_panic_to_error() {
    futures::executor::block_on(async {
        use std::sync::Arc;
        use std::sync::atomic::{AtomicBool, Ordering};

        use cachet::CacheTier;
        use uniflight::LeaderPanicked;

        /// A cache tier that panics on the first get.
        #[derive(Clone)]
        struct PanickingCache {
            panicked: Arc<AtomicBool>,
        }

        impl CacheTier<String, i32> for PanickingCache {
            fn get(&self, _key: &String) -> impl Future<Output = Result<Option<CacheEntry<i32>>, Error>> + Send {
                assert!(self.panicked.swap(true, Ordering::SeqCst), "simulated panic in cache tier");
                ready(Ok(None))
            }

            fn insert(&self, _key: String, _entry: CacheEntry<i32>) -> impl Future<Output = Result<InsertOutcome, Error>> + Send {
                ready(Ok(InsertOutcome::Accepted))
            }

            fn invalidate(&self, _key: &String) -> impl Future<Output = Result<(), Error>> + Send {
                ready(Ok(()))
            }

            fn clear(&self) -> impl Future<Output = Result<(), Error>> + Send {
                ready(Ok(()))
            }
        }

        let clock = Clock::new_frozen();
        let storage = PanickingCache {
            panicked: Arc::new(AtomicBool::new(false)),
        };
        let cache = Cache::builder(clock).storage(storage).stampede_protection().build();

        let result = cache.get(&"key".to_string()).await;

        // Should be an error, not Ok(None)
        let err = result.expect_err("panic should be converted to error, not hidden as cache miss");

        // The error should wrap a LeaderPanicked error
        assert!(err.is_source::<LeaderPanicked>(), "error should wrap LeaderPanicked, got: {err}");

        // The panic message should be extractable
        let panicked = err.source_as::<LeaderPanicked>().expect("should extract LeaderPanicked");
        assert!(
            panicked.message().contains("simulated panic"),
            "panic message should be preserved: {}",
            panicked.message()
        );
    });
}

#[cfg_attr(
    miri,
    ignore = "Moka enters crossbeam-epoch operations rejected by Miri Stacked Borrows; native and cargo careful runs cover backing-cache behavior"
)]
#[test]
fn stampede_protection_invalidate_removes_entry() {
    futures::executor::block_on(async {
        let clock = Clock::new_frozen();
        let cache = Cache::builder::<String, i32>(clock).memory().stampede_protection().build();

        let key = "key".to_string();
        cache.insert(key.clone(), CacheEntry::new(42)).await.unwrap();
        assert!(cache.get(&key).await.unwrap().is_some());

        cache.invalidate(&key).await.unwrap();
        assert!(cache.get(&key).await.unwrap().is_none());
    });
}

#[cfg_attr(
    miri,
    ignore = "Moka enters crossbeam-epoch operations rejected by Miri Stacked Borrows; native and cargo careful runs cover backing-cache behavior"
)]
#[test]
fn stampede_protection_converts_factory_panics_to_errors() {
    futures::executor::block_on(async {
        let cache = Cache::builder::<String, i32>(Clock::new_frozen())
            .memory()
            .stampede_protection()
            .build();

        assert_panic_source(cache.get_or_insert("key", || async { panic!("simulated panic") }).await);
        assert_panic_source(cache.get_or_insert_with("key", || async { panic!("simulated panic") }).await);
        assert_panic_source(
            cache
                .try_get_or_insert::<_, std::io::Error, _>("key", || async { panic!("simulated panic") })
                .await,
        );
        assert_panic_source(
            cache
                .try_get_or_insert_with::<_, std::io::Error, _>("key", || async { panic!("simulated panic") })
                .await,
        );
        assert_panic_source(cache.optionally_get_or_insert("key", || async { panic!("simulated panic") }).await);
    });
}

#[test]
fn stampede_protection_converts_invalidation_panics_to_errors() {
    futures::executor::block_on(async {
        let storage = MockCache::<String, i32>::new();
        storage.fail_when(|operation| {
            if matches!(operation, cachet_tier::CacheOp::Invalidate(_)) {
                panic!("simulated panic");
            }
            false
        });
        let cache = Cache::builder(Clock::new_frozen()).storage(storage).stampede_protection().build();

        assert_panic_source(cache.invalidate("key").await);
    });
}

#[expect(clippy::unwrap_used, reason = "this test helper uses unwrap for assertion failures")]
fn assert_panic_source<T>(result: Result<T, Error>) {
    let error = result.err().unwrap();
    assert_eq!(error.source_as::<uniflight::LeaderPanicked>().unwrap().message(), "simulated panic");
}

#[test]
fn try_get_or_insert_with_storage_error_propagates() {
    futures::executor::block_on(async {
        use cachet_tier::{CacheOp, MockCache};

        let clock = Clock::new_frozen();
        let mock = MockCache::<String, i32>::new();
        // Fail on get so do_try_get_or_insert's inner get fails
        mock.fail_when(|op| matches!(op, CacheOp::Get(_)));
        let cache = Cache::builder(clock).storage(mock).build();

        let result: Result<CacheEntry<i32>, Error> = cache.try_get_or_insert("key", || async { Ok::<_, std::io::Error>(42) }).await;
        result.unwrap_err();
    });
}

#[test]
fn optionally_get_or_insert_with_storage_error_propagates() {
    futures::executor::block_on(async {
        use cachet_tier::{CacheOp, MockCache};

        let clock = Clock::new_frozen();
        let mock = MockCache::<String, i32>::new();
        mock.fail_when(|op| matches!(op, CacheOp::Get(_)));
        let cache = Cache::builder(clock).storage(mock).build();

        let result: Result<Option<CacheEntry<i32>>, Error> = cache.optionally_get_or_insert("key", || async { Some(42) }).await;
        result.unwrap_err();
    });
}

#[cfg_attr(
    miri,
    ignore = "Moka enters crossbeam-epoch operations rejected by Miri Stacked Borrows; native and cargo careful runs cover backing-cache behavior"
)]
#[test]
fn cache_debug_output() {
    let clock = Clock::new_frozen();
    let cache = Cache::builder::<String, i32>(clock).memory().build();
    let debug_str = format!("{cache:?}");
    assert!(debug_str.contains("Cache"), "got: {debug_str}");
}

#[cfg_attr(
    miri,
    ignore = "Moka enters crossbeam-epoch operations rejected by Miri Stacked Borrows; native and cargo careful runs cover backing-cache behavior"
)]
#[test]
fn cache_debug_with_stampede_protection() {
    let clock = Clock::new_frozen();
    let cache = Cache::builder::<String, i32>(clock).memory().stampede_protection().build();
    let debug_str = format!("{cache:?}");
    assert!(debug_str.contains("Mergers"), "got: {debug_str}");
}

// =============================================================================
// Borrow semantics tests
// =============================================================================

#[cfg_attr(
    miri,
    ignore = "Moka enters crossbeam-epoch operations rejected by Miri Stacked Borrows; native and cargo careful runs cover backing-cache behavior"
)]
#[test]
fn borrow_get_insert_with_str_key() {
    futures::executor::block_on(async {
        let clock = Clock::new_frozen();
        let cache = Cache::builder::<String, i32>(clock).memory().build();

        // Use &str keys with Cache<String, i32>
        cache.insert("key".to_string(), CacheEntry::new(42)).await.unwrap();
        let entry = cache.get("key").await.unwrap().expect("entry should exist");
        assert_eq!(*entry.value(), 42);

        assert!(cache.get("missing").await.unwrap().is_none());
    });
}

#[cfg_attr(
    miri,
    ignore = "Moka enters crossbeam-epoch operations rejected by Miri Stacked Borrows; native and cargo careful runs cover backing-cache behavior"
)]
#[test]
fn borrow_invalidate_with_str_key() {
    futures::executor::block_on(async {
        let clock = Clock::new_frozen();
        let cache = Cache::builder::<String, i32>(clock).memory().build();

        cache.insert("key".to_string(), CacheEntry::new(42)).await.unwrap();
        assert!(cache.contains("key").await.unwrap());

        cache.invalidate("key").await.unwrap();
        assert!(!cache.contains("key").await.unwrap());
    });
}

#[cfg_attr(
    miri,
    ignore = "Moka enters crossbeam-epoch operations rejected by Miri Stacked Borrows; native and cargo careful runs cover backing-cache behavior"
)]
#[test]
fn borrow_get_or_insert_with_str_key() {
    futures::executor::block_on(async {
        let clock = Clock::new_frozen();
        let cache = Cache::builder::<String, i32>(clock).memory().build();

        let entry = cache.get_or_insert("key", || async { 42 }).await.unwrap();
        assert_eq!(*entry.value(), 42);

        // Second call returns cached value
        let entry = cache.get_or_insert("key", || async { 100 }).await.unwrap();
        assert_eq!(*entry.value(), 42);
    });
}

#[cfg_attr(
    miri,
    ignore = "Moka enters crossbeam-epoch operations rejected by Miri Stacked Borrows; native and cargo careful runs cover backing-cache behavior"
)]
#[test]
fn borrow_try_get_or_insert_with_str_key() {
    futures::executor::block_on(async {
        let clock = Clock::new_frozen();
        let cache = Cache::builder::<String, i32>(clock).memory().build();

        let entry = cache.try_get_or_insert("key", || async { Ok::<_, Error>(42) }).await.unwrap();
        assert_eq!(*entry.value(), 42);
    });
}

#[cfg_attr(
    miri,
    ignore = "Moka enters crossbeam-epoch operations rejected by Miri Stacked Borrows; native and cargo careful runs cover backing-cache behavior"
)]
#[test]
fn borrow_optionally_get_or_insert_with_str_key() {
    futures::executor::block_on(async {
        let clock = Clock::new_frozen();
        let cache = Cache::builder::<String, i32>(clock).memory().build();

        let result = cache.optionally_get_or_insert("missing", || async { None::<i32> }).await.unwrap();
        assert!(result.is_none());

        let result = cache.optionally_get_or_insert("key", || async { Some(42) }).await.unwrap();
        assert_eq!(*result.unwrap().value(), 42);
    });
}

#[cfg_attr(
    miri,
    ignore = "Moka enters crossbeam-epoch operations rejected by Miri Stacked Borrows; native and cargo careful runs cover backing-cache behavior"
)]
#[test]
fn borrow_stampede_protection_with_str_key() {
    futures::executor::block_on(async {
        let clock = Clock::new_frozen();
        let cache = Cache::builder::<String, i32>(clock).memory().stampede_protection().build();

        cache.insert("key".to_string(), CacheEntry::new(42)).await.unwrap();
        let entry = cache.get("key").await.unwrap().expect("entry should exist");
        assert_eq!(*entry.value(), 42);

        cache.invalidate("key").await.unwrap();
        assert!(cache.get("key").await.unwrap().is_none());

        let entry = cache.get_or_insert("new", || async { 77 }).await.unwrap();
        assert_eq!(*entry.value(), 77);
    });
}

// =============================================================================
// Service feature tests
// =============================================================================

#[cfg(feature = "service")]
mod service_tests {
    use cachet::{CacheOperation, CacheResponse, GetRequest, InsertRequest, InvalidateRequest};
    use layered::Service;

    use super::*;

    /// Simple in-memory service implementing Service<CacheOperation>
    #[derive(Clone)]
    struct InMemoryService {
        data: std::sync::Arc<parking_lot::Mutex<std::collections::HashMap<String, CacheEntry<i32>>>>,
    }

    impl InMemoryService {
        fn new() -> Self {
            Self {
                data: std::sync::Arc::new(parking_lot::Mutex::new(std::collections::HashMap::new())),
            }
        }
    }

    impl Service<CacheOperation<String, i32>> for InMemoryService {
        type Out = Result<CacheResponse<i32>, Error>;

        fn execute(&self, input: CacheOperation<String, i32>) -> impl Future<Output = Self::Out> + Send {
            ready(match input {
                CacheOperation::Get(req) => Ok(CacheResponse::Get(self.data.lock().get(&req.key).cloned())),
                CacheOperation::Insert(req) => {
                    self.data.lock().insert(req.key, req.entry);
                    Ok(CacheResponse::Insert(InsertOutcome::Accepted))
                }
                CacheOperation::Invalidate(req) => {
                    self.data.lock().remove(&req.key);
                    Ok(CacheResponse::Invalidate)
                }
                CacheOperation::Clear => {
                    self.data.lock().clear();
                    Ok(CacheResponse::Clear)
                }
            })
        }
    }

    #[test]
    fn cache_builder_service_creates_cache() {
        futures::executor::block_on(async {
            let clock = Clock::new_frozen();
            let cache = Cache::builder::<String, i32>(clock).service(InMemoryService::new()).build();
            assert!(!cache.name().is_empty());

            // Verify the cache works end-to-end through the service layer
            cache.insert("key".to_string(), CacheEntry::new(42)).await.unwrap();
            let entry = cache.get(&"key".to_string()).await.unwrap().expect("entry should exist");
            assert_eq!(*entry.value(), 42);
        });
    }

    #[cfg_attr(
        miri,
        ignore = "Moka enters crossbeam-epoch operations rejected by Miri Stacked Borrows; native and cargo careful runs cover backing-cache behavior"
    )]
    #[test]
    fn cache_service_get() {
        futures::executor::block_on(async {
            let clock = Clock::new_frozen();
            let cache = Cache::builder::<String, i32>(clock).memory().build();
            cache.insert("key".to_string(), CacheEntry::new(42)).await.unwrap();

            let response = cache
                .execute(CacheOperation::Get(GetRequest::new("key".to_string())))
                .await
                .unwrap();
            match response {
                CacheResponse::Get(Some(entry)) => assert_eq!(*entry.value(), 42),
                other => panic!("expected Get(Some), got {other:?}"),
            }
        });
    }

    #[cfg_attr(
        miri,
        ignore = "Moka enters crossbeam-epoch operations rejected by Miri Stacked Borrows; native and cargo careful runs cover backing-cache behavior"
    )]
    #[test]
    fn cache_service_get_miss() {
        futures::executor::block_on(async {
            let clock = Clock::new_frozen();
            let cache = Cache::builder::<String, i32>(clock).memory().build();

            let response = cache
                .execute(CacheOperation::Get(GetRequest::new("missing".to_string())))
                .await
                .unwrap();
            match response {
                CacheResponse::Get(None) => {}
                other => panic!("expected Get(None), got {other:?}"),
            }
        });
    }

    #[cfg_attr(
        miri,
        ignore = "Moka enters crossbeam-epoch operations rejected by Miri Stacked Borrows; native and cargo careful runs cover backing-cache behavior"
    )]
    #[test]
    fn cache_service_insert() {
        futures::executor::block_on(async {
            let clock = Clock::new_frozen();
            let cache = Cache::builder::<String, i32>(clock).memory().build();

            let response = cache
                .execute(CacheOperation::Insert(InsertRequest::new("key".to_string(), CacheEntry::new(42))))
                .await
                .unwrap();
            assert!(matches!(response, CacheResponse::Insert(InsertOutcome::Accepted)));

            // Verify the value was inserted
            let entry = cache.get(&"key".to_string()).await.unwrap().unwrap();
            assert_eq!(*entry.value(), 42);
        });
    }

    #[cfg_attr(
        miri,
        ignore = "Moka enters crossbeam-epoch operations rejected by Miri Stacked Borrows; native and cargo careful runs cover backing-cache behavior"
    )]
    #[test]
    fn cache_service_insert_preserves_rejection() {
        futures::executor::block_on(async {
            let clock = Clock::new_frozen();
            let cache = Cache::builder::<String, i32>(clock)
                .memory()
                .insert_policy(InsertPolicy::never())
                .build();

            let response = cache
                .execute(CacheOperation::Insert(InsertRequest::new("key".to_string(), CacheEntry::new(42))))
                .await
                .unwrap();

            assert!(matches!(response, CacheResponse::Insert(InsertOutcome::Rejected)));
            assert!(cache.get("key").await.unwrap().is_none());
        });
    }

    #[cfg_attr(
        miri,
        ignore = "Moka enters crossbeam-epoch operations rejected by Miri Stacked Borrows; native and cargo careful runs cover backing-cache behavior"
    )]
    #[test]
    fn cache_service_invalidate() {
        futures::executor::block_on(async {
            let clock = Clock::new_frozen();
            let cache = Cache::builder::<String, i32>(clock).memory().build();
            cache.insert("key".to_string(), CacheEntry::new(42)).await.unwrap();

            let response = cache
                .execute(CacheOperation::Invalidate(InvalidateRequest::new("key".to_string())))
                .await
                .unwrap();
            assert!(matches!(response, CacheResponse::Invalidate));

            assert!(cache.get(&"key".to_string()).await.unwrap().is_none());
        });
    }

    #[cfg_attr(
        miri,
        ignore = "Moka enters crossbeam-epoch operations rejected by Miri Stacked Borrows; native and cargo careful runs cover backing-cache behavior"
    )]
    #[test]
    fn cache_service_clear() {
        futures::executor::block_on(async {
            let clock = Clock::new_frozen();
            let cache = Cache::builder::<String, i32>(clock).memory().build();
            cache.insert("key".to_string(), CacheEntry::new(42)).await.unwrap();

            let response = cache.execute(CacheOperation::Clear).await.unwrap();
            assert!(matches!(response, CacheResponse::Clear));

            assert!(cache.get(&"key".to_string()).await.unwrap().is_none());
        });
    }
}

#[cfg(feature = "logs")]
#[cfg_attr(
    miri,
    ignore = "Moka enters crossbeam-epoch operations rejected by Miri Stacked Borrows; native and cargo careful runs cover backing-cache behavior"
)]
#[test]
fn get_or_insert_with_logging_emits_operation_and_events() {
    futures::executor::block_on(async {
        let capture = testing::tracing_logs::Capture::new();
        let _guard = tracing::subscriber::set_default(capture.subscriber());

        let clock = Clock::new_frozen();
        let cache = Cache::builder::<String, i32>(clock).memory().enable_logs().build();

        let _ = cache.get_or_insert(&"k".to_string(), || async { 1 }).await;
        capture.assert_contains("cache.get_or_insert");
        capture.assert_contains("cache.miss");
    });
}

#[cfg(feature = "logs")]
#[cfg_attr(
    miri,
    ignore = "Moka enters crossbeam-epoch operations rejected by Miri Stacked Borrows; native and cargo careful runs cover backing-cache behavior"
)]
#[test]
fn try_get_or_insert_with_logging_emits_operation_and_events() {
    futures::executor::block_on(async {
        let capture = testing::tracing_logs::Capture::new();
        let _guard = tracing::subscriber::set_default(capture.subscriber());

        let clock = Clock::new_frozen();
        let cache = Cache::builder::<String, i32>(clock).memory().enable_logs().build();

        let _ = cache.try_get_or_insert(&"k".to_string(), || async { Ok::<_, Error>(1) }).await;
        capture.assert_contains("cache.try_get_or_insert");
        capture.assert_contains("cache.miss");
    });
}

#[cfg(feature = "logs")]
#[cfg_attr(
    miri,
    ignore = "Moka enters crossbeam-epoch operations rejected by Miri Stacked Borrows; native and cargo careful runs cover backing-cache behavior"
)]
#[test]
fn optionally_get_or_insert_with_logging_emits_operation_and_events() {
    futures::executor::block_on(async {
        let capture = testing::tracing_logs::Capture::new();
        let _guard = tracing::subscriber::set_default(capture.subscriber());

        let clock = Clock::new_frozen();
        let cache = Cache::builder::<String, i32>(clock).memory().enable_logs().build();

        let _ = cache.optionally_get_or_insert(&"k".to_string(), || async { Some(1) }).await;
        capture.assert_contains("cache.optionally_get_or_insert");
        capture.assert_contains("cache.miss");
    });
}
