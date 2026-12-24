// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Integration tests for the Serialization API.

#![cfg(feature = "serialize")]
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, LazyLock};

use bytesbuf::mem::{CallbackMemory, GlobalPool, OpaqueMemory};
use bytesbuf::{BytesBuf, BytesView};
use cachet::{Cache, CacheOp, CacheTier, MockCache};
use thread_aware::{Thread, ThreadAware};
use tick::Clock;

static MEMORY: LazyLock<GlobalPool> = LazyLock::new(GlobalPool::new);

#[test]
fn serialization_builders_accept_global_pools() {
    futures::executor::block_on(async {
        let clock = Clock::new_frozen();
        let primary = MockCache::<String, String>::new();
        let fallback = MockCache::<String, String>::new();
        let serialized = MockCache::<BytesView, BytesView>::new();
        let cache = Cache::builder(clock.clone())
            .storage(primary.clone())
            .fallback(Cache::builder(clock.clone()).storage(fallback.clone()))
            .serialize(MEMORY.clone())
            .fallback(Cache::builder(clock.clone()).storage(serialized.clone()))
            .build();

        let key = "key".to_string();
        cache.insert(key.clone(), "value".to_string()).await.unwrap();
        primary.invalidate(&key).await.unwrap();
        fallback.invalidate(&key).await.unwrap();
        assert_eq!(cache.get(&key).await.unwrap().unwrap().value(), "value");

        let reader = Cache::builder::<String, String>(clock.clone())
            .storage(MockCache::new())
            .serialize(MEMORY.clone())
            .fallback(Cache::builder(clock).storage(serialized))
            .build();
        assert_eq!(reader.get(&key).await.unwrap().unwrap().value(), "value");
    });
}

/// Test data that records reservations and forwards them to a real memory provider.
#[derive(Debug)]
struct CountingMemoryData {
    inner: GlobalPool,
    reservations: Arc<AtomicUsize>,
    clones: Arc<AtomicUsize>,
}

impl Clone for CountingMemoryData {
    fn clone(&self) -> Self {
        // SeqCst keeps clone observations ordered with the assertion loads.
        self.clones.fetch_add(1, Ordering::SeqCst);
        Self {
            inner: self.inner.clone(),
            reservations: Arc::clone(&self.reservations),
            clones: Arc::clone(&self.clones),
        }
    }
}

impl ThreadAware for CountingMemoryData {
    fn relocate(&mut self, source: Option<&Thread>, destination: &Thread) {
        self.inner.relocate(source, destination);
    }
}

/// Increments the reservation counter before the provider reserves the requested memory.
fn count_reserve(data: &CountingMemoryData, min_bytes: usize) -> BytesBuf {
    // SeqCst makes every increment and assertion load share one global order.
    // The test only needs the final observed total, but this ordering is conservative
    // and keeps that total independent of scheduling order.
    data.reservations.fetch_add(1, Ordering::SeqCst);
    data.inner.reserve(min_bytes)
}

/// Creates an opaque provider with an observable reservation count for public API tests.
fn counting_memory() -> (OpaqueMemory, Arc<AtomicUsize>, Arc<AtomicUsize>) {
    let reservations = Arc::new(AtomicUsize::new(0));
    let clones = Arc::new(AtomicUsize::new(0));
    let provider = CallbackMemory::new(
        CountingMemoryData {
            inner: MEMORY.clone(),
            reservations: Arc::clone(&reservations),
            clones: Arc::clone(&clones),
        },
        count_reserve,
    );
    (OpaqueMemory::new(provider), reservations, clones)
}

#[test]
fn serialize_encode_decode_returns_correct_output() {
    futures::executor::block_on(async {
        let (memory, reservations, clones) = counting_memory();
        let mock_cache_before = MockCache::<String, String>::new();
        let mock_cache_after = MockCache::<BytesView, BytesView>::new();
        let cache = Cache::builder(Clock::new_frozen())
            .storage(mock_cache_before.clone())
            .serialize(memory)
            .fallback(Cache::builder(Clock::new_frozen()).storage(mock_cache_after.clone()))
            .build();
        let initial_clones = clones.load(Ordering::SeqCst);
        let expected_key = "greeting".to_string();
        let expected_value = "Hello, world!".to_string();
        cache
            .insert(expected_key.clone(), expected_value.clone())
            .await
            .expect("Insert failed");

        // Remove from the pre-transform cache to force the get to hit the post-transform cache.
        mock_cache_before.invalidate(&expected_key).await.expect("Invalidate failed");

        // Get the value — this should deserialize from the post-transform cache.
        let actual_value = cache.get(&expected_key).await.expect("Should be Ok").expect("Should be Some");

        // Verify the pre-transform cache saw the correct operations with original types.
        let before_ops = mock_cache_before.operations();
        assert_eq!(before_ops.len(), 4);
        assert!(matches!(&before_ops[0], CacheOp::Insert { key, entry } if key == &expected_key && entry.value() == &expected_value));
        assert!(matches!(&before_ops[1], CacheOp::Invalidate(k) if k == &expected_key));
        assert!(matches!(&before_ops[2], CacheOp::Get(k) if k == &expected_key));
        // [3] is the promotion insert from fallback hit
        assert!(matches!(&before_ops[3], CacheOp::Insert { key, entry } if key == &expected_key && entry.value() == &expected_value));

        // Verify the post-transform cache received serialized operations.
        let after_ops = mock_cache_after.operations();
        assert_eq!(after_ops.len(), 2);
        // Our encoder prepends a FORMAT_VERSION byte (0x01) before the postcard payload.
        let mut serialized_key = vec![1u8];
        serialized_key.extend_from_slice(&postcard::to_allocvec(&expected_key).expect("postcard serialization should not fail"));
        let mut serialized_value = vec![1u8];
        serialized_value.extend_from_slice(&postcard::to_allocvec(&expected_value).expect("postcard serialization should not fail"));
        assert!(
            matches!(&after_ops[0], CacheOp::Insert { key, entry } if *key == serialized_key.as_slice() && *entry.value() == serialized_value.as_slice())
        );
        assert!(matches!(&after_ops[1], CacheOp::Get(k) if *k == serialized_key.as_slice()));

        // Verify the round-trip: value was serialized, stored, fetched, and deserialized correctly.
        assert_eq!(*actual_value.value(), expected_value);
        assert_eq!(clones.load(Ordering::SeqCst), initial_clones);
        // Separate codec checks prove key and value provider forwarding.
        // This pipeline check only observes aggregate reservation activity.
        assert!(
            reservations.load(Ordering::SeqCst) >= 2,
            "serialization pipeline should reserve memory from the caller provider"
        );
    });
}

#[test]
fn serialize_on_fallback_builder() {
    futures::executor::block_on(async {
        let (memory, reservations, clones) = counting_memory();
        // Test .serialize() on a FallbackBuilder (not just CacheBuilder).
        let l1 = MockCache::<String, String>::new();
        let l2 = MockCache::<String, String>::new();
        let l3 = MockCache::<BytesView, BytesView>::new();

        let cache = Cache::builder(Clock::new_frozen())
            .storage(l1)
            .fallback(Cache::builder(Clock::new_frozen()).storage(l2))
            .serialize(memory)
            .fallback(Cache::builder(Clock::new_frozen()).storage(l3.clone()))
            .build();
        let initial_clones = clones.load(Ordering::SeqCst);

        cache.insert("key".to_string(), "value".to_string()).await.expect("Insert failed");

        // The L3 (post-serialize) tier should have received serialized bytes.
        let l3_ops = l3.operations();
        assert_eq!(l3_ops.len(), 1);
        assert!(matches!(&l3_ops[0], CacheOp::Insert { .. }));
        assert_eq!(clones.load(Ordering::SeqCst), initial_clones);
        assert!(
            reservations.load(Ordering::SeqCst) >= 2,
            "fallback serialization should use caller memory for key and value allocations"
        );
    });
}

#[cfg_attr(
    all(miri, windows),
    ignore = "Tokio multi-thread runtime initialization opens Windows IOCP; native and cargo careful runs cover concurrent serialization"
)]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrent_serialize_from_multiple_tasks() {
    let mock_after = MockCache::<BytesView, BytesView>::new();
    let cache = Arc::new(
        Cache::builder(Clock::new_frozen())
            .storage(MockCache::<String, String>::new())
            .serialize(MEMORY.clone())
            .fallback(Cache::builder(Clock::new_frozen()).storage(mock_after.clone()))
            .build(),
    );

    // Spawn multiple tasks that serialize concurrently across different threads.
    let mut handles = Vec::new();
    for i in 0..20 {
        let cache = Arc::clone(&cache);
        handles.push(tokio::spawn(async move {
            let key = format!("key-{i}");
            let value = format!("value-{i}");
            cache.insert(key.clone(), value.clone()).await.expect("Insert failed");
            let result = cache.get(&key).await.expect("Get failed").expect("Should be Some");
            assert_eq!(*result.value(), value);
        }));
    }

    for handle in handles {
        handle.await.expect("Task panicked");
    }

    // All 20 inserts should have reached the post-serialize tier with correct content.
    let after_ops = mock_after.operations();
    let insert_count = after_ops.iter().filter(|op| matches!(op, CacheOp::Insert { .. })).count();
    assert_eq!(insert_count, 20);

    // Verify each insert has the expected serialized key and value.
    for i in 0..20 {
        let expected_key = format!("key-{i}");
        let expected_value = format!("value-{i}");
        // Our encoder prepends a FORMAT_VERSION byte (0x01) before the postcard payload.
        let mut serialized_key = vec![1u8];
        serialized_key.extend_from_slice(&postcard::to_allocvec(&expected_key).expect("postcard serialization should not fail"));
        let mut serialized_value = vec![1u8];
        serialized_value.extend_from_slice(&postcard::to_allocvec(&expected_value).expect("postcard serialization should not fail"));
        assert!(
            after_ops.iter().any(|op| matches!(op, CacheOp::Insert { key, entry } if *key == serialized_key.as_slice() && *entry.value() == serialized_value.as_slice())),
            "missing serialized insert for {expected_key}={expected_value}"
        );
    }
}

#[cfg_attr(
    all(miri, windows),
    ignore = "Tokio multi-thread runtime initialization opens Windows IOCP; native and cargo careful runs cover serialized-tier round trips across separate Tokio tasks"
)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn serialize_on_one_thread_deserialize_on_another() {
    let mock_before = MockCache::<String, String>::new();
    let cache = Arc::new(
        Cache::builder(Clock::new_frozen())
            .storage(mock_before.clone())
            .serialize(MEMORY.clone())
            .fallback(Cache::builder(Clock::new_frozen()).storage(MockCache::<BytesView, BytesView>::new()))
            .build(),
    );

    // Insert on one task (may run on any worker thread).
    let cache_clone = Arc::clone(&cache);
    tokio::spawn(async move {
        cache_clone
            .insert("cross-thread".to_string(), "hello from another task".to_string())
            .await
            .expect("Insert failed");
    })
    .await
    .expect("Insert task panicked");

    // Invalidate from primary so get must deserialize from the serialized tier.
    mock_before
        .invalidate(&"cross-thread".to_string())
        .await
        .expect("Invalidate failed");

    // Get on another task (may run on a different worker thread).
    let cache_clone = Arc::clone(&cache);
    let result = tokio::spawn(async move {
        cache_clone
            .get(&"cross-thread".to_string())
            .await
            .expect("Get failed")
            .expect("Should be Some")
    })
    .await
    .expect("Get task panicked");

    assert_eq!(*result.value(), "hello from another task");
}

testing::init_tracing!();
