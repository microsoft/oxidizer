// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Tests sink integration through the public extension API.

#![expect(clippy::unwrap_used, reason = "test failures use unwrap for concise backtraces")]

use std::future::poll_fn;
use std::panic::{RefUnwindSafe, UnwindSafe};
use std::sync::{Arc, Mutex, PoisonError};
use std::task::Poll;
use std::thread::ThreadId;

use arty::core::{Thread, ThreadAware};
use arty::runtime::hook::{HookFn, TaskObserver, TaskSpawn};
use arty::runtime::{Runtime, ThreadPool};
use observed::Sink;
use observed::context::{Transfer, TransferGuard};
use observed::enrichment::{EnrichFnExt, EnrichFutureExt, Enrichment, EnrichmentEntry};
use observed_arty::{ObservedExt as _, ObservedOptions};
use static_assertions::{assert_impl_all, assert_not_impl_any};

assert_impl_all!(ObservedOptions: Clone, Send, Sync);
assert_not_impl_any!(ObservedOptions: Copy);
// Sink callbacks do not promise unwind safety.
assert_not_impl_any!(ObservedOptions: UnwindSafe, RefUnwindSafe);

struct Layer(&'static str, i64);

impl Enrichment for Layer {
    fn into_entries(self) -> Vec<EnrichmentEntry> {
        vec![EnrichmentEntry::unclassified(self.0, self.1)]
    }
}

fn sink() -> Sink {
    Sink::builder("observed_arty_test").build()
}

fn active_keys(sink: &Sink) -> Vec<String> {
    sink.current_enrichments().iter().map(|entry| entry.key().to_string()).collect()
}

fn stop_bounded(runtime: Runtime) {
    // Ordinary tests use the shared shutdown deadline. Mutation runs leave
    // timeout reporting to Gamma.
    testing_aids::execute_or_abandon(move || runtime.stop()).unwrap().unwrap();
}

#[derive(Debug, Eq, PartialEq)]
struct RestorationObservation {
    thread: ThreadId,
    outcome: Poll<()>,
    keys: Vec<String>,
}

#[derive(Clone, Default)]
struct RestorationLog(Arc<Mutex<Vec<RestorationObservation>>>);

impl RestorationLog {
    fn take(&self) -> Vec<RestorationObservation> {
        std::mem::take(&mut *self.0.lock().unwrap_or_else(PoisonError::into_inner))
    }
}

#[derive(Clone)]
struct RestorationProbeFactory {
    sink: Sink,
    worker_context: Transfer,
    observations: RestorationLog,
}

impl ThreadAware for RestorationProbeFactory {
    fn relocate(&mut self, source: Option<&Thread>, destination: &Thread) {
        self.sink.relocate(source, destination);
        self.worker_context.relocate(source, destination);
    }
}

/// Checks the worker baseline after the integration restores its poll context.
struct RestorationProbe {
    sink: Sink,
    /// Transferable baseline installed on the target worker for the probe.
    worker_context: Transfer,
    /// Keeps the baseline active until the probe records the poll result.
    guard: Option<TransferGuard>,
    observations: RestorationLog,
}

impl RestorationProbe {
    fn new(factory: RestorationProbeFactory) -> Self {
        Self {
            sink: factory.sink,
            worker_context: factory.worker_context,
            guard: None,
            observations: factory.observations,
        }
    }
}

impl TaskObserver for RestorationProbe {
    fn poll_start(&mut self) {
        self.guard = Some(self.worker_context.apply_current_thread());
    }

    fn poll_end(&mut self, outcome: Poll<()>) {
        let observation = RestorationObservation {
            thread: std::thread::current().id(),
            outcome,
            keys: active_keys(&self.sink),
        };
        self.observations.0.lock().unwrap_or_else(PoisonError::into_inner).push(observation);
        self.guard = None;
    }
}

fn restoration_probe(factory: RestorationProbeFactory) -> HookFn<TaskSpawn, RestorationProbeFactory> {
    HookFn::<TaskSpawn, _>::new(factory, |event, factory| {
        if active_keys(&factory.sink) == ["parent"] {
            event.observe_with(factory.clone(), RestorationProbe::new);
        }
        Ok(())
    })
}

#[test]
fn options_convert_from_sink() {
    let sink = sink();
    let owned = ObservedOptions::from(sink.clone());
    let borrowed = ObservedOptions::from(&sink);

    assert_eq!(owned.sink().id(), sink.id());
    assert_eq!(borrowed.sink().id(), sink.id());
    (|| {
        assert_eq!(active_keys(owned.sink()), ["input"]);
        assert_eq!(active_keys(borrowed.sink()), ["input"]);
    })
    .enrich(&sink, Layer("input", 1))();
}

#[test]
fn builder_transfers_nested_enrichment_to_another_worker_and_restores_context() {
    let sink = sink();
    let observations = RestorationLog::default();
    let worker_context = (|| sink.transfer_context()).enrich(&sink, Layer("worker", 0))();
    let runtime = Runtime::builder()
        .thread_pool(ThreadPool::new().async_workers(2))
        // Start hooks run in registration order and end hooks in reverse.
        // Register first to observe the baseline after Observed drops its guard.
        .on(restoration_probe(RestorationProbeFactory {
            sink: sink.clone(),
            worker_context,
            observations: observations.clone(),
        }))
        .enable_observed(sink.clone())
        .build()
        .unwrap();
    let (scheduler, source, target) = runtime
        .scheduler()
        .block_on(async |cx| {
            let mut workers = cx.control().workers();
            (cx.scheduler().clone(), workers.next().unwrap(), workers.next().unwrap())
        })
        .unwrap();
    assert_ne!(source.id(), target.id());

    let parent = scheduler.spawn_at(
        &source,
        (scheduler.clone(), target.clone(), sink),
        |(scheduler, target, sink)| async move {
            async {
                scheduler
                    .spawn_at(&target, sink.clone(), |sink| {
                        {
                            let sink = sink.clone();
                            let mut polls = 0;
                            poll_fn(move |cx| {
                                assert_eq!(active_keys(&sink), ["parent", "child"]);
                                polls += 1;
                                if polls == 1 {
                                    cx.waker().wake_by_ref();
                                    Poll::Pending
                                } else {
                                    Poll::Ready(())
                                }
                            })
                        }
                        .enrich(&sink, Layer("child", 2))
                    })
                    .await
                    .unwrap();
            }
            .enrich(&sink, Layer("parent", 1))
            .await;
        },
    );
    runtime.scheduler().block_on(async move |_| parent.await).unwrap().unwrap();

    assert_eq!(
        observations.take(),
        [
            RestorationObservation {
                thread: target.id(),
                outcome: Poll::Pending,
                keys: vec!["worker".to_owned()],
            },
            RestorationObservation {
                thread: target.id(),
                outcome: Poll::Ready(()),
                keys: vec!["worker".to_owned()],
            },
        ]
    );

    stop_bounded(runtime);
}

#[test]
fn external_submission_transfers_enrichment_and_preserves_caller_context() {
    let sink = sink();
    let runtime = Runtime::builder().enable_observed(&sink).build().unwrap();

    (|| {
        assert_eq!(active_keys(&sink), ["external"]);
        let task = runtime
            .scheduler()
            .spawn_anywhere(sink.clone(), |_, sink| async move { active_keys(&sink) });

        assert_eq!(futures::executor::block_on(task).unwrap(), ["external"]);
        assert_eq!(active_keys(&sink), ["external"]);
    })
    .enrich(&sink, Layer("external", 1))();

    assert!(active_keys(&sink).is_empty());
    stop_bounded(runtime);
}

#[test]
fn runtime_control_enables_transfer_for_later_local_tasks() {
    let sink = sink();
    let runtime = Runtime::builder().thread_pool(ThreadPool::new().async_workers(1)).build().unwrap();

    runtime
        .scheduler()
        .block_on(async |cx| {
            cx.control().enable_observed(sink.clone());
            async {
                cx.scheduler()
                    .spawn({
                        let sink = sink.clone();
                        move |_| async move {
                            assert_eq!(active_keys(&sink), ["control"]);
                        }
                    })
                    .await
                    .unwrap();
            }
            .enrich(&sink, Layer("control", 1))
            .await;
        })
        .unwrap();

    stop_bounded(runtime);
}
