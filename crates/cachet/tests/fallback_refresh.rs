// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Integration tests for fallback cache refresh behavior.

testing::init_tracing!();

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyspawn::Spawner;
use cachet::{
    Cache, CacheEntry, CacheEventHandler, CacheOperationEvent, CacheTier, CacheTierEvent, Error, InsertOutcome, SizeError, TimeToRefresh,
};
use cachet_tier::MockCache;
use tokio::sync::{Notify, oneshot};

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
