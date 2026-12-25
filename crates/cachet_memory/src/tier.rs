// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! In-memory cache tier implementation.
//!
//! This module provides a high-performance concurrent in-memory cache tier
//! with automatic eviction and optional time-based expiration.

// Use foldhash::fast for high-performance hashing of cache keys.
// The `fast` variant prioritizes speed over statistical quality, which is
// ideal for hash table lookups where we only need good bucket distribution.
use std::future::ready;
use std::hash::{BuildHasher, Hash};
use std::time::{Duration, Instant};

use cachet_tier::{CacheEntry, CacheTier, Error, InsertOutcome, SizeError};
use foldhash::fast::RandomState;
use moka::Expiry;
use moka::future::Cache;
use performables::arc::{Arc, PerProcess};
use thread_aware::ThreadAware;

use crate::builder::InMemoryCacheBuilder;

fn configure_initial_capacity<B>(builder: B, capacity: Option<usize>, configure: impl FnOnce(B, usize) -> B) -> B {
    if let Some(capacity) = capacity {
        configure(builder, capacity)
    } else {
        builder
    }
}

fn configure_removal_listener<B>(builder: B, has_value_listener: bool, has_removal_observers: bool, configure: impl FnOnce(B) -> B) -> B {
    if has_value_listener || has_removal_observers {
        configure(builder)
    } else {
        builder
    }
}

/// A concurrent in-memory cache tier.
///
/// This cache provides:
/// - Concurrent access with high performance
/// - Automatic eviction based on capacity
/// - Thread-safe operations
///
/// # Examples
///
/// ```
/// use cachet_memory::InMemoryCache;
/// use cachet_tier::{CacheEntry, CacheTier};
///
/// # fn main() -> Result<(), Box<dyn std::error::Error>> {
/// # futures::executor::block_on(async {
///
/// let cache = InMemoryCache::<String, i32>::new();
///
/// cache.insert("key".to_string(), CacheEntry::new(42)).await?;
/// let value = cache.get(&"key".to_string()).await?;
/// assert_eq!(value.as_ref().map(|entry| *entry.value()), Some(42));
/// # Ok::<(), Box<dyn std::error::Error>>(())
/// # })
/// # }
/// ```
#[derive(Debug, Clone, ThreadAware)]
pub struct InMemoryCache<K, V, H = RandomState>
where
    K: Hash + Eq + Send + Sync + 'static,
    V: Clone + Send + Sync + 'static,
    H: BuildHasher + Clone + Send + Sync + 'static,
{
    // TODO: Eventually we can support different strategies here.
    // For now we use a PerProcess cache since it supports concurrency.
    #[thread_aware(skip)] // Relocation must preserve the process-wide cache.
    inner: Arc<Cache<K, CacheEntry<V>, H>, PerProcess>,
}

impl<K, V> Default for InMemoryCache<K, V>
where
    K: Hash + Eq + Send + Sync + 'static,
    V: Clone + Send + Sync + 'static,
{
    fn default() -> Self {
        Self::new()
    }
}

impl<K, V> InMemoryCache<K, V>
where
    K: Hash + Eq + Send + Sync + 'static,
    V: Clone + Send + Sync + 'static,
{
    /// Creates a new unbounded in-memory cache.
    ///
    /// The cache will use default eviction policy (`TinyLFU`).
    ///
    /// # Examples
    ///
    /// ```
    /// use cachet_memory::InMemoryCache;
    ///
    /// let cache = InMemoryCache::<String, i32>::new();
    /// ```
    #[must_use]
    pub fn new() -> Self {
        Self::builder().build_unchecked()
    }

    /// Creates a new in-memory cache with a maximum capacity.
    ///
    /// Once the capacity is reached, entries will be evicted using
    /// the `TinyLFU` policy (combination of LRU eviction and LFU admission).
    ///
    /// # Examples
    ///
    /// ```
    /// use cachet_memory::InMemoryCache;
    ///
    /// let cache = InMemoryCache::<String, i32>::with_max_capacity(1000);
    /// ```
    #[must_use]
    pub fn with_max_capacity(max_capacity: u64) -> Self {
        Self::builder().max_capacity(max_capacity).build_unchecked()
    }

    /// Creates a new builder for configuring an in-memory cache.
    ///
    /// The builder provides access to additional configuration options
    /// such as time-to-live, time-to-idle, and initial capacity.
    ///
    /// # Examples
    ///
    /// ```
    /// use std::time::Duration;
    ///
    /// use cachet_memory::InMemoryCache;
    ///
    /// # fn main() -> Result<(), Box<dyn std::error::Error>> {
    /// let cache = InMemoryCache::<String, i32>::builder()
    ///     .max_capacity(1000)
    ///     .time_to_live(Duration::from_secs(300))
    ///     .time_to_idle(Duration::from_secs(60))
    ///     .build()?;
    /// # Ok(())
    /// # }
    /// ```
    #[must_use]
    // #[gamma::skip(fn_value.default, reason = "InMemoryCacheBuilder::default calls InMemoryCacheBuilder::new")]
    pub fn builder() -> InMemoryCacheBuilder<K, V> {
        InMemoryCacheBuilder::new()
    }
}

impl<K, V, H> InMemoryCache<K, V, H>
where
    K: Hash + Eq + Send + Sync + 'static,
    V: Clone + Send + Sync + 'static,
    H: BuildHasher + Clone + Send + Sync + 'static,
{
    /// Constructs an `InMemoryCache` from a builder.
    ///
    /// This is called by `InMemoryCacheBuilder::build()` and should not
    /// be called directly by users.
    pub(crate) fn from_builder(builder: InMemoryCacheBuilder<K, V, H>) -> Self {
        let mut moka_builder = Cache::builder();

        if let Some(capacity) = builder.max_capacity {
            moka_builder = moka_builder.max_capacity(capacity);
        }

        // #[gamma::skip(stmt.delete_assign, tag = "equivalent", reason = "Initial capacity only reserves storage; omitting the allocation hint leaves the cache's contents, limits, and expiration policy unchanged.")]
        moka_builder = configure_initial_capacity(moka_builder, builder.initial_capacity, |builder, capacity| {
            builder.initial_capacity(capacity)
        });

        if let Some(ttl) = builder.time_to_live {
            moka_builder = moka_builder.time_to_live(ttl);
        }

        if let Some(tti) = builder.time_to_idle {
            moka_builder = moka_builder.time_to_idle(tti);
        }

        if let Some(name) = builder.name {
            moka_builder = moka_builder.name(name);
        }

        let value_listener = builder.eviction_listener;
        let removal_observers = builder.removal_observers;
        moka_builder = configure_removal_listener(moka_builder, value_listener.is_some(), !removal_observers.is_empty(), |builder| {
            builder.eviction_listener(move |key, entry: CacheEntry<V>, moka_cause| {
                let cause = crate::notification::from_moka(moka_cause);
                for observer in &removal_observers {
                    observer(cause);
                }
                if let Some(listener) = &value_listener {
                    listener(key, entry.into_value(), cause);
                }
            })
        });

        Self {
            inner: Arc::from_unaware(
                moka_builder
                    .expire_after(EntryExpiry)
                    .eviction_policy(builder.eviction_policy.into_moka_policy())
                    .build_with_hasher(builder.hasher),
            ),
        }
    }
}

impl<K, V, H> CacheTier<K, V> for InMemoryCache<K, V, H>
where
    K: Clone + Hash + Eq + Send + Sync + 'static,
    V: Clone + Send + Sync + 'static,
    H: BuildHasher + Clone + Send + Sync + 'static,
{
    async fn get(&self, key: &K) -> Result<Option<CacheEntry<V>>, Error> {
        Ok(self.inner.get(key).await)
    }

    async fn insert(&self, key: K, entry: CacheEntry<V>) -> Result<InsertOutcome, Error> {
        self.inner.insert(key.clone(), entry).await;
        Ok(InsertOutcome::Accepted)
    }

    async fn invalidate(&self, key: &K) -> Result<(), Error> {
        self.inner.invalidate(key).await;
        Ok(())
    }

    fn clear(&self) -> impl Future<Output = Result<(), Error>> + Send {
        self.inner.invalidate_all();
        ready(Ok(()))
    }

    fn len(&self) -> impl Future<Output = Result<u64, SizeError>> + Send {
        ready(Ok(self.inner.entry_count()))
    }
}

struct EntryExpiry;

impl<K, V> Expiry<K, CacheEntry<V>> for EntryExpiry {
    fn expire_after_create(&self, _key: &K, value: &CacheEntry<V>, _created_at: Instant) -> Option<Duration> {
        value.ttl()
    }

    // #[gamma::skip(parameter.default_shadow, tag = "equivalent", reason = "The only defaultable argument is the unused previous-expiry duration; expiration is recomputed exclusively from value.ttl().")]
    fn expire_after_update(
        &self,
        _key: &K,
        value: &CacheEntry<V>,
        _updated_at: Instant,
        _duration_until_expiry: Option<Duration>,
    ) -> Option<Duration> {
        value.ttl()
    }
}

// These tests inspect private builder fields and backing configuration,
// intercept private builder calls,
// or force Moka maintenance. Public counts and notifications are asynchronous,
// and the cache API exposes no deterministic maintenance operation.
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builder_max_capacity_sets_limit() {
        let expected_max_capacity = 100;
        let builder = InMemoryCacheBuilder::<String, i32>::new().max_capacity(expected_max_capacity);
        assert_eq!(builder.max_capacity, Some(expected_max_capacity));
    }

    #[test]
    fn builder_initial_capacity_sets_initial_capacity() {
        let expected_initial_capacity = 50;
        let builder = InMemoryCacheBuilder::<String, i32>::new().initial_capacity(expected_initial_capacity);
        assert_eq!(builder.initial_capacity, Some(50));
    }

    #[test]
    fn builder_time_to_live_sets_ttl() {
        let expected_ttl = Duration::from_mins(5);
        let builder = InMemoryCacheBuilder::<String, i32>::new().time_to_live(expected_ttl);
        assert_eq!(builder.time_to_live, Some(expected_ttl));
    }

    #[test]
    fn builder_time_to_idle_sets_tti() {
        let expected_tti = Duration::from_mins(1);
        let builder = InMemoryCacheBuilder::<String, i32>::new().time_to_idle(expected_tti);
        assert_eq!(builder.time_to_idle, Some(expected_tti));
    }

    #[test]
    fn builder_name_sets_cache_name() {
        let builder = InMemoryCacheBuilder::<String, i32>::new().name("test-cache");
        assert_eq!(builder.name, Some("test-cache"));
    }

    #[test]
    fn optional_capacity_configuration_forwards_the_exact_request_and_skips_an_absent_one() {
        for requested in [None, Some(17), Some(131)] {
            let mut capacities = Vec::new();
            let result = super::configure_initial_capacity(43, requested, |builder, capacity| {
                capacities.push(capacity);
                assert_eq!(builder, 43);
                47
            });
            assert_eq!(capacities, requested.into_iter().collect::<Vec<_>>());
            assert_eq!(result, if requested.is_some() { 47 } else { 43 });
        }
    }

    #[test]
    fn absent_removal_observers_do_not_register_an_empty_listener() {
        assert_eq!(
            super::configure_removal_listener(43, false, false, |_| panic!(
                "no callback was requested, so no listener may be registered"
            )),
            43
        );
        let mut registrations = 0;
        for (has_listener, has_observers) in [(true, false), (false, true), (true, true)] {
            assert_eq!(
                super::configure_removal_listener(43, has_listener, has_observers, |builder| {
                    registrations += 1;
                    assert_eq!(builder, 43);
                    47
                }),
                47
            );
        }
        assert_eq!(registrations, 3);
    }

    #[cfg_attr(
        miri,
        ignore = "Moka enters crossbeam-epoch operations rejected by Miri Stacked Borrows; native and cargo careful runs cover backing-cache behavior"
    )]
    #[test]
    fn builder_name_reaches_the_backing_cache() {
        let cache = super::InMemoryCache::<u32, u32>::builder().name("named cache").build_unchecked();
        assert_eq!(cache.inner.name(), Some("named cache"));
    }

    #[cfg_attr(
        miri,
        ignore = "Moka enters crossbeam-epoch operations rejected by Miri Stacked Borrows; native and cargo careful runs cover backing-cache behavior"
    )]
    #[test]
    fn observer_without_value_listener_receives_explicit_removal() {
        futures::executor::block_on(async {
            use std::sync::{Arc, Mutex};

            let observed = Arc::new(Mutex::new(Vec::new()));
            let captured = Arc::clone(&observed);
            let cache = super::InMemoryCache::<u32, u32>::builder()
                .with_removal_observer(move |cause| captured.lock().unwrap().push(cause))
                .build_unchecked();
            cache.insert(1, cachet_tier::CacheEntry::new(53)).await.unwrap();
            cache.invalidate(&1).await.unwrap();
            cache.inner.run_pending_tasks().await;
            assert_eq!(*observed.lock().unwrap(), [crate::RemovalCause::Explicit]);
        });
    }

    #[cfg_attr(
        miri,
        ignore = "Moka enters crossbeam-epoch operations rejected by Miri Stacked Borrows; native and cargo careful runs cover backing-cache behavior"
    )]
    #[test]
    fn with_max_capacity_sets_max_capacity() {
        let cache = InMemoryCache::<String, i32>::with_max_capacity(100);
        assert_eq!(cache.inner.policy().max_capacity(), Some(100));
    }

    #[cfg_attr(
        miri,
        ignore = "Moka enters crossbeam-epoch operations rejected by Miri Stacked Borrows; native and cargo careful runs cover backing-cache behavior"
    )]
    #[test]
    fn len_returns_nonzero_after_insert() {
        futures::executor::block_on(async {
            let cache = InMemoryCache::<String, i32>::new();
            cache.inner.insert("key".to_string(), CacheEntry::new(42)).await;
            cache.inner.run_pending_tasks().await;
            assert!(cache.len().await.expect("len should return Ok") > 0);
        });
    }

    #[cfg_attr(
        miri,
        ignore = "Moka enters crossbeam-epoch operations rejected by Miri Stacked Borrows; native and cargo careful runs cover backing-cache behavior"
    )]
    #[test]
    fn custom_hasher_get_insert_invalidate() {
        futures::executor::block_on(async {
            use std::collections::hash_map::RandomState;

            let cache = InMemoryCache::<String, i32>::builder()
                .with_hasher(RandomState::new())
                .max_capacity(100)
                .build()
                .expect("Failed to build cache");

            cache.insert("key".to_string(), CacheEntry::new(42)).await.unwrap();
            cache.inner.run_pending_tasks().await;

            let value = cache.get(&"key".to_string()).await.unwrap();
            assert_eq!(*value.unwrap().value(), 42);

            assert_eq!(cache.len().await.expect("len should return Ok"), 1);

            cache.invalidate(&"key".to_string()).await.unwrap();
            cache.inner.run_pending_tasks().await;

            let value = cache.get(&"key".to_string()).await.unwrap();
            assert!(value.is_none());
        });
    }

    #[cfg_attr(
        miri,
        ignore = "Moka enters crossbeam-epoch operations rejected by Miri Stacked Borrows; native and cargo careful runs cover backing-cache behavior"
    )]
    #[test]
    fn len_returns_correct_count() {
        futures::executor::block_on(async {
            let cache = InMemoryCache::<String, i32>::new();
            assert_eq!(cache.len().await.expect("len should return Ok"), 0);

            cache
                .insert("key1".to_string(), CacheEntry::new(42))
                .await
                .expect("Insert should succeed");
            cache
                .insert("key2".to_string(), CacheEntry::new(43))
                .await
                .expect("Insert should succeed");
            cache.inner.run_pending_tasks().await;

            assert_eq!(cache.len().await.expect("len should return Ok"), 2);

            cache.invalidate(&"key1".to_string()).await.expect("Invalidate should succeed");
            cache.inner.run_pending_tasks().await;

            assert_eq!(cache.len().await.expect("len should return Ok"), 1);

            cache.clear().await.expect("Clear should succeed");
            cache.inner.run_pending_tasks().await;

            assert_eq!(cache.len().await.expect("len should return Ok"), 0);
        });
    }

    #[cfg_attr(
        miri,
        ignore = "Moka enters crossbeam-epoch operations rejected by Miri Stacked Borrows; native and cargo careful runs cover backing-cache behavior"
    )]
    #[test]
    fn max_capacity_evicts_at_capacity() {
        futures::executor::block_on(async {
            let capacity = 5;
            let cache = InMemoryCache::<String, u64>::builder()
                .max_capacity(capacity)
                .build()
                .expect("Cache should build successfully");
            for i in 0..capacity {
                cache
                    .insert(format!("key{i}"), CacheEntry::new(i))
                    .await
                    .expect("Insert should succeed");
            }
            cache.inner.run_pending_tasks().await;

            // Insert one more entry to trigger eviction
            cache
                .insert(format!("key{capacity}"), CacheEntry::new(capacity))
                .await
                .expect("Insert should succeed");
            cache.inner.run_pending_tasks().await;

            // The cache should only have max_capacity entries
            assert_eq!(cache.len().await.expect("len should return Ok"), capacity);
        });
    }

    #[cfg_attr(
        miri,
        ignore = "Moka enters crossbeam-epoch operations rejected by Miri Stacked Borrows; native and cargo careful runs cover backing-cache behavior"
    )]
    #[test]
    fn on_eviction_receives_key_and_value() {
        futures::executor::block_on(async {
            use std::sync::{Arc as StdArc, Mutex};

            let evicted: StdArc<Mutex<Vec<(String, u64, crate::RemovalCause)>>> = StdArc::new(Mutex::new(Vec::new()));
            let recorder = StdArc::clone(&evicted);

            let capacity = 2;
            let cache = InMemoryCache::<String, u64>::builder()
                .max_capacity(capacity)
                .on_eviction(move |key: StdArc<String>, value, cause| {
                    recorder.lock().unwrap().push(((*key).clone(), value, cause));
                })
                .build()
                .expect("Cache should build successfully");

            // Insert enough entries to force at least one size-based eviction.
            for i in 0..(capacity + 3) {
                cache
                    .insert(format!("key{i}"), CacheEntry::new(i))
                    .await
                    .expect("Insert should succeed");
                cache.inner.run_pending_tasks().await;
            }

            let evictions = evicted.lock().unwrap();
            assert!(!evictions.is_empty(), "at least one size eviction should have fired");
            // Every reported eviction must carry the original key/value pair we inserted.
            for (key, value, cause) in evictions.iter() {
                assert_eq!(*cause, crate::RemovalCause::Size, "capacity churn should evict by size");
                let index: u64 = key
                    .strip_prefix("key")
                    .expect("key uses the 'keyN' format")
                    .parse()
                    .expect("N is numeric");
                assert_eq!(*value, index, "value must match the key it was inserted with");
            }
        });
    }

    #[cfg_attr(
        miri,
        ignore = "Moka enters crossbeam-epoch operations rejected by Miri Stacked Borrows; native and cargo careful runs cover backing-cache behavior"
    )]
    #[test]
    fn eviction_notifies_both_value_listener_and_removal_observer() {
        futures::executor::block_on(async {
            use std::sync::{Arc as StdArc, Mutex};

            // The value listener (on_eviction) and cause-only removal observers use
            // independent channels, so a single eviction must reach both without the
            // value being cloned onto a shared channel.
            let seen: StdArc<Mutex<Vec<(String, u64)>>> = StdArc::new(Mutex::new(Vec::new()));
            let causes: StdArc<Mutex<Vec<crate::RemovalCause>>> = StdArc::new(Mutex::new(Vec::new()));
            let seen_rec = StdArc::clone(&seen);
            let causes_rec = StdArc::clone(&causes);

            let capacity = 2;
            let cache = InMemoryCache::<String, u64>::builder()
                .max_capacity(capacity)
                .with_removal_observer(move |cause| causes_rec.lock().unwrap().push(cause))
                .on_eviction(move |key: StdArc<String>, value, _cause| {
                    seen_rec.lock().unwrap().push(((*key).clone(), value));
                })
                .build()
                .expect("Cache should build successfully");

            // Insert enough entries to force at least one size-based eviction.
            for i in 0..(capacity + 3) {
                cache
                    .insert(format!("key{i}"), CacheEntry::new(i))
                    .await
                    .expect("Insert should succeed");
                cache.inner.run_pending_tasks().await;
            }

            let value_events = seen.lock().unwrap();
            let cause_events = causes.lock().unwrap();
            assert!(!value_events.is_empty(), "value listener should have observed an eviction");
            assert!(!cause_events.is_empty(), "removal observer should have observed an eviction");
            // Both channels observe the same evictions.
            assert_eq!(value_events.len(), cause_events.len(), "both channels must fire once per eviction");
            assert!(
                cause_events.iter().all(|c| *c == crate::RemovalCause::Size),
                "capacity churn should evict by size"
            );
            for (key, value) in value_events.iter() {
                let index: u64 = key
                    .strip_prefix("key")
                    .expect("key uses the 'keyN' format")
                    .parse()
                    .expect("N is numeric");
                assert_eq!(*value, index, "value must match the key it was inserted with");
            }
        });
    }
}
