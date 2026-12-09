// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Public runtime hook contracts.

#![cfg(feature = "rt")]
#![allow(clippy::panic, reason = "tests deliberately trigger panics")]
#![allow(clippy::unwrap_used, reason = "test code")]

mod support;

use std::cell::{Cell, RefCell};
use std::collections::HashSet;
use std::error::Error as StdError;
use std::future::poll_fn;
use std::io;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::task::Poll;
use std::thread::{self, ThreadId};
use std::time::Duration;

use arty::core::{Thread, ThreadAware};
use arty::runtime::hook::{self, HookFn, TaskObserver, TaskPanic, TaskSpawn, WorkerRun};
use arty::runtime::{Runtime, RuntimeControl, ThreadPool};
use arty::task::{Context, JoinHandle, Scheduler};
use support::{JoinHandleExt as _, attachable_runtime, build_attachable};

#[derive(Clone)]
struct WorkerRunProbe {
    destination: Option<ThreadId>,
    observed: mpsc::Sender<WorkerRunObservation>,
}

impl ThreadAware for WorkerRunProbe {
    fn relocate(&mut self, _source: Option<&Thread>, destination: &Thread) {
        self.destination = Some(destination.id());
    }
}

struct WorkerRunObservation {
    callback: ThreadId,
    event: ThreadId,
    relocated: ThreadId,
}

#[test]
fn worker_run_runs_on_each_worker_with_its_relocated_data() {
    let (observed, observations) = mpsc::channel();
    let runtime = Runtime::builder()
        .thread_pool(ThreadPool::new().async_workers(2))
        .on(HookFn::<WorkerRun, _>::new(
            WorkerRunProbe {
                destination: None,
                observed,
            },
            |event, data| {
                data.observed
                    .send(WorkerRunObservation {
                        callback: std::thread::current().id(),
                        event: event.thread().id(),
                        relocated: data.destination.unwrap(),
                    })
                    .unwrap();
                event.run();
                Ok(())
            },
        ))
        .build()
        .unwrap();

    let observations = (0..2)
        .map(|_| observations.recv_timeout(Duration::from_secs(5)).unwrap())
        .collect::<Vec<_>>();
    assert_ne!(observations[0].event, observations[1].event);
    for observation in observations {
        assert_eq!(observation.callback, observation.event);
        assert_eq!(observation.relocated, observation.event);
    }
    runtime.stop().unwrap();
}

#[test]
fn builder_retains_worker_run_data_until_shutdown() {
    let calls = Arc::new(AtomicUsize::new(0));
    let lifetime = Arc::downgrade(&calls);
    let runtime = Runtime::builder()
        .thread_pool(ThreadPool::new().async_workers(2))
        .on(HookFn::<WorkerRun, _>::new(PanicCount(calls), |_event, _data| Ok(())))
        .build()
        .unwrap();

    assert!(lifetime.upgrade().is_some());
    runtime.stop().unwrap();
    assert!(lifetime.upgrade().is_none());
}

/// Hook data that starts runtime shutdown each time the runtime clones it.
struct ShutdownOnClone {
    control: RuntimeControl,
    calls: Arc<AtomicUsize>,
}

impl Clone for ShutdownOnClone {
    fn clone(&self) -> Self {
        self.control.shutdown();
        Self {
            control: self.control.clone(),
            calls: Arc::clone(&self.calls),
        }
    }
}

impl ThreadAware for ShutdownOnClone {
    fn relocate(&mut self, _source: Option<&Thread>, _destination: &Thread) {}
}

#[test]
fn a_hook_whose_registration_races_with_shutdown_is_released_at_once() {
    let runtime = Runtime::builder().build().unwrap();
    let calls = Arc::new(AtomicUsize::new(0));
    let lifetime = Arc::downgrade(&calls);
    let data = ShutdownOnClone {
        control: runtime.control().clone(),
        calls,
    };

    // Registration clones the data after its first shutdown check, so shutdown starts in between.
    runtime.control().on(HookFn::<TaskPanic, _>::new(data, |_event, data| {
        data.calls.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }));

    assert!(lifetime.upgrade().is_none());
    runtime.stop().unwrap();
}

#[test]
fn worker_local_hooks_accept_non_sync_data() {
    let worker_run_calls = Arc::new(AtomicUsize::new(0));
    let task_panic_calls = Arc::new(AtomicUsize::new(0));
    let runtime = Runtime::builder()
        .thread_pool(ThreadPool::new().async_workers(1))
        .on(HookFn::<WorkerRun, _>::new(
            WorkerLocalData {
                calls: Arc::clone(&worker_run_calls),
                local_calls: Cell::new(0),
            },
            |event, data| {
                data.local_calls.set(data.local_calls.get() + 1);
                data.calls.fetch_add(1, Ordering::SeqCst);
                event.run();
                Ok(())
            },
        ))
        .on(HookFn::<TaskPanic, _>::new(
            WorkerLocalData {
                calls: Arc::clone(&task_panic_calls),
                local_calls: Cell::new(0),
            },
            |event, data| {
                data.local_calls.set(data.local_calls.get() + 1);
                data.calls.fetch_add(1, Ordering::SeqCst);
                event.set_ignore();
                Ok(())
            },
        ))
        .build()
        .unwrap();

    assert!(
        runtime
            .scheduler()
            .spawn_anywhere((), |_, ()| async { panic!("task panic") })
            .join()
            .unwrap_err()
            .is_panic()
    );
    assert_eq!(task_panic_calls.load(Ordering::SeqCst), 1);
    assert_eq!(runtime.scheduler().spawn_anywhere((), |_, ()| async { 42 }).join().unwrap(), 42);
    runtime.stop().unwrap();
    assert_eq!(worker_run_calls.load(Ordering::SeqCst), 1);
}

#[derive(Clone)]
struct SharedLog(Arc<Mutex<Vec<&'static str>>>);

impl SharedLog {
    fn push(&self, value: &'static str) {
        self.0.lock().unwrap_or_else(std::sync::PoisonError::into_inner).push(value);
    }

    fn take(&self) -> Vec<&'static str> {
        std::mem::take(&mut *self.0.lock().unwrap_or_else(std::sync::PoisonError::into_inner))
    }
}

impl ThreadAware for SharedLog {
    fn relocate(&mut self, _source: Option<&Thread>, _destination: &Thread) {}
}

#[derive(Clone)]
struct SpawnDebugLog(Arc<Mutex<Vec<String>>>);

impl SpawnDebugLog {
    fn push(&self, event: &TaskSpawn) {
        self.0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(format!("{event:?}"));
    }

    fn take(&self) -> Vec<String> {
        std::mem::take(&mut *self.0.lock().unwrap_or_else(std::sync::PoisonError::into_inner))
    }
}

impl ThreadAware for SpawnDebugLog {
    fn relocate(&mut self, _source: Option<&Thread>, _destination: &Thread) {}
}

/// Hook data that records the worker of its hook instance.
///
/// Arty relocates the data of each worker-local hook instance to its worker.
/// Arty does not relocate the worker-neutral instance, so its `worker` is `None`.
#[derive(Clone)]
struct SpawnSourceProbe {
    worker: Option<ThreadId>,
    events: mpsc::Sender<Option<ThreadId>>,
    observers: mpsc::Sender<(Option<ThreadId>, ThreadId, ThreadId)>,
}

impl ThreadAware for SpawnSourceProbe {
    fn relocate(&mut self, _source: Option<&Thread>, destination: &Thread) {
        self.worker = Some(destination.id());
    }
}

struct SpawnSourceObserver {
    source: Option<ThreadId>,
    destination: Option<ThreadId>,
    observations: mpsc::Sender<(Option<ThreadId>, ThreadId, ThreadId)>,
}

impl ThreadAware for SpawnSourceObserver {
    fn relocate(&mut self, source: Option<&Thread>, destination: &Thread) {
        self.source = source.map(Thread::id);
        self.destination = Some(destination.id());
    }
}

impl TaskObserver for SpawnSourceObserver {
    fn poll_start(&mut self) {
        self.observations
            .send((self.source, self.destination.unwrap(), thread::current().id()))
            .unwrap();
    }

    fn poll_end(&mut self, _outcome: Poll<()>) {}
}

type SourceLog = Arc<Mutex<Vec<Option<ThreadId>>>>;

/// Hook data that counts events and logs the submitting worker of each task.
#[derive(Clone)]
struct SpawnSourceLog {
    calls: Arc<AtomicUsize>,
    sources: SourceLog,
}

impl ThreadAware for SpawnSourceLog {
    fn relocate(&mut self, _source: Option<&Thread>, _destination: &Thread) {}
}

/// Logs the submitting worker that Arty passes when it relocates the observer to the worker of the task.
struct SourceRecorder(SourceLog);

impl ThreadAware for SourceRecorder {
    fn relocate(&mut self, source: Option<&Thread>, _destination: &Thread) {
        self.0.lock().unwrap().push(source.map(Thread::id));
    }
}

impl TaskObserver for SourceRecorder {
    fn poll_start(&mut self) {}

    fn poll_end(&mut self, _outcome: Poll<()>) {}
}

#[derive(Default)]
struct SpawnLifecycle {
    callback: Option<ThreadId>,
    relocation: Option<(Option<ThreadId>, ThreadId)>,
    poll_starts: Vec<ThreadId>,
    poll_ends: Vec<(ThreadId, Poll<()>)>,
}

#[derive(Clone)]
struct SpawnLifecycleProbe {
    enabled: Arc<AtomicBool>,
    lifecycle: Arc<Mutex<SpawnLifecycle>>,
}

impl ThreadAware for SpawnLifecycleProbe {
    fn relocate(&mut self, _source: Option<&Thread>, _destination: &Thread) {}
}

struct LifecyclePoll(Arc<Mutex<SpawnLifecycle>>);

impl ThreadAware for LifecyclePoll {
    fn relocate(&mut self, source: Option<&Thread>, destination: &Thread) {
        self.0.lock().unwrap().relocation = Some((source.map(Thread::id), destination.id()));
    }
}

impl TaskObserver for LifecyclePoll {
    fn poll_start(&mut self) {
        self.0.lock().unwrap().poll_starts.push(thread::current().id());
    }

    fn poll_end(&mut self, outcome: Poll<()>) {
        self.0.lock().unwrap().poll_ends.push((thread::current().id(), outcome));
    }
}

struct PollRecorder {
    before: &'static str,
    after: &'static str,
    outcome: Poll<()>,
    destination: Option<ThreadId>,
    log: SharedLog,
}

impl ThreadAware for PollRecorder {
    fn relocate(&mut self, _source: Option<&Thread>, destination: &Thread) {
        self.destination = Some(destination.id());
    }
}

impl TaskObserver for PollRecorder {
    fn poll_start(&mut self) {
        assert_eq!(self.destination, Some(thread::current().id()));
        self.log.push(self.before);
    }

    fn poll_end(&mut self, outcome: Poll<()>) {
        assert_eq!(outcome, self.outcome);
        self.log.push(self.after);
    }
}

#[test]
fn task_spawn_debug_includes_the_public_spawn_location() {
    let locations = SpawnDebugLog(Arc::new(Mutex::new(Vec::new())));
    let runtime = Runtime::builder()
        .thread_pool(ThreadPool::new().async_workers(1))
        .on(HookFn::<TaskSpawn, _>::new(locations.clone(), |event, locations| {
            locations.push(event);
            Ok(())
        }))
        .build()
        .unwrap();

    let spawn_line = line!() + 1;
    runtime.scheduler().spawn_anywhere((), |_, ()| async { 42 }).join().unwrap();
    let observed = locations.take();
    assert_eq!(observed.len(), 1);
    assert!(observed[0].contains("identity: TaskIdentity"));
    assert!(observed[0].contains(&format!("file: {:?}, line: {spawn_line}", file!())));

    let (result, local_spawn_line) = runtime
        .scheduler()
        .block_on(|cx| async move {
            let local_spawn_line = line!() + 1;
            let result = cx.scheduler().spawn(|_| async { 42 }).await;
            (result, local_spawn_line)
        })
        .unwrap();
    assert_eq!(result.unwrap(), 42);
    let observed = locations.take();
    assert_eq!(observed.len(), 2);
    assert!(observed[0].contains(&format!("file: {:?}", file!())));
    assert!(observed[1].contains(&format!("file: {:?}, line: {local_spawn_line}", file!())));

    runtime.stop().unwrap();
}

#[test]
fn spawn_hook_brackets_the_complete_task_poll_in_registration_order() {
    let log = SharedLog(Arc::new(Mutex::new(Vec::new())));
    let runtime = Runtime::builder()
        .thread_pool(ThreadPool::new().async_workers(1))
        .on(HookFn::<TaskSpawn, _>::new(log.clone(), |event, log| {
            log.push("outer spawn");
            event.observe(PollRecorder {
                before: "outer before",
                after: "outer after",
                outcome: Poll::Ready(()),
                destination: None,
                log: log.clone(),
            });
            Ok(())
        }))
        .on(HookFn::<TaskSpawn, _>::new(log.clone(), |event, log| {
            log.push("inner spawn");
            event.observe(PollRecorder {
                before: "inner before",
                after: "inner after",
                outcome: Poll::Ready(()),
                destination: None,
                log: log.clone(),
            });
            Ok(())
        }))
        .build()
        .unwrap();

    runtime
        .scheduler()
        .spawn_anywhere(log.clone(), |_, task_log| async move {
            task_log.push("task");
        })
        .join()
        .unwrap();

    assert_eq!(
        log.take(),
        [
            "outer spawn",
            "inner spawn",
            "outer before",
            "inner before",
            "task",
            "inner after",
            "outer after",
        ]
    );
    runtime.stop().unwrap();
}

#[test]
fn poll_hook_scope_completes_when_the_task_panics() {
    let log = SharedLog(Arc::new(Mutex::new(Vec::new())));
    let runtime = Runtime::builder()
        .thread_pool(ThreadPool::new().async_workers(1))
        .on(TaskPanic::ignore())
        .on(HookFn::<TaskSpawn, _>::new(log.clone(), |event, log| {
            event.observe(PollRecorder {
                before: "before",
                after: "after",
                outcome: Poll::Ready(()),
                destination: None,
                log: log.clone(),
            });
            Ok(())
        }))
        .build()
        .unwrap();

    let task = runtime.scheduler().spawn_anywhere((), |_, ()| async move {
        panic!("task panic");
    });

    assert!(task.join().unwrap_err().is_panic());
    assert_eq!(log.take(), ["before", "after"]);
    assert_eq!(runtime.scheduler().spawn_anywhere((), |_, ()| async { 42 }).join().unwrap(), 42);
    runtime.stop().unwrap();
}

struct PanickingPoll;

impl ThreadAware for PanickingPoll {
    fn relocate(&mut self, _source: Option<&Thread>, _destination: &Thread) {}
}

impl TaskObserver for PanickingPoll {
    fn poll_start(&mut self) {
        panic!("poll hook panic");
    }

    fn poll_end(&mut self, _outcome: Poll<()>) {}
}

#[test]
fn poll_hook_panic_fails_the_worker_instead_of_the_task() {
    let runtime = Runtime::builder()
        .thread_pool(ThreadPool::new().async_workers(1))
        .on(HookFn::<TaskSpawn, _>::new((), |event, ()| {
            event.observe(PanickingPoll);
            Ok(())
        }))
        .build()
        .unwrap();

    let error = runtime.scheduler().spawn_anywhere((), |_, ()| async {}).join().unwrap_err();

    assert!(error.is_shutdown());
    assert!(!error.is_panic());
    assert!(runtime.stop().is_err());
}

/// Hook data that makes tasks fail their worker once the test arms it.
#[derive(Clone)]
struct ArmedPollPanic(Arc<AtomicBool>);

impl ThreadAware for ArmedPollPanic {
    fn relocate(&mut self, _source: Option<&Thread>, _destination: &Thread) {}
}

#[test]
fn a_worker_failure_on_an_attached_thread_finishes_its_other_tasks_before_the_panic_continues() {
    let armed = Arc::new(AtomicBool::new(false));
    let (runtime, registry) = build_attachable(
        Runtime::builder().on(HookFn::<TaskSpawn, _>::new(ArmedPollPanic(Arc::clone(&armed)), |event, data| {
            if data.0.load(Ordering::SeqCst) {
                event.observe(PanickingPoll);
            }
            Ok(())
        })),
        ThreadPool::new(),
    );
    let worker = registry.attach_worker().unwrap();
    let pending = worker.context().scheduler().spawn(async |_| std::future::pending::<()>().await);
    armed.store(true, Ordering::SeqCst);
    let failing = worker.context().scheduler().spawn(async |_| ());

    let failure = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| worker.run())).unwrap_err();

    // The worker stopped its tasks before the panic left `run`.
    assert!(futures::FutureExt::now_or_never(pending).unwrap().unwrap_err().is_shutdown());
    drop((failure, failing));
    assert!(runtime.stop().is_err());
}

/// A panic payload that panics again when code drops it outside of unwinding.
struct PanicsWhenDropped;

impl Drop for PanicsWhenDropped {
    fn drop(&mut self) {
        // A panic during unwinding would abort the test, so panic only outside of unwinding.
        assert!(thread::panicking(), "a dropped panic payload panicked");
    }
}

struct PollPanicsWithPanickingPayload;

impl ThreadAware for PollPanicsWithPanickingPayload {
    fn relocate(&mut self, _source: Option<&Thread>, _destination: &Thread) {}
}

impl TaskObserver for PollPanicsWithPanickingPayload {
    fn poll_start(&mut self) {
        std::panic::panic_any(PanicsWhenDropped);
    }

    fn poll_end(&mut self, _outcome: Poll<()>) {}
}

#[test]
fn a_worker_failure_whose_payload_panics_when_dropped_still_stops_the_runtime() {
    let runtime = Runtime::builder()
        .thread_pool(ThreadPool::new().async_workers(1))
        .on(HookFn::<TaskSpawn, _>::new((), |event, ()| {
            event.observe(PollPanicsWithPanickingPayload);
            Ok(())
        }))
        .build()
        .unwrap();

    runtime.scheduler().spawn_anywhere((), |_, ()| async {}).join().unwrap_err();

    // The worker thread ends with the payload, and the thread pool joins it when the runtime stops.
    assert!(runtime.stop().is_err());
}

thread_local! {
    static POLL_SCOPE_DEPTH: Cell<usize> = const { Cell::new(0) };
}

struct ScopedPoll;

impl ThreadAware for ScopedPoll {
    fn relocate(&mut self, _source: Option<&Thread>, _destination: &Thread) {}
}

impl TaskObserver for ScopedPoll {
    fn poll_start(&mut self) {
        POLL_SCOPE_DEPTH.with(|depth| {
            assert_eq!(depth.replace(1), 0);
        });
    }

    fn poll_end(&mut self, _outcome: Poll<()>) {
        POLL_SCOPE_DEPTH.set(0);
    }
}

#[derive(Clone)]
struct PollOutcomes(Arc<Mutex<Vec<Poll<()>>>>);

impl PollOutcomes {
    fn take(&self) -> Vec<Poll<()>> {
        std::mem::take(&mut *self.0.lock().unwrap())
    }
}

impl ThreadAware for PollOutcomes {
    fn relocate(&mut self, _source: Option<&Thread>, _destination: &Thread) {}
}

impl TaskObserver for PollOutcomes {
    fn poll_start(&mut self) {}

    fn poll_end(&mut self, outcome: Poll<()>) {
        self.0.lock().unwrap().push(outcome);
    }
}

#[test]
fn task_observer_receives_each_poll_outcome() {
    let outcomes = PollOutcomes(Arc::new(Mutex::new(Vec::new())));
    let runtime = Runtime::builder()
        .thread_pool(ThreadPool::new().async_workers(1))
        .on(HookFn::<TaskSpawn, _>::new(outcomes.clone(), |event, outcomes| {
            event.observe(outcomes.clone());
            Ok(())
        }))
        .build()
        .unwrap();

    runtime
        .scheduler()
        .spawn_anywhere((), |_, ()| async {
            let mut first = true;
            poll_fn(move |cx| {
                if first {
                    first = false;
                    cx.waker().wake_by_ref();
                    Poll::Pending
                } else {
                    Poll::Ready(())
                }
            })
            .await;
        })
        .join()
        .unwrap();

    assert_eq!(outcomes.take(), [Poll::Pending, Poll::Ready(())]);
    runtime.stop().unwrap();
}

#[test]
fn poll_hook_scope_is_removed_before_the_next_poll() {
    let runtime = Runtime::builder()
        .thread_pool(ThreadPool::new().async_workers(1))
        .on(HookFn::<TaskSpawn, _>::new((), |event, ()| {
            event.observe(ScopedPoll);
            Ok(())
        }))
        .build()
        .unwrap();

    let task = runtime.scheduler().spawn_anywhere((), |_, ()| async {
        let mut first = true;
        poll_fn(move |cx| {
            POLL_SCOPE_DEPTH.with(|depth| assert_eq!(depth.get(), 1));
            if first {
                first = false;
                cx.waker().wake_by_ref();
                Poll::Pending
            } else {
                Poll::Ready(())
            }
        })
        .await;
    });

    task.join().unwrap();
    runtime.stop().unwrap();
}

#[test]
fn spawn_hook_covers_runtime_local_relocating_and_specific_worker_submissions() {
    let calls = Arc::new(AtomicUsize::new(0));
    let sources = SourceLog::default();
    let runtime = Runtime::builder()
        .thread_pool(ThreadPool::new().async_workers(2))
        .on(HookFn::<TaskSpawn, _>::new(
            SpawnSourceLog {
                calls: Arc::clone(&calls),
                sources: Arc::clone(&sources),
            },
            |event, log| {
                log.calls.fetch_add(1, Ordering::SeqCst);
                event.observe(SourceRecorder(Arc::clone(&log.sources)));
                Ok(())
            },
        ))
        .build()
        .unwrap();
    runtime.scheduler().spawn_anywhere((), |_, ()| async {}).join().unwrap();
    let (control, scheduler) = runtime
        .scheduler()
        .block_on(async |cx| (cx.control().clone(), cx.scheduler().clone()))
        .unwrap();
    let baseline = calls.load(Ordering::SeqCst);
    let destination = control.workers().next().unwrap();

    scheduler.spawn(async |_| {}).join().unwrap();
    scheduler.spawn_anywhere((), |()| async {}).join().unwrap();
    scheduler.spawn_at(&destination, (), |()| async {}).join().unwrap();

    assert_eq!(calls.load(Ordering::SeqCst) - baseline, 3);
    let sources = sources.lock().unwrap();
    assert_eq!(sources.len(), calls.load(Ordering::SeqCst));
    assert!(
        sources.iter().all(Option::is_none),
        "every task comes from the test thread, outside the runtime workers"
    );
    runtime.stop().unwrap();
}

#[test]
fn spawn_hook_uses_the_actual_submitting_worker() {
    let (observed, observations) = mpsc::channel();
    let (observed_observer, observer_observations) = mpsc::channel();
    let runtime = Runtime::builder()
        .thread_pool(ThreadPool::new().async_workers(2))
        .on(HookFn::<TaskSpawn, _>::new(
            SpawnSourceProbe {
                worker: None,
                events: observed,
                observers: observed_observer,
            },
            |event, probe| {
                probe.events.send(probe.worker).unwrap();
                event.observe(SpawnSourceObserver {
                    source: None,
                    destination: None,
                    observations: probe.observers.clone(),
                });
                Ok(())
            },
        ))
        .build()
        .unwrap();
    let (scheduler, destination, target) = runtime
        .scheduler()
        .block_on(async |cx| {
            let destination = cx.control().workers().find(|worker| worker.id() != cx.thread().id()).unwrap();
            let target = cx.control().workers().find(|worker| worker.id() == cx.thread().id()).unwrap();
            (cx.scheduler().clone(), destination, target)
        })
        .unwrap();
    for _ in observations.try_iter() {}
    for _ in observer_observations.try_iter() {}

    let bound = scheduler.clone();
    let other_worker = target.clone();
    scheduler
        .spawn_at(&destination, (bound, other_worker), |(bound, other_worker)| async move {
            bound.spawn_at(&other_worker, (), |()| async {}).await.unwrap();
        })
        .join()
        .unwrap();

    // The outer task comes from the test thread, so the worker-neutral hook
    // instance runs. The inner task comes from `destination`, so its instance runs.
    let instances: Vec<_> = (0..2).map(|_| observations.recv_timeout(Duration::from_secs(5)).unwrap()).collect();
    assert!(instances.contains(&None));
    assert!(instances.contains(&Some(destination.id())));
    let relocated: Vec<_> = (0..2)
        .map(|_| observer_observations.recv_timeout(Duration::from_secs(5)).unwrap())
        .collect();
    assert!(relocated.contains(&(None, destination.id(), destination.id())));
    assert!(relocated.contains(&(Some(destination.id()), target.id(), target.id())));
    runtime.stop().unwrap();
}

#[test]
fn foreign_runtime_submission_runs_one_neutral_spawn_hook() {
    let source_calls = Arc::new(AtomicUsize::new(0));
    let source = Runtime::builder()
        .thread_pool(ThreadPool::new().async_workers(1))
        .on(HookFn::<TaskSpawn, _>::new(PanicCount(Arc::clone(&source_calls)), |_, count| {
            count.0.fetch_add(1, Ordering::SeqCst);
            Ok(())
        }))
        .build()
        .unwrap();

    let (observed, observations) = mpsc::channel();
    let (observed_observer, observer_observations) = mpsc::channel();
    let target = Runtime::builder()
        .thread_pool(ThreadPool::new().async_workers(1))
        .on(HookFn::<TaskSpawn, _>::new(
            SpawnSourceProbe {
                worker: None,
                events: observed,
                observers: observed_observer,
            },
            |event, probe| {
                probe.events.send(probe.worker).unwrap();
                event.observe(SpawnSourceObserver {
                    source: None,
                    destination: None,
                    observations: probe.observers.clone(),
                });
                Ok(())
            },
        ))
        .build()
        .unwrap();

    let (target_scheduler, target_worker) = target
        .scheduler()
        .block_on(async |cx| (cx.scheduler().clone(), cx.thread().clone()))
        .unwrap();
    for _ in observations.try_iter() {}
    for _ in observer_observations.try_iter() {}

    let results = source
        .scheduler()
        .block_on(async |_| {
            let bound = target_scheduler.spawn(async |_| 1_i32).await.unwrap();
            let anywhere = target_scheduler.spawn_anywhere((), |()| async { 2_i32 }).await.unwrap();
            let targeted = target_scheduler.spawn_at(&target_worker, (), |()| async { 3_i32 }).await.unwrap();
            let runtime_anywhere = target.scheduler().spawn_anywhere((), |_, ()| async { 4_i32 }).await.unwrap();
            (bound, anywhere, targeted, runtime_anywhere)
        })
        .unwrap();

    assert_eq!(results, (1, 2, 3, 4));
    let events: Vec<_> = (0..4).map(|_| observations.recv_timeout(Duration::from_secs(5)).unwrap()).collect();
    assert_eq!(events, [None, None, None, None]);
    assert!(matches!(observations.try_recv(), Err(mpsc::TryRecvError::Empty)));

    let relocated: Vec<_> = (0..4)
        .map(|_| observer_observations.recv_timeout(Duration::from_secs(5)).unwrap())
        .collect();
    assert_eq!(
        relocated,
        [
            (None, target_worker.id(), target_worker.id()),
            (None, target_worker.id(), target_worker.id()),
            (None, target_worker.id(), target_worker.id()),
            (None, target_worker.id(), target_worker.id()),
        ]
    );
    assert!(matches!(observer_observations.try_recv(), Err(mpsc::TryRecvError::Empty)));
    assert_eq!(source_calls.load(Ordering::SeqCst), 1);

    target.stop().unwrap();
    source.stop().unwrap();
}

#[test]
fn worker_originated_spawn_runs_the_complete_hook_lifecycle() {
    let enabled = Arc::new(AtomicBool::new(false));
    let lifecycle = Arc::new(Mutex::new(SpawnLifecycle::default()));
    let runtime = Runtime::builder()
        .thread_pool(ThreadPool::new().async_workers(2))
        .on(HookFn::<TaskSpawn, _>::new(
            SpawnLifecycleProbe {
                enabled: Arc::clone(&enabled),
                lifecycle: Arc::clone(&lifecycle),
            },
            |event, probe| {
                if !probe.enabled.load(Ordering::Acquire) {
                    return Ok(());
                }
                {
                    let mut lifecycle = probe.lifecycle.lock().unwrap();
                    lifecycle.callback = Some(thread::current().id());
                }
                event.observe(LifecyclePoll(Arc::clone(&probe.lifecycle)));
                Ok(())
            },
        ))
        .build()
        .unwrap();
    let (scheduler, source, destination) = runtime
        .scheduler()
        .block_on(async |cx| {
            let destination = cx.control().workers().find(|worker| worker.id() != cx.thread().id()).unwrap();
            (cx.scheduler().clone(), cx.thread().clone(), destination)
        })
        .unwrap();

    let bound = scheduler.clone();
    let probe = SpawnLifecycleProbe {
        enabled: Arc::clone(&enabled),
        lifecycle: Arc::clone(&lifecycle),
    };
    scheduler
        .spawn_at(
            &source,
            (bound, destination.clone(), probe),
            |(bound, destination, probe)| async move {
                probe.enabled.store(true, Ordering::Release);
                bound.spawn_at(&destination, (), |()| async {}).await.unwrap();
                probe.enabled.store(false, Ordering::Release);
            },
        )
        .join()
        .unwrap();

    let lifecycle = lifecycle.lock().unwrap();
    assert_eq!(
        (
            lifecycle.callback,
            lifecycle.relocation,
            lifecycle.poll_starts.as_slice(),
            lifecycle.poll_ends.as_slice(),
        ),
        (
            Some(source.id()),
            Some((Some(source.id()), destination.id())),
            [destination.id()].as_slice(),
            [(destination.id(), Poll::Ready(()))].as_slice(),
        )
    );
    runtime.stop().unwrap();
}

#[test]
fn spawn_hook_runs_for_a_detached_scheduler() {
    let calls = Arc::new(AtomicUsize::new(0));
    let runtime = Runtime::builder()
        .thread_pool(ThreadPool::new().async_workers(1))
        .on(HookFn::<TaskSpawn, _>::new(PanicCount(Arc::clone(&calls)), |_, count| {
            count.0.fetch_add(1, Ordering::SeqCst);
            Ok(())
        }))
        .build()
        .unwrap();
    let scheduler = runtime.scheduler().block_on(async |cx| cx.scheduler().clone()).unwrap();
    let baseline = calls.load(Ordering::SeqCst);

    let observed = scheduler
        .spawn({
            let calls = Arc::clone(&calls);
            move |_| async move { calls.load(Ordering::SeqCst) }
        })
        .join()
        .unwrap();

    assert_eq!(observed, baseline + 1);
    assert_eq!(calls.load(Ordering::SeqCst), baseline + 1);
    runtime.stop().unwrap();
}

#[derive(Clone)]
struct NeutralSpawnProbe {
    factory_created: Arc<AtomicBool>,
    relocation: ObserverRelocation,
    began: Arc<AtomicBool>,
}

type ObserverRelocation = Arc<Mutex<Option<(Option<ThreadId>, ThreadId)>>>;

impl ThreadAware for NeutralSpawnProbe {
    fn relocate(&mut self, _source: Option<&Thread>, _destination: &Thread) {}
}

struct RelocatedPoll {
    factory_created: Arc<AtomicBool>,
    relocation: ObserverRelocation,
    began: Arc<AtomicBool>,
}

impl ThreadAware for RelocatedPoll {
    fn relocate(&mut self, source: Option<&Thread>, destination: &Thread) {
        assert!(!self.factory_created.load(Ordering::Acquire));
        self.relocation.lock().unwrap().replace((source.map(Thread::id), destination.id()));
    }
}

impl TaskObserver for RelocatedPoll {
    fn poll_start(&mut self) {
        assert!(!self.factory_created.load(Ordering::Acquire));
        let destination = self.relocation.lock().unwrap().unwrap().1;
        assert_eq!(destination, thread::current().id());
        self.began.store(true, Ordering::Release);
    }

    fn poll_end(&mut self, _outcome: Poll<()>) {}
}

#[derive(Clone)]
struct TargetTaskData {
    factory_created: Arc<AtomicBool>,
    began: Arc<AtomicBool>,
}

impl ThreadAware for TargetTaskData {
    fn relocate(&mut self, _source: Option<&Thread>, _destination: &Thread) {}
}

#[test]
fn detached_scheduler_relocates_and_starts_observer_before_factory() {
    let runtime = Runtime::builder().thread_pool(ThreadPool::new().async_workers(2)).build().unwrap();
    let factory_created = Arc::new(AtomicBool::new(false));
    let relocation = Arc::new(Mutex::new(None));
    let began = Arc::new(AtomicBool::new(false));
    let (scheduler, destination) = runtime
        .scheduler()
        .block_on(async |cx| {
            let source = cx.thread().id();
            let destination = cx.control().workers().find(|worker| worker.id() != source).unwrap();
            cx.control().on(HookFn::<TaskSpawn, _>::new(
                NeutralSpawnProbe {
                    factory_created: Arc::clone(&factory_created),
                    relocation: Arc::clone(&relocation),
                    began: Arc::clone(&began),
                },
                |event, probe| {
                    probe.factory_created.store(false, Ordering::Release);
                    event.observe(RelocatedPoll {
                        factory_created: Arc::clone(&probe.factory_created),
                        relocation: Arc::clone(&probe.relocation),
                        began: Arc::clone(&probe.began),
                    });
                    Ok(())
                },
            ));
            (cx.scheduler().clone(), destination)
        })
        .unwrap();

    scheduler
        .spawn_at(
            &destination,
            TargetTaskData {
                factory_created: Arc::clone(&factory_created),
                began: Arc::clone(&began),
            },
            |data| {
                data.factory_created.store(true, Ordering::Release);
                async move {
                    assert!(data.began.load(Ordering::Acquire));
                }
            },
        )
        .join()
        .unwrap();

    assert_eq!(*relocation.lock().unwrap(), Some((None, destination.id())));
    runtime.stop().unwrap();
}

#[derive(Clone)]
struct LateSpawnProbe {
    calls: Arc<AtomicUsize>,
    destinations: Arc<Mutex<Vec<ThreadId>>>,
    sources: SourceLog,
}

impl ThreadAware for LateSpawnProbe {
    fn relocate(&mut self, _source: Option<&Thread>, destination: &Thread) {
        self.destinations.lock().unwrap().push(destination.id());
    }
}

#[test]
fn control_registration_precedes_later_task_submissions() {
    let runtime = Runtime::builder().thread_pool(ThreadPool::new().async_workers(2)).build().unwrap();
    let (control, scheduler) = runtime
        .scheduler()
        .block_on(async |cx| (cx.control().clone(), cx.scheduler().clone()))
        .unwrap();
    let calls = Arc::new(AtomicUsize::new(0));
    let destinations = Arc::new(Mutex::new(Vec::new()));
    let sources = SourceLog::default();

    control.on(HookFn::<TaskSpawn, _>::new(
        LateSpawnProbe {
            calls: Arc::clone(&calls),
            destinations: Arc::clone(&destinations),
            sources: Arc::clone(&sources),
        },
        |event, probe| {
            probe.calls.fetch_add(1, Ordering::SeqCst);
            event.observe(SourceRecorder(Arc::clone(&probe.sources)));
            Ok(())
        },
    ));
    let (initialized, initialization) = mpsc::channel();
    control.on(HookFn::<WorkerRun, _>::new(
        InitSignal {
            calls: PanicCount(Arc::new(AtomicUsize::new(0))),
            initialized,
        },
        |event, data| {
            _ = data.initialized.send(());
            event.run();
            Ok(())
        },
    ));
    for _ in 0..control.workers().len() {
        initialization.recv_timeout(Duration::from_secs(5)).unwrap();
    }

    let tasks: Vec<_> = control
        .workers()
        .map(|worker| scheduler.spawn_at(&worker, (), |()| async {}))
        .collect();
    for task in tasks {
        task.join().unwrap();
    }

    assert_eq!(calls.load(Ordering::SeqCst), 2);
    assert_eq!(destinations.lock().unwrap().iter().copied().collect::<HashSet<_>>().len(), 2);
    assert_eq!(*sources.lock().unwrap(), [None, None]);

    control.shutdown();
    assert!(scheduler.spawn(async |_| {}).join().unwrap_err().is_shutdown());
    assert_eq!(calls.load(Ordering::SeqCst), 2);
    runtime.stop().unwrap();
}

#[test]
fn spawn_hook_registration_applies_before_local_spawn() {
    let runtime = Runtime::builder().thread_pool(ThreadPool::new().async_workers(1)).build().unwrap();
    let calls = Arc::new(AtomicUsize::new(0));

    runtime
        .scheduler()
        .block_on(async |cx| {
            cx.control()
                .on(HookFn::<TaskSpawn, _>::new(PanicCount(Arc::clone(&calls)), |_, count| {
                    count.0.fetch_add(1, Ordering::SeqCst);
                    Ok(())
                }));
            cx.scheduler().spawn(async |_| {}).await.unwrap();
        })
        .unwrap();

    assert_eq!(calls.load(Ordering::SeqCst), 1);
    runtime.stop().unwrap();
}

#[derive(Clone)]
struct NestedSpawnRegistration {
    context: Context,
    registered: Arc<AtomicBool>,
    outer_calls: Arc<AtomicUsize>,
    nested_calls: Arc<AtomicUsize>,
}

impl ThreadAware for NestedSpawnRegistration {
    fn relocate(&mut self, source: Option<&Thread>, destination: &Thread) {
        self.context.relocate(source, destination);
    }
}

#[test]
fn spawn_hook_can_register_another_spawn_hook() {
    let runtime = Runtime::builder().thread_pool(ThreadPool::new().async_workers(1)).build().unwrap();
    let context = runtime.scheduler().block_on(async |cx| cx).unwrap();
    let outer_calls = Arc::new(AtomicUsize::new(0));
    let nested_calls = Arc::new(AtomicUsize::new(0));

    context.control().on(HookFn::<TaskSpawn, _>::new(
        NestedSpawnRegistration {
            context: context.clone(),
            registered: Arc::new(AtomicBool::new(false)),
            outer_calls: Arc::clone(&outer_calls),
            nested_calls: Arc::clone(&nested_calls),
        },
        |_event, data| {
            data.outer_calls.fetch_add(1, Ordering::SeqCst);
            if !data.registered.swap(true, Ordering::SeqCst) {
                data.context.control().on(HookFn::<TaskSpawn, _>::new(
                    PanicCount(Arc::clone(&data.nested_calls)),
                    |_event, calls| {
                        calls.0.fetch_add(1, Ordering::SeqCst);
                        Ok(())
                    },
                ));
            }
            Ok(())
        },
    ));

    context.scheduler().spawn(async |_| {}).join().unwrap();
    context.scheduler().spawn(async |_| {}).join().unwrap();

    assert_eq!(outer_calls.load(Ordering::SeqCst), 2);
    assert_eq!(nested_calls.load(Ordering::SeqCst), 1);
    runtime.stop().unwrap();
}

#[test]
fn worker_local_spawn_hook_can_register_another_spawn_hook_during_local_spawn() {
    let runtime = Runtime::builder().thread_pool(ThreadPool::new().async_workers(1)).build().unwrap();
    let outer_calls = Arc::new(AtomicUsize::new(0));
    let nested_calls = Arc::new(AtomicUsize::new(0));

    runtime
        .scheduler()
        .block_on({
            let outer_calls = Arc::clone(&outer_calls);
            let nested_calls = Arc::clone(&nested_calls);
            async move |cx| {
                cx.control().on(HookFn::<TaskSpawn, _>::new(
                    NestedSpawnRegistration {
                        context: cx.clone(),
                        registered: Arc::new(AtomicBool::new(false)),
                        outer_calls,
                        nested_calls,
                    },
                    |_event, data| {
                        data.outer_calls.fetch_add(1, Ordering::SeqCst);
                        if !data.registered.swap(true, Ordering::SeqCst) {
                            data.context.control().on(HookFn::<TaskSpawn, _>::new(
                                PanicCount(Arc::clone(&data.nested_calls)),
                                |_event, calls| {
                                    calls.0.fetch_add(1, Ordering::SeqCst);
                                    Ok(())
                                },
                            ));
                        }
                        Ok(())
                    },
                ));
                cx.scheduler().spawn(async |_| {}).await.unwrap();
                cx.scheduler().spawn(async |_| {}).await.unwrap();
            }
        })
        .unwrap();

    assert_eq!(outer_calls.load(Ordering::SeqCst), 2);
    assert_eq!(nested_calls.load(Ordering::SeqCst), 1);
    runtime.stop().unwrap();
}

#[test]
fn failing_spawn_hook_records_its_error_before_dropping_the_factory() {
    struct ShutdownOnDrop(RuntimeControl);

    impl Drop for ShutdownOnDrop {
        fn drop(&mut self) {
            self.0.shutdown();
        }
    }

    let runtime = Runtime::builder().thread_pool(ThreadPool::new().async_workers(1)).build().unwrap();
    let (control, scheduler) = runtime
        .scheduler()
        .block_on(async |cx| (cx.control().clone(), cx.scheduler().clone()))
        .unwrap();
    control.on(HookFn::<TaskSpawn, _>::new((), |_event, ()| {
        Err(arty::runtime::hook::Error::new("spawn hook failed"))
    }));

    let guard = ShutdownOnDrop(control);
    let error = scheduler
        .spawn(move |_| async move {
            let _keep = &guard;
        })
        .join()
        .unwrap_err();

    assert!(error.is_shutdown());
    assert!(
        runtime.stop().unwrap_err().to_string().contains("spawn hook failed"),
        "hook error must be recorded before factory drop can request normal shutdown"
    );
}

#[derive(Clone)]
struct RegistrationLog {
    log: SharedLog,
    installed: mpsc::Sender<()>,
}

impl ThreadAware for RegistrationLog {
    fn relocate(&mut self, _source: Option<&Thread>, _destination: &Thread) {
        assert!(
            self.installed.send(()).is_ok(),
            "the test retains the installation receiver until the hook is relocated"
        );
    }
}

#[derive(Clone)]
struct PanicCount(Arc<AtomicUsize>);

impl ThreadAware for PanicCount {
    fn relocate(&mut self, _source: Option<&Thread>, _destination: &Thread) {}
}

#[derive(Clone)]
struct WorkerLocalData {
    calls: Arc<AtomicUsize>,
    local_calls: Cell<usize>,
}

static_assertions::assert_not_impl_any!(WorkerLocalData: Sync);

impl ThreadAware for WorkerLocalData {
    fn relocate(&mut self, _source: Option<&Thread>, _destination: &Thread) {}
}

#[derive(Clone)]
struct InitSignal {
    calls: PanicCount,
    initialized: mpsc::Sender<()>,
}

impl ThreadAware for InitSignal {
    fn relocate(&mut self, _source: Option<&Thread>, _destination: &Thread) {}
}

struct CloneCount(Arc<AtomicUsize>);

impl Clone for CloneCount {
    fn clone(&self) -> Self {
        self.0.fetch_add(1, Ordering::SeqCst);
        Self(Arc::clone(&self.0))
    }
}

impl ThreadAware for CloneCount {
    fn relocate(&mut self, _source: Option<&Thread>, _destination: &Thread) {}
}

struct LocalRegistrationProbe {
    clones: Arc<AtomicUsize>,
    relocated: mpsc::Sender<(ThreadId, ThreadId)>,
}

impl Clone for LocalRegistrationProbe {
    fn clone(&self) -> Self {
        self.clones.fetch_add(1, Ordering::SeqCst);
        Self {
            clones: Arc::clone(&self.clones),
            relocated: self.relocated.clone(),
        }
    }
}

impl ThreadAware for LocalRegistrationProbe {
    fn relocate(&mut self, source: Option<&Thread>, destination: &Thread) {
        let source = source
            .expect("runtime control supplies the source worker for worker-local registration")
            .id();
        assert!(
            self.relocated.send((source, destination.id())).is_ok(),
            "the test retains the relocation receiver until registration completes"
        );
    }
}

#[derive(Clone)]
struct PanicProbe {
    count: Arc<AtomicUsize>,
    destination: Option<ThreadId>,
}

impl ThreadAware for PanicProbe {
    fn relocate(&mut self, _source: Option<&Thread>, destination: &Thread) {
        self.destination = Some(destination.id());
    }
}

#[derive(Clone)]
struct RemotePanicProbe {
    source: Option<ThreadId>,
    destination: Option<ThreadId>,
    installed: mpsc::Sender<(ThreadId, ThreadId)>,
    observed: mpsc::Sender<(ThreadId, ThreadId, ThreadId, u8)>,
}

impl ThreadAware for RemotePanicProbe {
    fn relocate(&mut self, source: Option<&Thread>, destination: &Thread) {
        let source = source
            .expect("runtime control supplies the source worker for worker-local registration")
            .id();
        let destination = destination.id();
        self.source = Some(source);
        self.destination = Some(destination);
        assert!(
            self.installed.send((source, destination)).is_ok(),
            "the test retains the installation receiver until both workers install the hook"
        );
    }
}

#[derive(Clone)]
struct EventAddresses(Arc<Mutex<Vec<usize>>>);

impl ThreadAware for EventAddresses {
    fn relocate(&mut self, _source: Option<&Thread>, _destination: &Thread) {}
}

#[expect(clippy::panic, reason = "this test helper creates a contained task panic")]
async fn panic_with_payload(payload: u8) {
    std::panic::panic_any(payload);
}

#[test]
fn panic_hook_covers_async_user_panics_only() {
    let count = Arc::new(AtomicUsize::new(0));
    let runtime = Runtime::builder()
        .thread_pool(ThreadPool::new().async_workers(1))
        .on(HookFn::<TaskPanic, _>::new(
            PanicProbe {
                count: Arc::clone(&count),
                destination: None,
            },
            |event, data| {
                assert_eq!(data.destination, Some(std::thread::current().id()));
                assert_eq!(event.payload().downcast_ref::<&str>(), Some(&"async panic"));
                data.count.fetch_add(1, Ordering::SeqCst);
                event.set_ignore();
                Ok(())
            },
        ))
        .build()
        .unwrap();

    assert!(
        runtime
            .scheduler()
            .spawn_anywhere((), |_, ()| async { panic!("async panic") })
            .join()
            .unwrap_err()
            .is_panic()
    );
    assert!(
        runtime
            .scheduler()
            .spawn_blocking(|| panic!("blocking panic"))
            .join()
            .unwrap_err()
            .is_panic()
    );
    assert_eq!(count.load(Ordering::SeqCst), 1);
    assert_eq!(runtime.scheduler().spawn_anywhere((), |_, ()| async { 42 }).join().unwrap(), 42);
    runtime.stop().unwrap();
}

#[test]
fn panic_hook_selects_shutdown_from_the_payload() {
    let runtime = Runtime::builder()
        .thread_pool(ThreadPool::new().async_workers(1))
        .on(HookFn::<TaskPanic, _>::new((), |event, ()| {
            if event.payload().downcast_ref::<u32>() != Some(&2) {
                event.set_ignore();
            }
            Ok(())
        }))
        .build()
        .unwrap();

    assert!(
        runtime
            .scheduler()
            .spawn_anywhere((), |_, ()| async { std::panic::panic_any(1_u32) })
            .join()
            .unwrap_err()
            .is_panic()
    );
    assert_eq!(runtime.scheduler().spawn_anywhere((), |_, ()| async { 42 }).join().unwrap(), 42);

    assert!(
        runtime
            .scheduler()
            .spawn_anywhere((), |_, ()| async { std::panic::panic_any(2_u32) })
            .join()
            .unwrap_err()
            .is_panic()
    );
    assert!(runtime.stop().is_err());
}

#[test]
fn control_appends_panic_hooks_in_registration_order() {
    let runtime = Runtime::builder().thread_pool(ThreadPool::new().async_workers(1)).build().unwrap();
    let control = support::runtime_control(&runtime);

    let order = SharedLog(Arc::new(Mutex::new(Vec::new())));
    let (installed, installation) = mpsc::channel();
    control.on(HookFn::<TaskPanic, _>::new(
        RegistrationLog {
            log: order.clone(),
            installed,
        },
        |event, data| {
            data.log.push("ignore");
            event.set_ignore();
            Ok(())
        },
    ));
    installation.recv_timeout(Duration::from_secs(5)).unwrap();
    assert!(
        runtime
            .scheduler()
            .spawn_anywhere((), |_, ()| async { panic!("ignored panic") })
            .join()
            .unwrap_err()
            .is_panic()
    );
    assert_eq!(runtime.scheduler().spawn_anywhere((), |_, ()| async { 42 }).join().unwrap(), 42);

    assert_eq!(order.take(), ["ignore"]);

    let (installed, installation) = mpsc::channel();
    control.on(HookFn::<TaskPanic, _>::new(
        RegistrationLog {
            log: order.clone(),
            installed,
        },
        |event, data| {
            data.log.push("shutdown");
            event.set_shutdown();
            Ok(())
        },
    ));
    installation.recv_timeout(Duration::from_secs(5)).unwrap();
    assert!(
        runtime
            .scheduler()
            .spawn_anywhere((), |_, ()| async { panic!("shutdown panic") })
            .join()
            .unwrap_err()
            .is_panic()
    );
    assert_eq!(order.take(), ["ignore", "shutdown"]);
    assert!(runtime.stop().is_err());
}

#[test]
fn control_registration_applies_before_local_spawn() {
    let runtime = Runtime::builder().thread_pool(ThreadPool::new().async_workers(1)).build().unwrap();
    let calls = Arc::new(AtomicUsize::new(0));

    runtime
        .scheduler()
        .block_on(async |cx| {
            cx.control().on(TaskPanic::ignore());
            cx.control()
                .on(HookFn::<TaskPanic, _>::new(PanicCount(Arc::clone(&calls)), |_event, data| {
                    data.0.fetch_add(1, Ordering::SeqCst);
                    Ok(())
                }));
            let panic = cx.scheduler().spawn(async |_| panic!("local panic")).await.unwrap_err();
            assert!(panic.is_panic());
            assert_eq!(cx.scheduler().spawn(async |_| 42).await.unwrap(), 42);
        })
        .unwrap();

    assert_eq!(calls.load(Ordering::SeqCst), 1);
    runtime.stop().unwrap();
}

#[test]
fn local_registration_clones_once_and_relocates_from_the_current_worker() {
    let runtime = Runtime::builder().thread_pool(ThreadPool::new().async_workers(1)).build().unwrap();
    let clones = Arc::new(AtomicUsize::new(0));
    let (relocated, relocation) = mpsc::channel();

    let source = runtime
        .scheduler()
        .block_on(async |cx| {
            let source = cx.thread().id();
            cx.control().on(HookFn::<TaskPanic, _>::new(
                LocalRegistrationProbe {
                    clones: Arc::clone(&clones),
                    relocated,
                },
                |_event, _data| Ok(()),
            ));
            assert_eq!(clones.load(Ordering::SeqCst), 1);
            source
        })
        .unwrap();

    assert_eq!(relocation.try_recv().unwrap(), (source, source));
    runtime.stop().unwrap();
}

#[test]
fn worker_registration_relocates_and_runs_on_every_worker() {
    let runtime = Runtime::builder().thread_pool(ThreadPool::new().async_workers(2)).build().unwrap();
    let (installed, installations) = mpsc::channel();
    let (observed, observations) = mpsc::channel();

    let (workers, source, scheduler) = runtime
        .scheduler()
        .block_on(async |cx| {
            let workers: Vec<_> = cx.control().workers().collect();
            let source = cx.thread().id();
            cx.control().on(HookFn::<TaskPanic, _>::new(
                RemotePanicProbe {
                    source: None,
                    destination: None,
                    installed,
                    observed,
                },
                |event, data| {
                    let payload = *event.payload().downcast_ref::<u8>().unwrap();
                    assert!(
                        data.observed
                            .send((
                                std::thread::current().id(),
                                data.source.unwrap(),
                                data.destination.unwrap(),
                                payload,
                            ))
                            .is_ok(),
                        "the test retains the observation receiver until both callbacks run"
                    );
                    event.set_ignore();
                    Ok(())
                },
            ));
            (workers, source, cx.scheduler().clone())
        })
        .unwrap();

    let installed: Vec<_> = (0..workers.len())
        .map(|_| installations.recv_timeout(Duration::from_secs(5)).unwrap())
        .collect();
    assert!(workers.iter().all(|worker| installed.contains(&(source, worker.id()))));

    for (payload, worker) in (0_u8..).zip(&workers) {
        assert!(
            scheduler
                .spawn_at(worker, payload, panic_with_payload)
                .join()
                .unwrap_err()
                .is_panic()
        );
    }

    for _ in &workers {
        let (current, observed_source, destination, payload) = observations.recv_timeout(Duration::from_secs(5)).unwrap();
        assert_eq!(observed_source, source);
        assert_eq!(current, destination);
        assert_eq!(destination, workers[usize::from(payload)].id());
    }
    runtime.stop().unwrap();
}

#[test]
fn panic_callbacks_share_one_borrowed_event() {
    let addresses = EventAddresses(Arc::new(Mutex::new(Vec::new())));
    let runtime = Runtime::builder()
        .thread_pool(ThreadPool::new().async_workers(1))
        .on(HookFn::<TaskPanic, _>::new(addresses.clone(), |event, data| {
            let address = std::ptr::from_mut(event).addr();
            data.0.lock().unwrap().push(address);
            event.set_ignore();
            Ok(())
        }))
        .on(HookFn::<TaskPanic, _>::new(addresses.clone(), |event, data| {
            let address = std::ptr::from_mut(event).addr();
            data.0.lock().unwrap().push(address);
            event.set_ignore();
            Ok(())
        }))
        .build()
        .unwrap();

    assert!(
        runtime
            .scheduler()
            .spawn_anywhere((), |_, ()| async { panic!("shared event") })
            .join()
            .unwrap_err()
            .is_panic()
    );
    let addresses = addresses.0.lock().unwrap();
    assert_eq!(addresses.len(), 2);
    assert_eq!(addresses[0], addresses[1]);
    drop(addresses);
    runtime.stop().unwrap();
}

#[test]
fn control_worker_run_runs_on_every_worker() {
    let runtime = Runtime::builder().thread_pool(ThreadPool::new().async_workers(2)).build().unwrap();
    let control = runtime.scheduler().block_on(async |cx| cx.control().clone()).unwrap();
    let calls = Arc::new(AtomicUsize::new(0));
    let (initialized, initialization) = mpsc::channel();

    control.on(HookFn::<WorkerRun, _>::new(
        InitSignal {
            calls: PanicCount(Arc::clone(&calls)),
            initialized,
        },
        |event, data| {
            data.calls.0.fetch_add(1, Ordering::SeqCst);
            _ = data.initialized.send(());
            event.run();
            Ok(())
        },
    ));
    for _ in 0..control.workers().len() {
        initialization.recv_timeout(Duration::from_secs(5)).unwrap();
    }

    assert_eq!(calls.load(Ordering::SeqCst), 2);
    runtime.stop().unwrap();
}

#[derive(Clone)]
struct RetainedContext {
    context: Context,
    _lifetime: Arc<()>,
}

impl Drop for RetainedContext {
    fn drop(&mut self) {
        self.context.control().on(HookFn::<WorkerRun, _>::new((), |_event, ()| Ok(())));
    }
}

impl ThreadAware for RetainedContext {
    fn relocate(&mut self, source: Option<&Thread>, destination: &Thread) {
        self.context.relocate(source, destination);
    }
}

struct BlockingDrop {
    retained: bool,
    started: mpsc::Sender<()>,
    release: Arc<Mutex<mpsc::Receiver<()>>>,
}

impl Clone for BlockingDrop {
    fn clone(&self) -> Self {
        Self {
            retained: false,
            started: self.started.clone(),
            release: Arc::clone(&self.release),
        }
    }
}

#[expect(clippy::unwrap_used, reason = "test fixture failures use unwrap for concise backtraces")]
impl Drop for BlockingDrop {
    fn drop(&mut self) {
        if self.retained {
            self.started.send(()).unwrap();
            self.release.lock().unwrap().recv_timeout(Duration::from_secs(5)).unwrap();
        }
    }
}

impl ThreadAware for BlockingDrop {
    fn relocate(&mut self, _source: Option<&Thread>, _destination: &Thread) {}
}

#[test]
fn retained_worker_run_data_is_released_during_shutdown() {
    let runtime = Runtime::builder().thread_pool(ThreadPool::new().async_workers(1)).build().unwrap();
    let lifetime = Arc::new(());
    let weak = Arc::downgrade(&lifetime);

    runtime
        .scheduler()
        .block_on(async move |cx| {
            cx.control().on(HookFn::<WorkerRun, _>::new(
                RetainedContext {
                    context: cx.clone(),
                    _lifetime: lifetime,
                },
                |_event, _data| Ok(()),
            ));
        })
        .unwrap();

    assert!(weak.upgrade().is_some());
    runtime.stop().unwrap();
    assert!(weak.upgrade().is_none());
}

#[test]
fn shutdown_does_not_drop_retained_hook_data() {
    let runtime = Runtime::builder().thread_pool(ThreadPool::new().async_workers(1)).build().unwrap();
    let (started, drop_started) = mpsc::channel();
    let (release, released) = mpsc::channel();
    let control = runtime
        .scheduler()
        .block_on(async move |cx| {
            cx.control().on(HookFn::<WorkerRun, _>::new(
                BlockingDrop {
                    retained: true,
                    started,
                    release: Arc::new(Mutex::new(released)),
                },
                |_event, _data| Ok(()),
            ));
            cx.control().clone()
        })
        .unwrap();

    control.shutdown();
    assert!(drop_started.try_recv().is_err());

    let (stopped, stop_result) = mpsc::sync_channel(1);
    let stop = std::thread::spawn(move || stopped.send(runtime.stop()).unwrap());
    drop_started.recv_timeout(Duration::from_secs(5)).unwrap();
    release.send(()).unwrap();
    stop_result.recv_timeout(Duration::from_secs(5)).unwrap().unwrap();
    stop.join().unwrap();
}

#[test]
fn control_ignores_registration_after_shutdown_starts() {
    let runtime = Runtime::builder().thread_pool(ThreadPool::new().async_workers(1)).build().unwrap();
    let control = support::runtime_control(&runtime);
    let clones = Arc::new(AtomicUsize::new(0));

    control.shutdown();
    control.on(HookFn::<TaskPanic, _>::new(CloneCount(Arc::clone(&clones)), |_event, _data| Ok(())));

    assert_eq!(clones.load(Ordering::SeqCst), 0);
    runtime.stop().unwrap();
}

#[test]
fn control_clones_nonretained_hook_data_for_each_worker() {
    struct RegistrationData {
        clone_count: CloneCount,
        _original: Option<Arc<()>>,
    }

    impl Clone for RegistrationData {
        fn clone(&self) -> Self {
            Self {
                clone_count: self.clone_count.clone(),
                _original: None,
            }
        }
    }

    impl ThreadAware for RegistrationData {
        fn relocate(&mut self, _: Option<&Thread>, _: &Thread) {}
    }

    let runtime = Runtime::builder().thread_pool(ThreadPool::new().async_workers(1)).build().unwrap();
    let control = support::runtime_control(&runtime);
    let clones = Arc::new(AtomicUsize::new(0));
    let original = Arc::new(());
    let original_lifetime = Arc::downgrade(&original);

    control.on(HookFn::<TaskPanic, _>::new(
        RegistrationData {
            clone_count: CloneCount(Arc::clone(&clones)),
            _original: Some(original),
        },
        |_event, _data| Ok(()),
    ));

    assert_eq!(clones.load(Ordering::SeqCst), 1);
    // The runtime keeps the original for threads that attach later, until it stops.
    assert!(original_lifetime.upgrade().is_some());
    runtime.stop().unwrap();
    assert!(original_lifetime.upgrade().is_none());
}

thread_local! {
    /// The `WorkerRun` hooks whose callbacks are running on this thread, outermost first.
    static RUN_SCOPES: RefCell<Vec<u32>> = const { RefCell::new(Vec::new()) };
}

/// Identifies a `WorkerRun` hook in `RUN_SCOPES`.
#[derive(Clone)]
struct ScopeId(u32);

impl ThreadAware for ScopeId {
    fn relocate(&mut self, _source: Option<&Thread>, _destination: &Thread) {}
}

#[expect(clippy::unnecessary_wraps, reason = "a hook callback returns a Result")]
fn enter_scope(event: &mut WorkerRun<'_>, id: &ScopeId) -> Result<(), hook::Error> {
    assert_eq!(event.thread().id(), thread::current().id());
    RUN_SCOPES.with_borrow_mut(|scopes| scopes.push(id.0));
    event.run();
    RUN_SCOPES.with_borrow_mut(Vec::pop);
    Ok(())
}

fn run_scopes() -> Vec<u32> {
    RUN_SCOPES.with_borrow(Clone::clone)
}

/// Returns `Pending` once and wakes itself, so that the caller continues in a later worker cycle.
async fn yield_once() {
    let mut yielded = false;
    poll_fn(|cx| {
        if yielded {
            return Poll::Ready(());
        }
        yielded = true;
        cx.waker().wake_by_ref();
        Poll::Pending
    })
    .await;
}

#[test]
fn worker_run_hooks_wrap_the_run_of_a_worker_in_registration_order() {
    let (runtime, registry) = build_attachable(
        Runtime::builder()
            .on(HookFn::<WorkerRun, _>::new(ScopeId(1), enter_scope))
            .on(HookFn::<WorkerRun, _>::new(ScopeId(2), enter_scope)),
        ThreadPool::new(),
    );
    let (attached_tx, attached) = mpsc::channel();
    let thread = thread::spawn(move || {
        let worker = registry.attach_worker().unwrap();
        attached_tx.send(worker.context().scheduler().clone()).unwrap();
        worker.run();
        run_scopes()
    });
    let scheduler = attached.recv_timeout(Duration::from_secs(5)).unwrap();

    let in_task = scheduler.spawn(async |_| run_scopes()).join().unwrap();

    assert_eq!(in_task, vec![1, 2]);
    // The thread of the default pool runs its tasks inside the same hooks.
    assert_eq!(runtime.scheduler().block_on(async |_| run_scopes()).unwrap(), vec![1, 2]);
    runtime.stop().unwrap();
    // The callbacks end when `run` returns.
    assert_eq!(thread.join().unwrap(), Vec::<u32>::new());
}

thread_local! {
    /// The `WorkerRun` callbacks on this thread that returned without running the worker.
    static CALLBACKS_WITHOUT_RUN: Cell<usize> = const { Cell::new(0) };
}

#[test]
fn a_worker_runs_after_a_worker_run_callback_that_does_not_run_it() {
    let (runtime, registry) = build_attachable(
        Runtime::builder().on(HookFn::<WorkerRun, _>::new((), |_scope, ()| {
            CALLBACKS_WITHOUT_RUN.set(CALLBACKS_WITHOUT_RUN.get() + 1);
            Ok(())
        })),
        ThreadPool::new(),
    );
    let worker = registry.attach_worker().unwrap();
    let task = worker.context().scheduler().spawn(async |_| 7);
    let stopper = thread::spawn(move || {
        let value = task.join();
        runtime.stop().unwrap();
        value
    });

    worker.run();

    assert_eq!((stopper.join().unwrap().unwrap(), CALLBACKS_WITHOUT_RUN.get()), (7, 1));
}

/// Records the `WorkerRun` scopes that are active on the thread that drops it.
struct RecordScopesOnDrop(Arc<Mutex<Option<Vec<u32>>>>);

impl Drop for RecordScopesOnDrop {
    fn drop(&mut self) {
        *self.0.lock().unwrap() = Some(run_scopes());
    }
}

#[test]
fn a_worker_drops_its_tasks_inside_its_worker_run_hooks_at_shutdown() {
    let (runtime, registry) = build_attachable(
        Runtime::builder().on(HookFn::<WorkerRun, _>::new(ScopeId(1), enter_scope)),
        ThreadPool::new(),
    );
    let (cx, thread) = support::spawn_worker(&registry);
    let recorded = Arc::new(Mutex::new(None));
    let probe = RecordScopesOnDrop(Arc::clone(&recorded));
    let (started_tx, started) = mpsc::channel();
    let pending = cx.scheduler().spawn(move |_| async move {
        let _probe = probe;
        started_tx.send(()).unwrap();
        std::future::pending::<()>().await;
    });
    started.recv_timeout(Duration::from_secs(5)).unwrap();

    runtime.stop().unwrap();
    thread.join().unwrap();

    assert!(pending.join().unwrap_err().is_shutdown());
    assert_eq!(*recorded.lock().unwrap(), Some(vec![1]));
}

#[test]
fn a_worker_run_hook_registered_while_workers_run_applies_from_their_next_cycle() {
    let (runtime, registry) = attachable_runtime();

    // A task registers the hook on its own worker, and runs inside it after it yields.
    let from_task = runtime
        .scheduler()
        .block_on(async |cx| {
            cx.control().on(HookFn::<WorkerRun, _>::new(ScopeId(1), enter_scope));
            let before = run_scopes();
            yield_once().await;
            (before, run_scopes())
        })
        .unwrap();
    // A registration from outside the runtime reaches the running workers.
    support::runtime_control(&runtime).on(HookFn::<WorkerRun, _>::new(ScopeId(2), enter_scope));
    let from_outside = runtime
        .scheduler()
        .block_on(async |_| {
            yield_once().await;
            run_scopes()
        })
        .unwrap();
    // A thread that attaches later runs inside all hooks, and its task can add one.
    let (cx, thread) = support::spawn_worker(&registry);
    let from_attached = cx
        .scheduler()
        .spawn(async |cx| {
            let before = run_scopes();
            cx.control().on(HookFn::<WorkerRun, _>::new(ScopeId(3), enter_scope));
            yield_once().await;
            (before, run_scopes())
        })
        .join()
        .unwrap();

    assert_eq!(from_task, (vec![], vec![1]));
    assert_eq!(from_outside, vec![1, 2]);
    assert_eq!(from_attached, (vec![1, 2], vec![1, 2, 3]));
    runtime.stop().unwrap();
    thread.join().unwrap();
}

#[test]
fn a_worker_run_error_before_run_stops_the_runtime_with_that_error() {
    let runtime = Runtime::builder()
        .on(HookFn::<WorkerRun, _>::new((), |_event, ()| Err(hook::Error::new("setup failed"))))
        .build()
        .unwrap();

    runtime.scheduler().block_on(async |_| 42).unwrap_err();
    assert_eq!(runtime.stop().unwrap_err().to_string(), "setup failed");
}

#[test]
fn a_worker_run_error_after_run_is_reported_also_after_a_requested_stop() {
    let runtime = Runtime::builder()
        .on(HookFn::<WorkerRun, _>::new((), |event, ()| {
            event.run();
            Err(hook::Error::new("cleanup failed"))
        }))
        .build()
        .unwrap();

    assert_eq!(runtime.scheduler().block_on(async |_| 42).unwrap(), 42);
    assert_eq!(runtime.stop().unwrap_err().to_string(), "cleanup failed");
}

#[test]
fn an_inner_worker_run_error_ends_the_outer_callback_and_stops_the_runtime() {
    let (outer_ended, outer_end) = mpsc::channel();
    let runtime = Runtime::builder()
        .on(HookFn::<WorkerRun, _>::new(thread_aware::Unaware(outer_ended), |event, ended| {
            event.run();
            ended.0.send(()).unwrap();
            Ok(())
        }))
        .on(HookFn::<WorkerRun, _>::new((), |_event, ()| {
            Err(hook::Error::new("inner setup failed"))
        }))
        .build()
        .unwrap();

    outer_end.recv_timeout(Duration::from_secs(5)).unwrap();
    assert_eq!(runtime.stop().unwrap_err().to_string(), "inner setup failed");
}

#[derive(Clone)]
struct SpawnCount(Arc<AtomicUsize>);

impl ThreadAware for SpawnCount {
    fn relocate(&mut self, _source: Option<&Thread>, _destination: &Thread) {}
}

#[test]
fn a_task_spawn_error_rejects_the_task_skips_later_hooks_and_stops_the_runtime() {
    let later_calls = Arc::new(AtomicUsize::new(0));
    let runtime = Runtime::builder()
        .on(HookFn::<TaskSpawn, _>::new((), |_event, ()| Err(hook::Error::new("spawn refused"))))
        .on(HookFn::<TaskSpawn, _>::new(
            SpawnCount(Arc::clone(&later_calls)),
            |_event, calls| {
                calls.0.fetch_add(1, Ordering::SeqCst);
                Ok(())
            },
        ))
        .build()
        .unwrap();

    let error = runtime.scheduler().spawn_anywhere((), |_, ()| async { 42 }).join().unwrap_err();

    assert!(error.is_shutdown());
    assert_eq!(later_calls.load(Ordering::SeqCst), 0);
    assert_eq!(runtime.stop().unwrap_err().to_string(), "spawn refused");
}

#[test]
fn a_task_spawn_error_on_a_worker_rejects_the_task_and_stops_the_runtime() {
    let runtime = Runtime::builder()
        .thread_pool(ThreadPool::new().async_workers(1))
        .on(HookFn::<TaskSpawn, _>::new(
            SpawnCount(Arc::new(AtomicUsize::new(0))),
            |_event, spawns| {
                // The root task of `block_on` starts, and its child is refused.
                if spawns.0.fetch_add(1, Ordering::SeqCst) == 0 {
                    Ok(())
                } else {
                    Err(hook::Error::new("spawn refused"))
                }
            },
        ))
        .build()
        .unwrap();

    let child = runtime
        .scheduler()
        .block_on(async |cx| cx.scheduler().spawn(async |_| 42).await)
        .unwrap();

    assert!(child.unwrap_err().is_shutdown());
    assert_eq!(runtime.stop().unwrap_err().to_string(), "spawn refused");
}

/// Builds a runtime whose `TaskSpawn` hook refuses tasks once the test arms it, and calls `submit`
/// with the scheduler of its worker. This thread is not a worker, so each task leaves the thread.
fn assert_a_task_spawn_error_rejects(submit: impl FnOnce(&Scheduler, &Thread) -> JoinHandle<i32>) {
    let armed = Arc::new(AtomicBool::new(false));
    let runtime = Runtime::builder()
        .thread_pool(ThreadPool::new().async_workers(1))
        .on(HookFn::<TaskSpawn, _>::new(
            thread_aware::Unaware(Arc::clone(&armed)),
            |_event, armed| {
                if armed.0.load(Ordering::SeqCst) {
                    Err(hook::Error::new("spawn refused"))
                } else {
                    Ok(())
                }
            },
        ))
        .build()
        .unwrap();
    let (scheduler, worker) = runtime
        .scheduler()
        .block_on(async |cx| (cx.scheduler().clone(), cx.thread().clone()))
        .unwrap();
    armed.store(true, Ordering::SeqCst);

    let error = submit(&scheduler, &worker).join().unwrap_err();

    assert!(error.is_shutdown());
    assert_eq!(runtime.stop().unwrap_err().to_string(), "spawn refused");
}

#[test]
fn a_task_spawn_error_rejects_a_task_that_a_scheduler_sends_to_its_worker() {
    assert_a_task_spawn_error_rejects(|scheduler, _| scheduler.spawn(async |_| 42));
}

#[test]
fn a_task_spawn_error_rejects_a_task_that_a_scheduler_gives_to_the_pool() {
    assert_a_task_spawn_error_rejects(|scheduler, _| scheduler.spawn_anywhere((), |()| async { 42 }));
}

#[test]
fn a_task_spawn_error_rejects_a_task_that_a_scheduler_sends_to_a_named_worker() {
    assert_a_task_spawn_error_rejects(|scheduler, worker| scheduler.spawn_at(worker, (), |()| async { 42 }));
}

#[test]
fn a_task_panic_error_stops_the_runtime_with_that_error_also_after_an_ignore() {
    let runtime = Runtime::builder()
        .thread_pool(ThreadPool::new().async_workers(1))
        .on(TaskPanic::ignore())
        .on(HookFn::<TaskPanic, _>::new((), |_event, ()| {
            Err(hook::Error::new("panic report failed"))
        }))
        .build()
        .unwrap();

    let error = runtime
        .scheduler()
        .spawn_anywhere((), |_, ()| async { std::panic::panic_any(1_u32) })
        .join()
        .unwrap_err();

    assert!(error.is_panic());
    assert_eq!(runtime.stop().unwrap_err().to_string(), "panic report failed");
}

#[test]
fn a_hook_error_shows_and_returns_its_source() {
    let error = hook::Error::from(io::Error::other("context setup failed"));

    assert_eq!(error.to_string(), "context setup failed");
    assert!(error.source().unwrap().downcast_ref::<io::Error>().is_some());
}

#[test]
fn a_hook_error_from_runtime_error_stops_the_runtime_with_that_error() {
    let runtime = Runtime::builder()
        .on(HookFn::<WorkerRun, _>::new((), |_event, ()| {
            Runtime::builder().name("bad\0name").build()?;
            Ok(())
        }))
        .build()
        .unwrap();

    runtime.scheduler().block_on(async |_| 42).unwrap_err();
    let error = runtime.stop().unwrap_err();

    assert_eq!(error.to_string(), "runtime name must not contain a null character");
    let runtime_errors = std::iter::successors(Some(&error as &dyn StdError), |err| (*err).source())
        .filter(|err| err.is::<arty::runtime::Error>())
        .count();
    assert_eq!(runtime_errors, 2);
}
