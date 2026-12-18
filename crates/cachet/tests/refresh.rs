// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Refresh through public APIs.

#![cfg(test)]

testing_aids::init_tracing!();

mod support;

#[cfg(feature = "memory")]
mod loader_refresh {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex};
    use std::time::Duration;

    use anyspawn::Spawner;
    use cachet::{
        Cache, CacheEntry, CacheEventHandler, CacheOperationEvent, CacheTierEvent, InsertPolicy, TimeToRefresh, TransformCodec,
        TransformEncoder, infallible_owned,
    };
    use cachet_tier::{CacheOp, CacheTier, Error, InsertOutcome, MockCache};
    use futures::channel::{mpsc, oneshot};
    use futures::{FutureExt, StreamExt};
    use tick::{Clock, ClockControl};

    #[derive(Clone)]
    struct Events {
        outcomes: Arc<Mutex<Vec<(String, u64, bool)>>>,
        operations: Arc<Mutex<Vec<(String, u64, bool)>>>,
        completed: mpsc::UnboundedSender<()>,
    }

    impl CacheEventHandler for Events {
        fn on_tier_event(&self, event: &CacheTierEvent<'_>) {
            self.outcomes
                .lock()
                .unwrap()
                .push((event.outcome.to_owned(), event.request_id, event.fallback));
        }

        fn on_operation_complete(&self, event: &CacheOperationEvent<'_>) {
            self.operations
                .lock()
                .unwrap()
                .push((event.operation.to_owned(), event.request_id, event.coalesced));
            if event.operation == "cache.refresh" {
                assert_ne!(event.request_id, 0);
                self.completed.unbounded_send(()).unwrap();
            }
        }
    }

    fn events() -> (Events, mpsc::UnboundedReceiver<()>) {
        let (completed, receiver) = mpsc::unbounded();
        (
            Events {
                outcomes: Arc::default(),
                operations: Arc::default(),
                completed,
            },
            receiver,
        )
    }

    fn refresh<K: Clone + Eq + std::hash::Hash + Send + 'static>() -> TimeToRefresh<K> {
        TimeToRefresh::new(Duration::from_secs(10), Spawner::new_tokio(None))
    }

    fn run_refresh_test(work: impl Future<Output = ()>) {
        // All dependencies are in memory. Parking means an expected signal cannot arrive.
        tokio::runtime::Builder::new_current_thread()
            .on_thread_park(|| panic!("refresh test cannot complete with no runnable work"))
            .build()
            .unwrap()
            .block_on(work);
    }

    #[cfg(feature = "seismograph")]
    pub(super) fn recorded(kind: seismograph::recorder::event::EventKind) -> Vec<Option<u64>> {
        seismograph::recorder(
            seismograph::recorder::Configuration::default()
                .cache(seismograph::recorder::Policy::enabled())
                .event_capacity_per_thread(seismograph::recorder::EventBufferCapacity::new(1024)),
        );
        let thread = seismograph::recorder::thread_id();
        seismograph::snapshot::decode(
            seismograph::snapshot(seismograph::snapshot::SnapshotOptions::default())
                .unwrap()
                .as_bytes(),
        )
        .unwrap()
        .events
        .events
        .iter()
        .filter(|event| event.thread_id == thread && event.kind == kind)
        .map(seismograph::recorder::event::Event::measurement)
        .collect()
    }

    async fn unexpected_loader<T>() -> Result<T, std::io::Error> {
        panic!("cached hit invoked an unexpected loader")
    }

    fn tracked_loader() -> (
        impl FnOnce() -> std::future::Ready<Result<i32, std::io::Error>> + Send + 'static,
        oneshot::Receiver<()>,
    ) {
        let (invoked, observed) = oneshot::channel();
        (
            move || {
                invoked.send(()).unwrap();
                std::future::ready(Ok(99))
            },
            observed,
        )
    }

    struct HeldReads {
        storage: MockCache<String, i32>,
        reads: Arc<AtomicUsize>,
        released: futures::future::Shared<oneshot::Receiver<()>>,
    }

    #[test]
    fn borrowed_lookup_cannot_consume_a_companion_access_refresh() {
        run_refresh_test(async {
            let control = ClockControl::new();
            let reads = Arc::new(AtomicUsize::new(0));
            let (release_read, held_read) = oneshot::channel();
            let (events, mut completed) = events();
            let cache = Cache::builder::<String, i32>(control.to_clock())
                .storage(HeldReads {
                    storage: MockCache::new(),
                    reads,
                    released: held_read.shared(),
                })
                .loader_time_to_refresh(refresh())
                .stampede_protection()
                .event_handler(events)
                .build();
            cache.insert("key".to_owned(), 1).await.unwrap();
            control.advance(Duration::from_secs(11));
            let borrowed = "borrowed".to_owned();
            let mut ordinary = std::pin::pin!(
                cache.try_get_or_insert("key", || async { Ok::<_, std::io::Error>(i32::try_from(borrowed.len()).unwrap()) })
            );
            assert!(futures::poll!(&mut ordinary).is_pending());
            let (loader, started) = tracked_loader();
            let mut refreshing = std::pin::pin!(cache.try_get_or_insert_refresh("key", loader));
            assert!(futures::poll!(&mut refreshing).is_pending());
            release_read.send(()).unwrap();
            assert_eq!(*ordinary.await.unwrap().value(), 1);
            assert_eq!(*refreshing.await.unwrap().value(), 1);
            started.await.unwrap();
            completed.next().await.unwrap();
            assert_eq!(*cache.get("key").await.unwrap().unwrap().value(), 99);
        });
    }

    impl CacheTier<String, i32> for HeldReads {
        async fn get(&self, key: &String) -> Result<Option<CacheEntry<i32>>, Error> {
            self.reads.fetch_add(1, Ordering::SeqCst);
            self.released.clone().await.unwrap();
            self.storage.get(key).await
        }

        async fn insert(&self, key: String, entry: CacheEntry<i32>) -> Result<InsertOutcome, Error> {
            self.storage.insert(key, entry).await
        }

        async fn invalidate(&self, key: &String) -> Result<(), Error> {
            self.storage.invalidate(key).await
        }

        async fn clear(&self) -> Result<(), Error> {
            self.storage.clear().await
        }
    }

    #[test]
    fn overlapping_hits_share_the_lookup_and_use_only_the_triggering_loader() {
        run_refresh_test(async {
            for stampede in [false, true] {
                for stale in [false, true] {
                    let control = ClockControl::new();
                    let (events, mut completed) = events();
                    let reads = Arc::new(AtomicUsize::new(0));
                    let (release_read, held_read) = oneshot::channel();
                    let builder = Cache::builder::<String, i32>(control.to_clock())
                        .storage(HeldReads {
                            storage: MockCache::new(),
                            reads: Arc::clone(&reads),
                            released: held_read.shared(),
                        })
                        .ttl(Duration::from_mins(1))
                        .loader_time_to_refresh(refresh())
                        .event_handler(events.clone());
                    let cache = if stampede { builder.stampede_protection() } else { builder }.build();
                    cache.insert("key".to_owned(), 1).await.unwrap();
                    events.outcomes.lock().unwrap().clear();
                    events.operations.lock().unwrap().clear();
                    if stale {
                        control.advance(Duration::from_secs(11));
                    }
                    let (started, running) = oneshot::channel();
                    let (release_loader, held_loader) = oneshot::channel();
                    let mut first = std::pin::pin!(cache.try_get_or_insert_refresh("key", move || async move {
                        started.send(()).unwrap();
                        held_loader.await.unwrap();
                        Ok::<_, std::io::Error>(2)
                    }));
                    let (loader, unused) = tracked_loader();
                    let mut second = std::pin::pin!(cache.try_get_or_insert_refresh("key", loader));
                    assert!(futures::poll!(&mut first).is_pending());
                    assert!(futures::poll!(&mut second).is_pending());
                    assert_eq!(reads.load(Ordering::SeqCst), if stampede { 1 } else { 2 });
                    release_read.send(()).unwrap();
                    let original = first.await.unwrap();
                    assert_eq!(*original.value(), 1);
                    assert_eq!(second.await.unwrap(), original);
                    assert!(unused.await.is_err());
                    {
                        let operations = events.operations.lock().unwrap();
                        assert_eq!(operations.len(), 2);
                        assert_ne!(operations[0].1, operations[1].1);
                        assert!(operations.iter().all(|(name, id, coalesced)| {
                            name == "cache.try_get_or_insert_refresh" && *id != 0 && *coalesced == stampede
                        }));
                        let outcomes = events.outcomes.lock().unwrap();
                        assert_eq!(outcomes.len(), if stampede { 1 } else { 2 });
                        assert!(
                            outcomes.iter().all(|(name, id, _)| {
                                name == "cache.hit" && operations.iter().any(|(_, request_id, _)| id == request_id)
                            })
                        );
                    }
                    if stale {
                        running.await.unwrap();
                        release_loader.send(()).unwrap();
                        completed.next().await.unwrap();
                        assert_eq!(*cache.get("key").await.unwrap().unwrap().value(), 2);
                    } else {
                        assert!(running.await.is_err());
                    }
                }
            }
        });
    }

    #[test]
    fn stale_hits_return_before_loading_and_only_one_loader_runs() {
        run_refresh_test(async {
            for stampede in [false, true] {
                #[cfg(feature = "seismograph")]
                let succeeded = recorded(seismograph::recorder::event::EventKind::CacheComputeSucceeded).len();
                #[cfg(feature = "seismograph")]
                let suppressed = recorded(seismograph::recorder::event::EventKind::CacheRefreshSuppressed).len();
                let control = ClockControl::new();
                let clock = control.to_clock();
                let (events, mut completed) = events();
                let builder = Cache::builder::<String, i32>(clock.clone())
                    .loader_time_to_refresh(refresh())
                    .memory()
                    .ttl(Duration::from_mins(1))
                    .event_handler(events.clone());
                let cache = if stampede { builder.stampede_protection() } else { builder }.build();
                cache.insert("key".to_owned(), 1).await.unwrap();
                let original = cache.get("key").await.unwrap().unwrap();
                let (loader, unused) = tracked_loader();
                assert_eq!(cache.try_get_or_insert_refresh("key", loader).await.unwrap(), original);
                assert!(unused.await.is_err());
                control.advance(Duration::from_secs(10));
                let (started, running) = oneshot::channel();
                let (release, held) = oneshot::channel();
                let stale = cache
                    .try_get_or_insert_refresh("key", move || async move {
                        started.send(()).unwrap();
                        held.await.unwrap();
                        Ok::<_, std::io::Error>(2)
                    })
                    .now_or_never()
                    .unwrap()
                    .unwrap();
                assert_eq!(stale, original);
                running.await.unwrap();
                for _ in 0..8 {
                    let (loader, unused) = tracked_loader();
                    assert_eq!(
                        cache.try_get_or_insert_refresh("key", loader).now_or_never().unwrap().unwrap(),
                        original
                    );
                    assert!(unused.await.is_err());
                }
                control.advance(Duration::from_secs(2));
                release.send(()).unwrap();
                completed.next().await.unwrap();
                let replacement = cache.get("key").await.unwrap().unwrap();
                assert_eq!(*replacement.value(), 2);
                assert_eq!(replacement.cached_at(), Some(clock.system_time()));
                control.advance(Duration::from_secs(9));
                let (loader, unused) = tracked_loader();
                assert_eq!(cache.try_get_or_insert_refresh("key", loader).await.unwrap(), replacement);
                assert!(unused.await.is_err());
                assert!(
                    events
                        .outcomes
                        .lock()
                        .unwrap()
                        .iter()
                        .any(|(outcome, id, fallback)| outcome == "cache.refresh_hit" && *id != 0 && !fallback)
                );
                assert!(
                    !events
                        .outcomes
                        .lock()
                        .unwrap()
                        .iter()
                        .any(|(outcome, _, _)| outcome == "cache.refresh_error")
                );
                let operations = events.operations.lock().unwrap();
                let foreground = operations
                    .iter()
                    .filter(|(operation, _, _)| operation == "cache.try_get_or_insert_refresh")
                    .collect::<Vec<_>>();
                assert_eq!(foreground.len(), 11);
                assert!(foreground.iter().all(|(_, id, coalesced)| *id != 0 && *coalesced == stampede));
                let background = operations
                    .iter()
                    .filter(|(operation, _, _)| operation == "cache.refresh")
                    .collect::<Vec<_>>();
                assert_eq!(background.len(), 1);
                assert!(!background[0].2);
                assert!(!foreground.iter().any(|(_, id, _)| *id == background[0].1));
                #[cfg(feature = "seismograph")]
                {
                    assert_eq!(
                        recorded(seismograph::recorder::event::EventKind::CacheComputeSucceeded).len(),
                        succeeded + 1
                    );
                    assert_eq!(
                        &recorded(seismograph::recorder::event::EventKind::CacheRefreshSuppressed)[suppressed..],
                        [Some(0); 8]
                    );
                }
            }
        });
    }

    #[test]
    fn failed_refresh_preserves_expiration_and_releases_the_key_for_a_new_loader() {
        run_refresh_test(async {
            #[cfg(feature = "seismograph")]
            let failed = recorded(seismograph::recorder::event::EventKind::CacheComputeFailed).len();
            let control = ClockControl::new();
            let clock = control.to_clock();
            let (events, mut completed) = events();
            let cache = Cache::builder::<String, i32>(clock)
                .memory()
                .ttl(Duration::from_secs(100))
                .loader_time_to_refresh(refresh())
                .event_handler(events.clone())
                .build();
            for key in ["expires", "retry"] {
                cache
                    .insert(key.to_owned(), CacheEntry::expires_after(1, Duration::from_secs(20)))
                    .await
                    .unwrap();
            }
            let original = cache.get("expires").await.unwrap().unwrap();
            control.advance(Duration::from_secs(11));
            for key in ["expires", "retry"] {
                assert_eq!(
                    cache
                        .try_get_or_insert_refresh(key, || async { Err::<i32, _>(std::io::Error::other("load failed")) })
                        .now_or_never()
                        .unwrap()
                        .unwrap(),
                    original
                );
                completed.next().await.unwrap();
                assert_eq!(cache.get(key).await.unwrap().unwrap(), original);
            }
            assert!(
                events
                    .outcomes
                    .lock()
                    .unwrap()
                    .iter()
                    .any(|(outcome, id, fallback)| outcome == "cache.refresh_error" && *id != 0 && !fallback)
            );
            #[cfg(feature = "seismograph")]
            assert_eq!(
                recorded(seismograph::recorder::event::EventKind::CacheComputeFailed).len(),
                failed + 2
            );
            cache
                .try_get_or_insert_refresh("retry", || async { Ok::<_, std::io::Error>(3) })
                .await
                .unwrap();
            completed.next().await.unwrap();
            assert_eq!(*cache.get("retry").await.unwrap().unwrap().value(), 3);
            control.advance(Duration::from_secs(10));
            assert!(cache.get("expires").await.unwrap().is_none());
        });
    }

    #[tokio::test]
    async fn missing_and_expired_entries_await_the_loader_and_cache_success() {
        for stampede in [false, true] {
            let control = ClockControl::new();
            let (events, _completed) = events();
            let builder = Cache::builder::<String, i32>(control.to_clock())
                .memory()
                .ttl(Duration::from_secs(20))
                .loader_time_to_refresh(refresh())
                .event_handler(events.clone());
            let cache = if stampede { builder.stampede_protection() } else { builder }.build();
            for expired in [false, true] {
                if expired {
                    control.advance(Duration::from_secs(21));
                }
                assert!(cache.get("key").await.unwrap().is_none());
                events.outcomes.lock().unwrap().clear();
                events.operations.lock().unwrap().clear();
                let (release, held) = oneshot::channel();
                let mut loading = std::pin::pin!(cache.try_get_or_insert_refresh("key", move || async move {
                    held.await.unwrap();
                    Ok::<_, std::io::Error>(42)
                }));
                assert!(futures::poll!(&mut loading).is_pending());
                let mut waiting = std::pin::pin!(cache.try_get_or_insert_refresh("key", unexpected_loader));
                if stampede {
                    assert!(futures::poll!(&mut waiting).is_pending());
                }
                release.send(()).unwrap();
                let loaded = loading.await.unwrap();
                assert_eq!(*loaded.value(), 42);
                if stampede {
                    assert_eq!(waiting.await.unwrap(), loaded);
                }
                {
                    let operations = events.operations.lock().unwrap();
                    assert_eq!(operations.len(), if stampede { 2 } else { 1 });
                    assert!(
                        operations.iter().all(|(name, id, coalesced)| {
                            name == "cache.try_get_or_insert_refresh" && *id != 0 && *coalesced == stampede
                        })
                    );
                    if stampede {
                        assert_ne!(operations[0].1, operations[1].1);
                    }
                    let outcomes = events.outcomes.lock().unwrap();
                    assert!(outcomes.iter().all(|(_, id, _)| *id == operations[0].1));
                    assert_eq!(
                        outcomes.iter().map(|(name, _, _)| name.as_str()).collect::<Vec<_>>(),
                        [if expired { "cache.expired" } else { "cache.miss" }, "cache.inserted"]
                    );
                }
                assert_eq!(cache.get("key").await.unwrap().unwrap(), loaded);
            }
        }
    }

    #[tokio::test]
    async fn foreground_loader_panics_become_errors_with_one_completion_under_stampede_protection() {
        let (events, _completed) = events();
        let cache = Cache::builder::<String, i32>(Clock::new_frozen())
            .storage(MockCache::new())
            .loader_time_to_refresh(refresh())
            .stampede_protection()
            .event_handler(events.clone())
            .build();
        let error = cache.try_get_or_insert_refresh("key", unexpected_loader).await.unwrap_err();
        assert_eq!(
            error.source_as::<uniflight::LeaderPanicked>().unwrap().message(),
            "cached hit invoked an unexpected loader"
        );
        let operations = events.operations.lock().unwrap();
        assert_eq!(operations.len(), 1);
        assert_eq!(operations[0].0, "cache.try_get_or_insert_refresh");
        assert_ne!(operations[0].1, 0);
        assert!(operations[0].2);
        let outcomes = events.outcomes.lock().unwrap();
        assert_eq!(outcomes.len(), 1);
        assert_eq!(outcomes[0].0, "cache.miss");
        assert_eq!(outcomes[0].1, operations[0].1);
    }

    #[test]
    fn rejected_background_insert_keeps_the_old_entry_and_reports_rejection() {
        run_refresh_test(async {
            let control = ClockControl::new();
            let (events, mut completed) = events();
            let cache = Cache::builder::<String, i32>(control.to_clock())
                .memory()
                .loader_time_to_refresh(refresh())
                .insert_policy(InsertPolicy::when(|entry: &CacheEntry<i32>| *entry.value() == 1))
                .event_handler(events.clone())
                .build();
            cache.insert("key".to_owned(), 1).await.unwrap();
            let original = cache.get("key").await.unwrap().unwrap();
            control.advance(Duration::from_secs(11));
            cache
                .try_get_or_insert_refresh("key", || async { Ok::<_, std::io::Error>(2) })
                .await
                .unwrap();
            completed.next().await.unwrap();
            assert_eq!(cache.get("key").await.unwrap().unwrap(), original);
            assert!(
                events
                    .outcomes
                    .lock()
                    .unwrap()
                    .iter()
                    .any(|(outcome, _, _)| outcome == "cache.insert_rejected")
            );
        });
    }

    #[test]
    fn read_errors_propagate_without_invoking_the_loader() {
        run_refresh_test(async {
            let storage = MockCache::new();
            storage.fail_when(|operation| matches!(operation, CacheOp::Get(_)));
            let (events, _completed) = events();
            let cache = Cache::builder::<String, i32>(Clock::new_frozen())
                .storage(storage)
                .loader_time_to_refresh(refresh())
                .event_handler(events.clone())
                .build();
            let (loader, unused) = tracked_loader();
            let error = cache.try_get_or_insert_refresh("key", loader).await.unwrap_err();
            assert!(error.to_string().contains("mock: get failed"));
            assert!(unused.await.is_err());
            let operations = events.operations.lock().unwrap();
            assert_eq!(operations.len(), 1);
            assert_eq!(operations[0].0, "cache.try_get_or_insert_refresh");
            assert_ne!(operations[0].1, 0);
            assert!(!operations[0].2);
        });
    }

    #[test]
    fn failed_background_insert_preserves_the_entry_reports_error_and_releases_the_key() {
        run_refresh_test(async {
            let control = ClockControl::new();
            let storage = MockCache::new();
            let (events, mut completed) = events();
            let cache = Cache::builder::<String, i32>(control.to_clock())
                .storage(storage.clone())
                .ttl(Duration::from_secs(20))
                .loader_time_to_refresh(refresh())
                .event_handler(events.clone())
                .build();
            cache.insert("key".to_owned(), 1).await.unwrap();
            let original = cache.get("key").await.unwrap().unwrap();
            control.advance(Duration::from_secs(11));
            storage.fail_when(|operation| matches!(operation, CacheOp::Insert { .. }));
            assert_eq!(
                cache
                    .try_get_or_insert_refresh("key", || async { Ok::<_, std::io::Error>(2) })
                    .await
                    .unwrap(),
                original
            );
            completed.next().await.unwrap();
            assert_eq!(cache.get("key").await.unwrap().unwrap(), original);
            let outcomes = events.outcomes.lock().unwrap().clone();
            let errors = outcomes
                .iter()
                .filter(|(outcome, _, _)| outcome == "cache.refresh_error")
                .collect::<Vec<_>>();
            assert_eq!(errors.len(), 1);
            assert_ne!(errors[0].1, 0);
            assert!(!errors[0].2);
            assert!(
                outcomes
                    .iter()
                    .any(|(outcome, id, fallback)| outcome == "cache.insert_error" && *id == errors[0].1 && !fallback)
            );
            storage.clear_failures();
            cache
                .try_get_or_insert_refresh("key", || async { Ok::<_, std::io::Error>(3) })
                .await
                .unwrap();
            completed.next().await.unwrap();
            assert_eq!(*cache.get("key").await.unwrap().unwrap().value(), 3);
        });
    }

    async fn assert_refreshes(cache: Cache<String, String>, control: &ClockControl, completed: &mut mpsc::UnboundedReceiver<()>) {
        cache.insert("1".to_owned(), "1".to_owned()).await.unwrap();
        control.advance(Duration::from_secs(11));
        assert_eq!(
            cache
                .try_get_or_insert_refresh("1", || async { Ok::<_, std::io::Error>("2".to_owned()) })
                .now_or_never()
                .unwrap()
                .unwrap()
                .value(),
            "1"
        );
        completed.next().await.unwrap();
        assert_eq!(cache.get("1").await.unwrap().unwrap().value(), "2");
    }

    #[test]
    fn loader_configuration_survives_fallback_and_transform_composition() {
        run_refresh_test(async {
            let control = ClockControl::new();
            let clock = control.to_clock();
            let (events, mut completed) = events();
            let builder = || {
                Cache::builder::<String, String>(clock.clone())
                    .loader_time_to_refresh(refresh())
                    .storage(MockCache::new())
                    .event_handler(events.clone())
            };
            let fallback = || Cache::builder::<String, String>(clock.clone()).storage(MockCache::new());
            assert_refreshes(
                builder().fallback(fallback()).fallback(fallback()).build(),
                &control,
                &mut completed,
            )
            .await;
            let encoder = || TransformEncoder::new(|key: &String| key.parse::<i32>());
            let codec = || {
                TransformCodec::new(
                    |value: &String| value.parse::<i32>(),
                    infallible_owned(|value: i32| value.to_string()),
                )
            };
            assert_refreshes(
                builder()
                    .transform(encoder(), codec())
                    .fallback(Cache::builder::<i32, i32>(clock.clone()).storage(MockCache::new()))
                    .fallback(Cache::builder::<i32, i32>(clock.clone()).storage(MockCache::new()))
                    .build(),
                &control,
                &mut completed,
            )
            .await;
            assert_refreshes(
                builder()
                    .fallback(fallback())
                    .transform(encoder(), codec())
                    .fallback(Cache::builder::<i32, i32>(clock.clone()).storage(MockCache::new()))
                    .build(),
                &control,
                &mut completed,
            )
            .await;
        });
    }

    #[tokio::test]
    async fn unconfigured_companion_and_existing_borrowed_loaders_keep_foreground_behavior() {
        let (events, _completed) = events();
        let cache = Cache::builder::<String, usize>(Clock::new_frozen())
            .memory()
            .event_handler(events.clone())
            .build();
        let borrowed = "borrowed".to_owned();
        assert_eq!(
            *cache
                .try_get_or_insert("borrowed", || async { Ok::<_, std::io::Error>(borrowed.len()) })
                .await
                .unwrap()
                .value(),
            8
        );
        assert_eq!(
            *cache
                .try_get_or_insert_refresh("owned", || async { Ok::<_, std::io::Error>(9) })
                .await
                .unwrap()
                .value(),
            9
        );
        assert_eq!(
            *cache.try_get_or_insert_refresh("owned", unexpected_loader).await.unwrap().value(),
            9
        );
        assert_eq!(
            events
                .operations
                .lock()
                .unwrap()
                .iter()
                .map(|(operation, _, _)| operation.as_str())
                .collect::<Vec<_>>(),
            vec!["cache.try_get_or_insert"; 3]
        );
    }
}

mod refresh {
    use std::time::{Duration, SystemTime};

    use anyspawn::Spawner;
    use cachet::{Cache, CacheEntry, CacheTier, TimeToRefresh};
    use cachet_tier::MockCache;
    use tick::Clock;

    fn create_refresh() -> TimeToRefresh<String> {
        TimeToRefresh::new(Duration::from_mins(1), Spawner::new_tokio(None))
    }

    fn starts_refresh(refresh: TimeToRefresh<String>, cached_at: SystemTime, now: SystemTime) -> bool {
        let runtime = tokio::runtime::Builder::new_current_thread().build().unwrap();
        let _runtime_guard = runtime.enter();
        futures::executor::block_on(async {
            let clock = Clock::new_frozen_at(now);
            let primary = MockCache::new();
            let fallback = MockCache::<String, i32>::new();
            let mut entry = CacheEntry::new(42);
            entry.ensure_cached_at(cached_at);
            primary.insert("key".to_string(), entry).await.unwrap();
            let cache = Cache::builder(clock.clone())
                .storage(primary)
                .fallback(Cache::builder(clock).storage(fallback))
                .time_to_refresh(refresh)
                .build();
            assert_eq!(*cache.get("key").await.unwrap().unwrap().value(), 42);
            runtime.metrics().num_alive_tasks() != 0
        })
    }
    #[test]
    fn time_to_refresh_new() {
        let refresh = create_refresh();

        assert_eq!(refresh.duration, Duration::from_mins(1));
    }

    #[test]
    fn time_to_refresh_duration_access() {
        let refresh: TimeToRefresh<String> = TimeToRefresh::new(Duration::from_mins(5), Spawner::new_tokio(None));

        assert_eq!(refresh.duration, Duration::from_mins(5));
    }

    #[test]
    fn time_to_refresh_debug() {
        let refresh = create_refresh();
        let debug_str = format!("{refresh:?}");
        assert!(debug_str.contains("TimeToRefresh"), "got: {debug_str}");
        assert!(debug_str.contains("duration"), "got: {debug_str}");
    }

    #[test]
    fn time_to_refresh_should_refresh_false_when_recent() {
        let refresh = create_refresh();
        let clock = Clock::new_frozen();

        // An entry cached at the current time should not need refresh yet
        let now = clock.system_time();
        assert!(!starts_refresh(refresh, now, now));
    }

    #[test]
    fn time_to_refresh_should_refresh_true_when_clock_goes_backward() {
        let refresh: TimeToRefresh<String> = TimeToRefresh::new(Duration::from_mins(5), Spawner::new_tokio(None));
        let clock = Clock::new_frozen();

        // cached_at in the future relative to now causes duration_since to return Err
        let now = clock.system_time();
        let cached_at = now + Duration::from_hours(1);
        assert!(
            starts_refresh(refresh, cached_at, now),
            "should return true when system time goes backward"
        );
    }

    #[test]
    fn time_to_refresh_should_refresh_true_after_duration() {
        let refresh: TimeToRefresh<String> = TimeToRefresh::new(Duration::from_mins(1), Spawner::new_tokio(None));
        let clock = Clock::new_frozen();

        // cached_at is 61 seconds before now, exceeding the 60s refresh duration
        let now = clock.system_time();
        let cached_at = now - Duration::from_secs(61);

        assert!(starts_refresh(refresh, cached_at, now));
    }
}

mod refresh_paths {
    use std::sync::Mutex;
    use std::time::Duration;

    use cachet::{Cache, CacheEntry, CacheTier, Error, InsertOutcome, InsertPolicy, SizeError, TimeToRefresh};
    use cachet_tier::MockCache;
    use futures::channel::oneshot;
    use futures::executor::block_on;
    use tick::Clock;

    #[derive(Debug)]
    struct StalePrimary {
        storage: MockCache<String, i32>,
        clock: Clock,
    }

    impl CacheTier<String, i32> for StalePrimary {
        async fn get(&self, _: &String) -> Result<Option<CacheEntry<i32>>, Error> {
            let mut entry = CacheEntry::new(0);
            entry.ensure_cached_at(self.clock.system_time() - Duration::from_mins(1));
            Ok(Some(entry))
        }
        async fn insert(&self, key: String, entry: CacheEntry<i32>) -> Result<InsertOutcome, Error> {
            self.storage.insert(key, entry).await
        }
        async fn invalidate(&self, key: &String) -> Result<(), Error> {
            self.storage.invalidate(key).await
        }
        async fn clear(&self) -> Result<(), Error> {
            self.storage.clear().await
        }
        async fn len(&self) -> Result<u64, SizeError> {
            self.storage.len().await
        }
    }

    use crate::support::Completion;

    fn run_refresh(primary: MockCache<String, i32>, fallback: MockCache<String, i32>, policy: InsertPolicy<i32>, reads: usize) {
        let runtime = tokio::runtime::Builder::new_current_thread().build().unwrap();
        runtime.block_on(async {
            let (sender, completed) = oneshot::channel();
            let clock = Clock::new_frozen();
            let builder = Cache::builder(clock.clone())
                .name("test")
                .storage(StalePrimary {
                    storage: primary,
                    clock: clock.clone(),
                })
                .insert_policy(policy)
                .event_handler(Completion(Mutex::new(Some(sender))));
            #[cfg(feature = "logs")]
            let builder = builder.enable_logs();
            let cache = builder
                .fallback(Cache::builder(clock).storage(fallback))
                .time_to_refresh(TimeToRefresh::new(Duration::ZERO, anyspawn::Spawner::new_tokio(None)))
                .build();
            for _ in 0..reads {
                assert!(cache.get("key").await.unwrap().is_some());
            }
            completed.await.unwrap();
        });
    }

    #[cfg(feature = "logs")]
    #[test]
    fn fallback_miss_logs_refresh_miss_telemetry() {
        let capture = testing_aids::tracing_logs::Capture::new();
        let _guard = tracing::subscriber::set_default(capture.subscriber());
        run_refresh(MockCache::new(), MockCache::new(), InsertPolicy::always(), 1);
        capture.assert_contains(cachet::telemetry::attributes::FIELD_EVENT);
        capture.assert_contains(cachet::telemetry::attributes::EVENT_REFRESH_MISS);
    }

    #[cfg(feature = "logs")]
    #[test]
    fn fallback_error_logs_refresh_error_telemetry() {
        let capture = testing_aids::tracing_logs::Capture::new();
        let _guard = tracing::subscriber::set_default(capture.subscriber());
        let fallback = MockCache::new();
        fallback.fail_when(|_| true);
        run_refresh(MockCache::new(), fallback, InsertPolicy::always(), 1);
        capture.assert_contains(cachet::telemetry::attributes::FIELD_EVENT);
        capture.assert_contains(cachet::telemetry::attributes::EVENT_REFRESH_ERROR);
    }

    #[test]
    fn hit_no_promote() {
        let primary = MockCache::new();
        let fallback = MockCache::new();
        block_on(fallback.insert("key".to_string(), CacheEntry::new(42))).unwrap();
        run_refresh(primary.clone(), fallback, InsertPolicy::never(), 1);
        assert!(block_on(primary.get(&"key".to_string())).unwrap().is_none());
    }

    #[test]
    fn hit_with_promote() {
        let primary = MockCache::new();
        let fallback = MockCache::new();
        block_on(fallback.insert("key".to_string(), CacheEntry::new(42))).unwrap();
        run_refresh(primary.clone(), fallback, InsertPolicy::always(), 1);
        let result = block_on(primary.get(&"key".to_string())).unwrap();
        assert!(result.is_some());
        assert_eq!(*result.unwrap().value(), 42);
    }

    #[test]
    fn promote_error() {
        let primary = MockCache::new();
        primary.fail_when(|_| true);
        let fallback = MockCache::new();
        block_on(fallback.insert("key".to_string(), CacheEntry::new(42))).unwrap();
        run_refresh(primary, fallback, InsertPolicy::always(), 1);
    }

    #[cfg_attr(miri, ignore)]
    #[test]
    fn do_refresh_already_in_flight_returns_early() {
        #[cfg(all(feature = "seismograph", feature = "memory"))]
        let before = super::loader_refresh::recorded(seismograph::recorder::event::EventKind::CacheRefreshSuppressed).len();
        let fallback = MockCache::new();
        run_refresh(MockCache::new(), fallback.clone(), InsertPolicy::always(), 2);
        assert_eq!(fallback.operations().len(), 1);
        #[cfg(all(feature = "seismograph", feature = "memory"))]
        assert_eq!(
            &super::loader_refresh::recorded(seismograph::recorder::event::EventKind::CacheRefreshSuppressed)[before..],
            [Some(1)]
        );
    }
}
