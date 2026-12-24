// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Integration tests for fallback cache behavior.
//!
//! Promotion and refresh contracts are also tested in `fallback_operations.rs`
//! and `refresh.rs`. Unit tests in `src/fallback.rs` retain private construction
//! and helper paths that the public API cannot expose.

#![cfg(feature = "memory")]

// Integration binaries link the library with `cfg(test)` false, so the crate-root
// tracing initialization does not run here. Install it directly. See docs/tracing-tests.md.
testing::init_tracing!();

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyspawn::Spawner;
use cachet::{
    Cache, CacheEntry, CacheEventHandler, CacheOperationEvent, CacheTier, CacheTierEvent, Error, InsertOutcome, InsertPolicy, SizeError,
    TimeToRefresh,
};
use cachet_tier::MockCache;
use tick::Clock;
use tokio::sync::{Notify, oneshot};

#[cfg_attr(
    miri,
    ignore = "Moka enters crossbeam-epoch operations rejected by Miri Stacked Borrows; native and cargo careful runs cover backing-cache behavior"
)]
#[test]
fn fallback_cache_miss_in_both() {
    futures::executor::block_on(async {
        let clock = Clock::new_frozen();

        let fallback = Cache::builder::<String, i32>(clock.clone()).memory();

        let cache = Cache::builder::<String, i32>(clock).memory().fallback(fallback).build();

        let result = cache.get(&"nonexistent".to_string()).await.unwrap();
        assert!(result.is_none());
    });
}

#[cfg_attr(
    miri,
    ignore = "Moka enters crossbeam-epoch operations rejected by Miri Stacked Borrows; native and cargo careful runs cover backing-cache behavior"
)]
#[test]
fn fallback_cache_hit_in_primary() {
    futures::executor::block_on(async {
        let clock = Clock::new_frozen();

        let fallback = Cache::builder::<String, i32>(clock.clone()).memory();

        let cache = Cache::builder::<String, i32>(clock).memory().fallback(fallback).build();

        let key = "key".to_string();
        cache.insert(key.clone(), CacheEntry::new(42)).await.unwrap();

        let result = cache.get(&key).await.unwrap();
        assert!(result.is_some());
        assert_eq!(*result.unwrap().value(), 42);
    });
}

#[cfg_attr(
    miri,
    ignore = "Moka enters crossbeam-epoch operations rejected by Miri Stacked Borrows; native and cargo careful runs cover backing-cache behavior"
)]
#[test]
fn fallback_cache_insert_goes_to_both() {
    futures::executor::block_on(async {
        let clock = Clock::new_frozen();

        let fallback = Cache::builder::<String, i32>(clock.clone()).memory();

        let cache = Cache::builder::<String, i32>(clock).memory().fallback(fallback).build();

        let key = "key".to_string();
        cache.insert(key.clone(), CacheEntry::new(42)).await.unwrap();

        assert!(cache.get(&key).await.unwrap().is_some());
    });
}

#[cfg_attr(
    miri,
    ignore = "Moka enters crossbeam-epoch operations rejected by Miri Stacked Borrows; native and cargo careful runs cover backing-cache behavior"
)]
#[test]
fn fallback_cache_invalidate_clears_both() {
    futures::executor::block_on(async {
        let clock = Clock::new_frozen();

        let fallback = Cache::builder::<String, i32>(clock.clone()).memory();

        let cache = Cache::builder::<String, i32>(clock).memory().fallback(fallback).build();

        let key = "key".to_string();
        cache.insert(key.clone(), CacheEntry::new(42)).await.unwrap();
        cache.invalidate(&key).await.unwrap();

        assert!(cache.get(&key).await.unwrap().is_none());
    });
}

#[cfg_attr(
    miri,
    ignore = "Moka enters crossbeam-epoch operations rejected by Miri Stacked Borrows; native and cargo careful runs cover backing-cache behavior"
)]
#[test]
fn fallback_cache_clear() {
    futures::executor::block_on(async {
        let clock = Clock::new_frozen();

        let fallback = Cache::builder::<String, i32>(clock.clone()).memory();

        let cache = Cache::builder::<String, i32>(clock).memory().fallback(fallback).build();

        cache.insert("k1".to_string(), CacheEntry::new(1)).await.unwrap();
        cache.insert("k2".to_string(), CacheEntry::new(2)).await.unwrap();

        cache.clear().await.unwrap();

        assert!(cache.get(&"k1".to_string()).await.unwrap().is_none());
        assert!(cache.get(&"k2".to_string()).await.unwrap().is_none());
    });
}

#[test]
fn fallback_cache_len_returns_correct_count() {
    futures::executor::block_on(async {
        // Use MockCache for immediate consistency of len()
        let clock = Clock::new_frozen();

        let fallback = Cache::builder(clock.clone()).storage(MockCache::<String, i32>::new());

        let cache = Cache::builder(clock)
            .storage(MockCache::<String, i32>::new())
            .fallback(fallback)
            .build();

        assert_eq!(cache.len().await.unwrap(), 0);

        cache.insert("key".to_string(), CacheEntry::new(42)).await.unwrap();

        assert_eq!(cache.len().await.unwrap(), 1);
    });
}

fn failing_cache() -> MockCache<String, i32> {
    let cache = MockCache::new();
    cache.fail_when(|_| true);
    cache
}

/// Delegates storage operations and exposes a one-shot signal for promotion completion.
#[derive(Clone)]
struct ObservedPrimary {
    inner: MockCache<String, i32>,
    next_insert: Arc<Mutex<Option<oneshot::Sender<()>>>>,
}

impl ObservedPrimary {
    fn new(inner: MockCache<String, i32>) -> Self {
        Self {
            inner,
            next_insert: Arc::new(Mutex::new(None)),
        }
    }

    fn observe_next_insert(&self) -> oneshot::Receiver<()> {
        let (inserted, receiver) = oneshot::channel();
        let previous = self
            .next_insert
            .lock()
            .expect("next_insert mutex is not poisoned")
            .replace(inserted);
        drop(previous);
        receiver
    }
}

impl CacheTier<String, i32> for ObservedPrimary {
    async fn get(&self, key: &String) -> Result<Option<CacheEntry<i32>>, Error> {
        self.inner.get(key).await
    }

    async fn insert(&self, key: String, entry: CacheEntry<i32>) -> Result<InsertOutcome, Error> {
        let result = self.inner.insert(key, entry).await;
        if result.is_ok() {
            let inserted = self.next_insert.lock().expect("next_insert mutex is not poisoned").take();
            if let Some(inserted) = inserted {
                let _ = inserted.send(());
            }
        }
        result
    }

    async fn invalidate(&self, key: &String) -> Result<(), Error> {
        self.inner.invalidate(key).await
    }

    async fn clear(&self) -> Result<(), Error> {
        self.inner.clear().await
    }

    async fn len(&self) -> Result<u64, SizeError> {
        self.inner.len().await
    }
}

/// Blocks fallback reads so tests can observe an in-flight background refresh.
#[derive(Clone)]
struct BlockingFallback {
    inner: MockCache<String, i32>,
    calls: Arc<AtomicUsize>,
    started: Arc<Mutex<Option<oneshot::Sender<()>>>>,
    release: Arc<Notify>,
}

impl BlockingFallback {
    fn new(inner: MockCache<String, i32>) -> (Self, oneshot::Receiver<()>) {
        let (started, receiver) = oneshot::channel();
        (
            Self {
                inner,
                calls: Arc::new(AtomicUsize::new(0)),
                started: Arc::new(Mutex::new(Some(started))),
                release: Arc::new(Notify::new()),
            },
            receiver,
        )
    }

    fn calls(&self) -> usize {
        // The start and completion channels order test observations, so this counter only needs atomic access.
        self.calls.load(Ordering::Relaxed)
    }

    fn release(&self) {
        self.release.notify_one();
    }
}

impl CacheTier<String, i32> for BlockingFallback {
    async fn get(&self, key: &String) -> Result<Option<CacheEntry<i32>>, Error> {
        self.calls.fetch_add(1, Ordering::Relaxed);
        let started = self.started.lock().expect("test lock is not poisoned").take();
        if let Some(started) = started {
            let _ = started.send(());
        }
        self.release.notified().await;
        self.inner.get(key).await
    }

    async fn insert(&self, key: String, entry: CacheEntry<i32>) -> Result<InsertOutcome, Error> {
        self.inner.insert(key, entry).await
    }

    async fn invalidate(&self, key: &String) -> Result<(), Error> {
        self.inner.invalidate(key).await
    }

    async fn clear(&self) -> Result<(), Error> {
        self.inner.clear().await
    }

    async fn len(&self) -> Result<u64, SizeError> {
        self.inner.len().await
    }
}

/// Signals the test when the cache refresh operation completes.
struct RefreshCompletion(Mutex<Option<oneshot::Sender<()>>>);

impl CacheEventHandler for RefreshCompletion {
    fn on_tier_event(&self, _: &CacheTierEvent<'_>) {}

    fn on_operation_complete(&self, event: &CacheOperationEvent<'_>) {
        if event.operation == "cache.refresh" {
            let completed = self.0.lock().expect("test lock is not poisoned").take();
            if let Some(completed) = completed {
                let _ = completed.send(());
            }
        }
    }
}

#[test]
fn fallback_cache_insert_error_propagation() {
    futures::executor::block_on(async {
        let clock = Clock::new_frozen();

        let primary_storage = MockCache::<String, i32>::new();
        let primary_check = primary_storage.clone();
        let fallback_storage = failing_cache();

        let fallback = Cache::builder::<String, i32>(clock.clone()).storage(fallback_storage);

        let cache = Cache::builder::<String, i32>(clock)
            .storage(primary_storage)
            .fallback(fallback)
            .build();

        let result = cache.insert("key".to_string(), CacheEntry::new(42)).await;
        result.unwrap_err();
        assert!(primary_check.contains_key(&"key".to_string()));
    });
}

#[cfg_attr(
    miri,
    ignore = "Moka enters crossbeam-epoch operations rejected by Miri Stacked Borrows; native and cargo careful runs cover backing-cache behavior"
)]
#[test]
fn fallback_insert_rejection_and_error_returns_error() {
    futures::executor::block_on(async {
        let clock = Clock::new_frozen();
        let fallback = Cache::builder::<String, i32>(clock.clone()).storage(failing_cache());
        let cache = Cache::builder::<String, i32>(clock)
            .memory()
            .insert_policy(InsertPolicy::never())
            .fallback(fallback)
            .build();

        let result = cache.insert("key".to_string(), CacheEntry::new(42)).await;

        result.unwrap_err();
    });
}

#[test]
fn fallback_insert_both_errors_returns_error() {
    futures::executor::block_on(async {
        let clock = Clock::new_frozen();
        let fallback = Cache::builder::<String, i32>(clock.clone()).storage(failing_cache());
        let cache = Cache::builder::<String, i32>(clock)
            .storage(failing_cache())
            .fallback(fallback)
            .build();

        let result = cache.insert("key".to_string(), CacheEntry::new(42)).await;

        result.unwrap_err();
    });
}

#[cfg_attr(
    miri,
    ignore = "Moka enters crossbeam-epoch operations rejected by Miri Stacked Borrows; native and cargo careful runs cover backing-cache behavior"
)]
#[test]
fn fallback_cache_invalidate_error_propagation() {
    futures::executor::block_on(async {
        let clock = Clock::new_frozen();

        let primary_storage = cachet_memory::InMemoryCache::<String, i32>::new();
        let fallback_storage = failing_cache();

        let fallback = Cache::builder::<String, i32>(clock.clone()).storage(fallback_storage);

        let cache = Cache::builder::<String, i32>(clock)
            .storage(primary_storage)
            .fallback(fallback)
            .build();

        let result = cache.invalidate(&"key".to_string()).await;
        result.unwrap_err();
    });
}

#[cfg_attr(
    miri,
    ignore = "Moka enters crossbeam-epoch operations rejected by Miri Stacked Borrows; native and cargo careful runs cover backing-cache behavior"
)]
#[test]
fn fallback_cache_clear_error_propagation() {
    futures::executor::block_on(async {
        let clock = Clock::new_frozen();

        let primary_storage = cachet_memory::InMemoryCache::<String, i32>::new();
        let fallback_storage = failing_cache();

        let fallback = Cache::builder::<String, i32>(clock.clone()).storage(fallback_storage);

        let cache = Cache::builder::<String, i32>(clock)
            .storage(primary_storage)
            .fallback(fallback)
            .build();

        let result = cache.clear().await;
        result.unwrap_err();
    });
}

#[cfg_attr(
    miri,
    ignore = "Moka enters crossbeam-epoch operations rejected by Miri Stacked Borrows; native and cargo careful runs cover backing-cache behavior"
)]
#[test]
fn fallback_cache_get_falls_back_on_primary_error() {
    futures::executor::block_on(async {
        let clock = Clock::new_frozen();

        let primary_storage = failing_cache();
        let fallback_storage = cachet_memory::InMemoryCache::<String, i32>::new();

        let fallback = Cache::builder::<String, i32>(clock.clone()).storage(fallback_storage);

        let cache = Cache::builder::<String, i32>(clock)
            .storage(primary_storage)
            .fallback(fallback)
            .build();

        // When primary fails, fallback is checked (returns None since key doesn't exist there)
        let result = cache.get(&"key".to_string()).await.unwrap();
        assert!(result.is_none());
    });
}

#[cfg_attr(
    miri,
    ignore = "Moka enters crossbeam-epoch operations rejected by Miri Stacked Borrows; native and cargo careful runs cover backing-cache behavior"
)]
#[test]
fn fallback_builder_with_insert_policy_always() {
    futures::executor::block_on(async {
        let clock = Clock::new_frozen();

        let fallback = Cache::builder::<String, i32>(clock.clone()).memory();

        let cache = Cache::builder::<String, i32>(clock).memory().fallback(fallback).build();

        let key = "key".to_string();
        let outcome = cache.insert(key.clone(), CacheEntry::new(42)).await.unwrap();
        assert_eq!(outcome, InsertOutcome::Accepted);
        let entry = cache.get(&key).await.unwrap();
        assert_eq!(*entry.unwrap().value(), 42);
    });
}

#[cfg_attr(
    miri,
    ignore = "Moka enters crossbeam-epoch operations rejected by Miri Stacked Borrows; native and cargo careful runs cover backing-cache behavior"
)]
#[test]
fn fallback_builder_with_insert_policy_never() {
    futures::executor::block_on(async {
        let clock = Clock::new_frozen();

        let fallback = Cache::builder::<String, i32>(clock.clone()).memory();

        let cache = Cache::builder::<String, i32>(clock)
            .memory()
            .insert_policy(InsertPolicy::never())
            .fallback(fallback)
            .build();

        let key = "key".to_string();
        let outcome = cache.insert(key.clone(), CacheEntry::new(42)).await.unwrap();
        assert_eq!(outcome, InsertOutcome::Accepted);
        let entry = cache.get(&key).await.unwrap();
        assert_eq!(*entry.unwrap().value(), 42);
    });
}

#[cfg_attr(
    miri,
    ignore = "Moka enters crossbeam-epoch operations rejected by Miri Stacked Borrows; native and cargo careful runs cover backing-cache behavior"
)]
#[test]
fn fallback_insert_rejected_when_both_tiers_reject() {
    futures::executor::block_on(async {
        let clock = Clock::new_frozen();
        let fallback = Cache::builder::<String, i32>(clock.clone())
            .memory()
            .insert_policy(InsertPolicy::never());
        let cache = Cache::builder::<String, i32>(clock)
            .memory()
            .insert_policy(InsertPolicy::never())
            .fallback(fallback)
            .build();

        let outcome = cache.insert("key".to_string(), CacheEntry::new(42)).await.unwrap();

        assert_eq!(outcome, InsertOutcome::Rejected);
        assert!(cache.get("key").await.unwrap().is_none());
    });
}

#[cfg_attr(
    miri,
    ignore = "Moka enters crossbeam-epoch operations rejected by Miri Stacked Borrows; native and cargo careful runs cover backing-cache behavior"
)]
#[test]
fn fallback_insert_accepted_when_primary_accepts_and_fallback_rejects() {
    futures::executor::block_on(async {
        let clock = Clock::new_frozen();
        let fallback = Cache::builder::<String, i32>(clock.clone())
            .memory()
            .insert_policy(InsertPolicy::never());
        let cache = Cache::builder::<String, i32>(clock).memory().fallback(fallback).build();

        let outcome = cache.insert("key".to_string(), CacheEntry::new(42)).await.unwrap();

        assert_eq!(outcome, InsertOutcome::Accepted);
        assert_eq!(*cache.get("key").await.unwrap().unwrap().value(), 42);
    });
}

#[test]
fn fallback_acceptance_does_not_imply_immediate_read_visibility() {
    futures::executor::block_on(async {
        let clock = Clock::new_frozen();
        let key = "key".to_string();
        let primary_storage = MockCache::<String, i32>::new();
        primary_storage.insert(key.clone(), CacheEntry::new(1)).await.unwrap();
        let fallback_storage = MockCache::<String, i32>::new();
        let fallback_check = fallback_storage.clone();

        let fallback = Cache::builder::<String, i32>(clock.clone()).storage(fallback_storage);
        let cache = Cache::builder::<String, i32>(clock)
            .storage(primary_storage)
            .insert_policy(InsertPolicy::never())
            .fallback(fallback)
            .build();

        let outcome = cache.insert(key.clone(), CacheEntry::new(2)).await.unwrap();

        assert_eq!(outcome, InsertOutcome::Accepted);
        assert_eq!(*fallback_check.get(&key).await.unwrap().unwrap().value(), 2);
        assert_eq!(*cache.get(&key).await.unwrap().unwrap().value(), 1);
    });
}

#[cfg_attr(
    miri,
    ignore = "Moka enters crossbeam-epoch operations rejected by Miri Stacked Borrows; native and cargo careful runs cover backing-cache behavior"
)]
#[test]
fn fallback_builder_with_insert_policy_when() {
    futures::executor::block_on(async {
        let threshold = 10;

        let clock = Clock::new_frozen();

        let fallback = Cache::builder::<String, i32>(clock.clone()).memory();

        let cache = Cache::builder::<String, i32>(clock)
            .memory()
            .insert_policy(InsertPolicy::when(move |entry: &CacheEntry<i32>| *entry.value() >= threshold))
            .fallback(fallback)
            .build();

        let key = "key".to_string();
        cache.insert(key.clone(), CacheEntry::new(42)).await.unwrap();
        let entry = cache.get(&key).await.unwrap();
        assert_eq!(*entry.unwrap().value(), 42);
    });
}

#[cfg_attr(
    miri,
    ignore = "Moka enters crossbeam-epoch operations rejected by Miri Stacked Borrows; native and cargo careful runs cover backing-cache behavior"
)]
#[test]
fn nested_fallback_builder() {
    futures::executor::block_on(async {
        let clock = Clock::new_frozen();

        // L3 (deepest)
        let l3 = Cache::builder::<String, i32>(clock.clone()).memory();

        // L2 with its own fallback
        let l2 = Cache::builder::<String, i32>(clock.clone())
            .memory()
            .insert_policy(InsertPolicy::always())
            .fallback(l3);

        // L1 with nested fallback
        let cache = Cache::builder::<String, i32>(clock)
            .memory()
            .insert_policy(InsertPolicy::never())
            .fallback(l2)
            .build();

        let key = "key".to_string();
        cache.insert(key.clone(), CacheEntry::new(42)).await.unwrap();
        let entry = cache.get(&key).await.unwrap();
        assert_eq!(*entry.unwrap().value(), 42);
    });
}

#[cfg_attr(
    miri,
    ignore = "Moka enters crossbeam-epoch operations rejected by Miri Stacked Borrows; native and cargo careful runs cover backing-cache behavior"
)]
#[test]
fn fallback_get_triggers_promotion() {
    futures::executor::block_on(async {
        let clock = Clock::new_frozen();

        let primary_storage = cachet_memory::InMemoryCache::<String, i32>::new();
        let fallback_storage = cachet_memory::InMemoryCache::<String, i32>::new();

        fallback_storage.insert("key".to_string(), CacheEntry::new(42)).await.unwrap();

        let fallback = Cache::builder::<String, i32>(clock.clone()).storage(fallback_storage);

        let cache = Cache::builder::<String, i32>(clock)
            .storage(primary_storage)
            .fallback(fallback)
            .build();

        // get should trigger promotion from fallback
        let result = cache.get(&"key".to_string()).await.unwrap();
        assert!(result.is_some());
        assert_eq!(*result.unwrap().value(), 42);
    });
}

#[cfg_attr(
    miri,
    ignore = "Moka enters crossbeam-epoch operations rejected by Miri Stacked Borrows; native and cargo careful runs cover backing-cache behavior"
)]
#[test]
fn fallback_builder_stampede_protection() {
    futures::executor::block_on(async {
        let clock = Clock::new_frozen();
        let fallback = Cache::builder::<String, i32>(clock.clone()).memory();

        let cache = Cache::builder::<String, i32>(clock)
            .memory()
            .fallback(fallback)
            .stampede_protection()
            .build();

        let key = "key".to_string();
        cache.insert(key.clone(), CacheEntry::new(42)).await.unwrap();
        let entry = cache.get(&key).await.unwrap().expect("entry should exist");
        assert_eq!(*entry.value(), 42);
    });
}

#[cfg(feature = "logs")]
#[cfg_attr(
    miri,
    ignore = "Moka enters crossbeam-epoch operations rejected by Miri Stacked Borrows; native and cargo careful runs cover backing-cache behavior"
)]
#[test]
fn fallback_builder_enable_logs_emits_logs() {
    futures::executor::block_on(async {
        let capture = testing::tracing_logs::Capture::new();
        let _guard = tracing::subscriber::set_default(capture.subscriber());

        let clock = Clock::new_frozen();
        let fallback = Cache::builder::<String, i32>(clock.clone()).memory();

        let cache = Cache::builder::<String, i32>(clock)
            .memory()
            .enable_logs()
            .fallback(fallback)
            .build();

        let key = "key".to_string();
        cache.insert(key.clone(), CacheEntry::new(42)).await.unwrap();
        cache.get(&key).await.unwrap().expect("entry should exist");

        // Verify logs were actually emitted
        capture.assert_contains("cache.inserted");
    });
}

#[cfg(feature = "logs")]
#[cfg_attr(
    miri,
    ignore = "Moka enters crossbeam-epoch operations rejected by Miri Stacked Borrows; native and cargo careful runs cover backing-cache behavior"
)]
#[test]
fn cache_builder_enable_logs_emits_logs() {
    futures::executor::block_on(async {
        let capture = testing::tracing_logs::Capture::new();
        let _guard = tracing::subscriber::set_default(capture.subscriber());

        let clock = Clock::new_frozen();
        let cache = Cache::builder::<String, i32>(clock).memory().enable_logs().build();

        let key = "key".to_string();
        cache.insert(key.clone(), CacheEntry::new(42)).await.unwrap();
        cache.get(&key).await.unwrap().expect("entry should exist");

        // Verify logs were actually emitted (catches with_logs mutation to false)
        capture.assert_contains("cache.inserted");
        capture.assert_contains("cache.hit");
    });
}

#[cfg_attr(
    miri,
    ignore = "Moka enters crossbeam-epoch operations rejected by Miri Stacked Borrows; native and cargo careful runs cover backing-cache behavior"
)]
#[test]
fn cache_builder_clock_returns_clock() {
    let clock = Clock::new_frozen();
    let builder = Cache::builder::<String, i32>(clock).memory();
    // clock() method on CacheBuilder
    let _ = builder.clock();
}

#[cfg_attr(
    miri,
    ignore = "Moka enters crossbeam-epoch operations rejected by Miri Stacked Borrows; native and cargo careful runs cover backing-cache behavior"
)]
#[test]
fn fallback_builder_time_to_refresh_does_not_panic() {
    futures::executor::block_on(async {
        // The frozen clock leaves the inserted entry fresh, so this checks refresh
        // configuration and cache usability without invoking the Tokio spawner.
        let clock = Clock::new_frozen();
        let fallback = Cache::builder::<String, i32>(clock.clone()).memory();
        let ttr = TimeToRefresh::new(Duration::from_nanos(1), Spawner::new_tokio(None));

        let cache = Cache::builder::<String, i32>(clock)
            .memory()
            .fallback(fallback)
            .time_to_refresh(ttr)
            .build();

        let key = "key".to_string();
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
fn do_refresh_updates_primary_from_fallback() {
    testing::execute_or_terminate_process(|| {
        tokio::runtime::Builder::new_current_thread().build().unwrap().block_on(async {
            // Verifies do_refresh actually fetches from fallback and promotes to primary
            let control = tick::ClockControl::new();
            let clock = control.to_clock();
            let fallback_storage = cachet_memory::InMemoryCache::<String, i32>::new();
            fallback_storage.insert("key".to_string(), CacheEntry::new(99)).await.unwrap();

            let primary_storage = ObservedPrimary::new(MockCache::new());
            let primary_check = primary_storage.clone();

            // Insert a stale entry directly into primary with cached_at set so TTR check triggers.
            // Must set cached_at because CacheWrapper checks value.cached_at() for refresh eligibility.
            let mut stale_entry = CacheEntry::new(42);
            stale_entry.ensure_cached_at(clock.system_time());
            primary_storage.insert("key".to_string(), stale_entry).await.unwrap();
            let mut promoted = primary_storage.observe_next_insert();

            let fallback = Cache::builder::<String, i32>(clock.clone()).storage(fallback_storage);
            let ttr = TimeToRefresh::new(Duration::from_nanos(1), Spawner::new_tokio(None));

            let cache = Cache::builder::<String, i32>(clock)
                .storage(primary_storage)
                .fallback(fallback)
                .time_to_refresh(ttr)
                .build();

            let key = "key".to_string();

            // Advance the clock so the ttr duration elapses
            control.advance(Duration::from_millis(5));

            // get triggers background refresh (primary has stale 42, fallback has fresh 99)
            let result = cache.get(&key).await.unwrap();
            assert!(result.is_some());

            let handle = tokio::runtime::Handle::current();
            // This test uses an isolated current-thread runtime with no unrelated long-lived
            // tasks, so a task count check fails immediately if refresh finishes without promotion.
            while promoted.try_recv().is_err() {
                assert!(
                    handle.metrics().num_alive_tasks() > 0,
                    "background refresh finished without promoting the entry to primary"
                );
                tokio::task::yield_now().await;
            }

            // Primary should now have the refreshed value from fallback
            let refreshed = primary_check.get(&key).await.unwrap();
            assert!(refreshed.is_some());
            assert_eq!(*refreshed.unwrap().value(), 99);
        });
    });
}

#[test]
fn do_refresh_deduplicates_in_flight() {
    testing::execute_or_terminate_process(|| {
        futures::executor::block_on(async {
            // Drive the isolated runtime until the requested phase signals or its task exits.
            async fn wait_for_signal(receiver: &mut oneshot::Receiver<()>, handle: &tokio::runtime::Handle, phase: &str) {
                let mut signaled = false;
                while !signaled && handle.metrics().num_alive_tasks() > 0 {
                    signaled = receiver.try_recv().is_ok();
                    if !signaled {
                        tokio::task::yield_now().await;
                    }
                }

                if !signaled {
                    receiver.try_recv().unwrap_or_else(|_| panic!("missing {phase} signal"));
                }
            }

            let control = tick::ClockControl::new();
            let clock = control.to_clock();
            let fallback_inner = MockCache::<String, i32>::new();
            fallback_inner.insert("key".to_string(), CacheEntry::new(99)).await.unwrap();
            let (fallback_storage, mut refresh_started) = BlockingFallback::new(fallback_inner);
            let fallback_check = fallback_storage.clone();
            let primary = MockCache::<String, i32>::new();
            let primary_check = primary.clone();
            let runtime = tokio::runtime::Builder::new_current_thread().build().unwrap();

            let fallback = Cache::builder::<String, i32>(clock.clone()).storage(fallback_storage);
            let ttr = TimeToRefresh::new(Duration::from_nanos(1), Spawner::new_tokio(runtime.handle().clone()));
            let (completed, mut refresh_completed) = oneshot::channel();

            let cache = Cache::builder::<String, i32>(clock.clone())
                .storage(primary)
                .event_handler(RefreshCompletion(Mutex::new(Some(completed))))
                .fallback(fallback)
                .time_to_refresh(ttr)
                .build();

            let key = "key".to_string();
            let mut stale_entry = CacheEntry::new(42);
            stale_entry.ensure_cached_at(clock.system_time());
            primary_check.insert(key.clone(), stale_entry).await.unwrap();
            control.advance(Duration::from_millis(5));

            assert_eq!(runtime.metrics().num_alive_tasks(), 0);
            let stale = cache.get(&key).await.unwrap().unwrap();
            assert_eq!(*stale.value(), 42);
            assert_eq!(runtime.metrics().num_alive_tasks(), 1);

            let still_stale = cache.get(&key).await.unwrap().unwrap();
            assert_eq!(*still_stale.value(), 42);
            // Keep the dedicated runtime undriven across the initial reads so the queued
            // task still represents one deduplicated refresh before the start signal runs.
            assert_eq!(runtime.metrics().num_alive_tasks(), 1, "the in-flight refresh must be reused");

            runtime.block_on(async {
                wait_for_signal(&mut refresh_started, runtime.handle(), "refresh start").await;
            });
            assert_eq!(fallback_check.calls(), 1);

            let in_flight_stale = cache.get(&key).await.unwrap().unwrap();
            assert_eq!(*in_flight_stale.value(), 42);
            assert_eq!(runtime.metrics().num_alive_tasks(), 1);

            fallback_check.release();
            runtime.block_on(async {
                wait_for_signal(&mut refresh_completed, runtime.handle(), "refresh completion").await;
            });
            assert_eq!(runtime.metrics().num_alive_tasks(), 0);
            assert_eq!(fallback_check.calls(), 1, "only one fallback refresh may run");
            assert_eq!(*primary_check.get(&key).await.unwrap().unwrap().value(), 99);
        });
    });
}

#[cfg_attr(
    miri,
    ignore = "Moka enters crossbeam-epoch operations rejected by Miri Stacked Borrows; native and cargo careful runs cover backing-cache behavior"
)]
#[test]
fn fallback_get_error_from_fallback_tier() {
    futures::executor::block_on(async {
        let clock = Clock::new_frozen();

        // Primary miss + fallback error → error propagates
        let primary_storage = cachet_memory::InMemoryCache::<String, i32>::new();
        let fallback_storage = failing_cache();

        let fallback = Cache::builder::<String, i32>(clock.clone()).storage(fallback_storage);

        let cache = Cache::builder::<String, i32>(clock)
            .storage(primary_storage)
            .fallback(fallback)
            .build();

        let result = cache.get(&"key".to_string()).await;
        assert!(result.is_err(), "fallback error should propagate on primary miss");
    });
}

#[cfg_attr(
    miri,
    ignore = "Moka enters crossbeam-epoch operations rejected by Miri Stacked Borrows; native and cargo careful runs cover backing-cache behavior"
)]
#[test]
fn fallback_get_promotion_failure_still_returns_value() {
    futures::executor::block_on(async {
        let clock = Clock::new_frozen();

        // Primary fails on insert (promotion), fallback has the value
        let primary_storage = MockCache::<String, i32>::new();
        primary_storage.fail_when(|op| matches!(op, cachet_tier::CacheOp::Insert { .. }));

        let fallback_storage = cachet_memory::InMemoryCache::<String, i32>::new();
        fallback_storage.insert("key".to_string(), CacheEntry::new(42)).await.unwrap();

        let fallback = Cache::builder::<String, i32>(clock.clone()).storage(fallback_storage);

        let cache = Cache::builder::<String, i32>(clock)
            .storage(primary_storage)
            .fallback(fallback)
            .build();

        // get should return the value despite promotion failure
        let result = cache.get(&"key".to_string()).await.unwrap();
        assert!(result.is_some());
        assert_eq!(*result.unwrap().value(), 42);
    });
}

#[cfg_attr(
    miri,
    ignore = "Moka enters crossbeam-epoch operations rejected by Miri Stacked Borrows; native and cargo careful runs cover backing-cache behavior"
)]
#[test]
fn fallback_insert_primary_error_propagation() {
    futures::executor::block_on(async {
        let clock = Clock::new_frozen();

        let primary_storage = failing_cache();
        let fallback_storage = cachet_memory::InMemoryCache::<String, i32>::new();

        let fallback = Cache::builder::<String, i32>(clock.clone()).storage(fallback_storage);

        let cache = Cache::builder::<String, i32>(clock)
            .storage(primary_storage)
            .fallback(fallback)
            .build();

        let result = cache.insert("key".to_string(), CacheEntry::new(42)).await;
        assert!(result.is_err(), "primary insert error should propagate");
    });
}

#[cfg_attr(
    miri,
    ignore = "Moka enters crossbeam-epoch operations rejected by Miri Stacked Borrows; native and cargo careful runs cover backing-cache behavior"
)]
#[test]
fn fallback_invalidate_primary_error_propagation() {
    futures::executor::block_on(async {
        let clock = Clock::new_frozen();

        let primary_storage = failing_cache();
        let fallback_storage = cachet_memory::InMemoryCache::<String, i32>::new();

        let fallback = Cache::builder::<String, i32>(clock.clone()).storage(fallback_storage);

        let cache = Cache::builder::<String, i32>(clock)
            .storage(primary_storage)
            .fallback(fallback)
            .build();

        let result = cache.invalidate(&"key".to_string()).await;
        assert!(result.is_err(), "primary invalidate error should propagate");
    });
}

#[cfg_attr(
    miri,
    ignore = "Moka enters crossbeam-epoch operations rejected by Miri Stacked Borrows; native and cargo careful runs cover backing-cache behavior"
)]
#[test]
fn fallback_clear_primary_error_propagation() {
    futures::executor::block_on(async {
        let clock = Clock::new_frozen();

        let primary_storage = failing_cache();
        let fallback_storage = cachet_memory::InMemoryCache::<String, i32>::new();

        let fallback = Cache::builder::<String, i32>(clock.clone()).storage(fallback_storage);

        let cache = Cache::builder::<String, i32>(clock)
            .storage(primary_storage)
            .fallback(fallback)
            .build();

        let result = cache.clear().await;
        assert!(result.is_err(), "primary clear error should propagate");
    });
}

#[cfg_attr(
    miri,
    ignore = "Moka enters crossbeam-epoch operations rejected by Miri Stacked Borrows; native and cargo careful runs cover backing-cache behavior"
)]
#[test]
fn nested_fallback_three_tier_chain() {
    futures::executor::block_on(async {
        let clock = Clock::new_frozen();

        // Build a 3-tier cache: L1 (primary) -> L2 (fallback) -> L3 (fallback-of-fallback)
        // This exercises FallbackBuilder::fallback() (line 425) by calling .fallback()
        // on the FallbackBuilder returned by the first .fallback() call.
        let l3 = Cache::builder::<String, i32>(clock.clone()).memory();
        let l1_with_l2 = Cache::builder::<String, i32>(clock.clone())
            .memory()
            .fallback(Cache::builder::<String, i32>(clock).memory());
        // This calls FallbackBuilder.fallback() - NOT CacheBuilder.fallback()
        let cache = l1_with_l2.fallback(l3).build();

        // Insert and retrieve through the 3-tier hierarchy
        cache.insert("key".to_string(), CacheEntry::new(42)).await.unwrap();
        let entry = cache.get(&"key".to_string()).await.unwrap().expect("entry should exist");
        assert_eq!(*entry.value(), 42);

        // Clear and verify
        cache.clear().await.unwrap();
        assert!(cache.get(&"key".to_string()).await.unwrap().is_none());
    });
}
