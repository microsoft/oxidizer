// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Public async and blocking task monitoring contracts.

#![cfg(feature = "rt")]
#![expect(clippy::unwrap_used, reason = "test failures use unwrap for concise backtraces")]

mod support;

use std::collections::{BTreeMap, HashSet};
use std::pin::Pin;
use std::sync::{Mutex, mpsc};
use std::task::{Context, Poll};

use arty::runtime::hook::TaskPanic;
use arty::runtime::policy::MonitorPolicy;
use arty::runtime::thread::{BlockingTask, Pool as _};
use arty::runtime::{Runtime, ThreadPool};
use arty::task::{JoinError, JoinHandle};
use seismograph::recorder::event::{Event, EventKind};
use seismograph::recorder::runtime::{RuntimeId, TaskId};
use testing_aids::TEST_TIMEOUT;

use crate::support::WithBlocking;

static RECORDING: Mutex<()> = Mutex::new(());

trait JoinHandleExt {
    type Output;

    fn join(self) -> Result<Self::Output, JoinError>;
}

impl<R> JoinHandleExt for JoinHandle<R>
where
    R: Send + 'static,
{
    type Output = R;

    fn join(self) -> Result<Self::Output, JoinError> {
        futures::executor::block_on(self)
    }
}

struct RecordingGuard;

impl RecordingGuard {
    fn start() -> Self {
        seismograph::recorder(seismograph::recorder::Configuration::default().runtime_tasks(seismograph::recorder::Policy::enabled()));
        seismograph::recorder::clear_buffers().unwrap();
        Self
    }
}

impl Drop for RecordingGuard {
    fn drop(&mut self) {
        seismograph::recorder(seismograph::recorder::Configuration::default());
        seismograph::recorder::clear_buffers().unwrap();
    }
}

struct RuntimeCapture {
    events: Vec<Event>,
}

struct RuntimeRegistration {
    id: RuntimeId,
}

fn runtime_registration(name: &str) -> RuntimeRegistration {
    let bytes = seismograph::snapshot(seismograph::snapshot::SnapshotOptions::default()).unwrap();
    let decoded = seismograph::snapshot::decode(bytes.as_bytes()).unwrap();
    let source = decoded
        .sources
        .iter()
        .find(|source| source.id == seismograph_runtime::snapshot::source::ID)
        .expect("Arty registers the runtime source");
    let source = seismograph_runtime::snapshot::decode(&source.data).unwrap();
    let runtime = source
        .runtimes
        .iter()
        .find(|runtime| runtime.name == name)
        .expect("the named Arty runtime is active");
    RuntimeRegistration { id: runtime.id }
}

fn capture_events(runtime_id: RuntimeId) -> Vec<Event> {
    let bytes = seismograph::snapshot(seismograph::snapshot::SnapshotOptions::default()).unwrap();
    let decoded = seismograph::snapshot::decode(bytes.as_bytes()).unwrap();
    let mut events = decoded
        .events
        .events
        .into_iter()
        .filter(|event| event.runtime().is_some_and(|payload| payload.runtime_id == runtime_id))
        .collect::<Vec<_>>();
    events.sort_unstable_by_key(|event| (event.timestamp, event.thread_id, event.sequence));
    events
}

fn capture_runtime(name: &str) -> RuntimeCapture {
    let registration = runtime_registration(name);
    RuntimeCapture {
        events: capture_events(registration.id),
    }
}

fn task_events(events: &[Event]) -> BTreeMap<TaskId, Vec<&Event>> {
    let mut tasks = BTreeMap::<TaskId, Vec<&Event>>::new();
    for event in events {
        if !matches!(
            event.kind,
            EventKind::TaskSpawned
                | EventKind::TaskPollStarted
                | EventKind::TaskPollFinished
                | EventKind::TaskCompleted
                | EventKind::TaskCanceled
                | EventKind::TaskPanicked
                | EventKind::BlockingTaskSpawned
                | EventKind::BlockingTaskStarted
                | EventKind::BlockingTaskCompleted
                | EventKind::BlockingTaskCanceled
                | EventKind::BlockingTaskPanicked
        ) {
            continue;
        }
        let payload = event.runtime().unwrap();
        let Some(task) = TaskId::from_raw(payload.subject_id) else {
            continue;
        };
        tasks.entry(task).or_default().push(event);
    }
    tasks
}

fn assert_queue_and_execution_timing(events: &[&Event], blocking: bool) {
    let (spawned_kind, started_kind) = if blocking {
        (EventKind::BlockingTaskSpawned, EventKind::BlockingTaskStarted)
    } else {
        (EventKind::TaskSpawned, EventKind::TaskPollStarted)
    };
    let spawned = events
        .iter()
        .find(|event| event.kind == spawned_kind)
        .expect("recorded tasks retain their spawn event");
    let started = events.iter().find(|event| event.kind == started_kind);
    if let Some(started) = started {
        assert!(started.timestamp >= spawned.timestamp);
        if blocking {
            assert_eq!(started.runtime().unwrap().value_0, 0);
        }
    }
}

fn assert_poll_timing(events: &[&Event]) -> HashSet<EventKind> {
    let spawned_body_size = events
        .iter()
        .find(|event| event.kind == EventKind::TaskSpawned)
        .map(|event| event.runtime().unwrap().value_0);
    let mut started = None;
    let mut outcomes = HashSet::new();
    for event in events {
        match event.kind {
            EventKind::TaskPollStarted => {
                started = Some(event.timestamp);
            }
            EventKind::TaskPollFinished => {
                let _start = started.take().expect("each poll finish follows a poll start");
                let payload = event.runtime().unwrap();
                if let Some(body_size) = spawned_body_size {
                    assert_eq!(payload.value_0, body_size);
                }
                assert_eq!(payload.value_1, 0);
            }
            EventKind::TaskCompleted | EventKind::TaskCanceled | EventKind::TaskPanicked => {
                outcomes.insert(event.kind);
            }
            _ => {}
        }
    }
    outcomes
}

struct PendingProbe(Option<mpsc::Sender<()>>);

impl Future for PendingProbe {
    type Output = ();

    fn poll(mut self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<Self::Output> {
        if let Some(started) = self.0.take() {
            started.send(()).unwrap();
        }
        Poll::Pending
    }
}

struct SizedReady([u8; 17]);

impl Future for SizedReady {
    type Output = ();

    fn poll(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<Self::Output> {
        assert_eq!(self.get_mut().0[0], 1);
        Poll::Ready(())
    }
}

#[test]
#[cfg_attr(miri, ignore = "native snapshot symbolization covers this safe integration scenario")]
fn nested_relocating_tasks_record_body_size_origin_and_parent() {
    let _recording = RECORDING.lock().unwrap();
    let _guard = RecordingGuard::start();
    let name = "arty-nested-relocating-monitoring";
    let runtime = Runtime::builder()
        .name(name)
        .thread_pool(ThreadPool::new().async_workers(1))
        .monitor(MonitorPolicy::enabled())
        .build()
        .unwrap();
    seismograph::recorder::clear_buffers().unwrap();

    runtime
        .scheduler()
        .block_on(async |context| {
            context.scheduler().spawn_anywhere((), |()| SizedReady([1; 17])).await.unwrap();
            context
                .scheduler()
                .spawn_at(context.thread(), (), |()| SizedReady([1; 17]))
                .await
                .unwrap();
        })
        .unwrap();

    let events = capture_runtime(name).events;
    let spawned = events
        .iter()
        .filter(|event| event.kind == EventKind::TaskSpawned)
        .filter(|event| event.runtime().is_some_and(|payload| payload.related_id != 0))
        .collect::<Vec<_>>();
    assert_eq!(spawned.len(), 2);
    let tasks = task_events(&events);
    for event in spawned {
        let payload = event.runtime().unwrap();
        assert_ne!(payload.related_id, 0, "a nested task records its parent");
        assert!(payload.value_0 >= size_of::<SizedReady>() as u64);
        assert_poll_timing(&tasks[&TaskId::from_raw(payload.subject_id).unwrap()]);
    }

    runtime.stop().unwrap();
}

#[test]
#[cfg_attr(miri, ignore = "native snapshot symbolization covers this safe integration scenario")]
fn factory_panic_records_task_panicked_outcome() {
    let _recording = RECORDING.lock().unwrap();
    let _guard = RecordingGuard::start();
    let name = "arty-factory-panic-monitoring";
    let runtime = Runtime::builder()
        .name(name)
        .thread_pool(ThreadPool::new().async_workers(1))
        .on(arty::runtime::hook::TaskPanic::ignore())
        .monitor(MonitorPolicy::enabled())
        .build()
        .unwrap();
    seismograph::recorder::clear_buffers().unwrap();

    let panicked = runtime
        .scheduler()
        .spawn_anywhere((), |_, ()| -> std::future::Ready<()> { panic!("recorded factory panic") });
    assert!(panicked.join().unwrap_err().is_panic());

    let events = capture_runtime(name).events;
    assert_eq!(events.iter().filter(|event| event.kind == EventKind::TaskPanicked).count(), 1);
    assert_eq!(events.iter().filter(|event| event.kind == EventKind::TaskCanceled).count(), 0);
    runtime.stop().unwrap();
}

#[test]
#[cfg_attr(miri, ignore = "native snapshot symbolization covers this safe integration scenario")]
fn nested_factory_spawns_record_factory_task_as_parent_and_restore_on_panic() {
    let _recording = RECORDING.lock().unwrap();
    let _guard = RecordingGuard::start();
    let name = "arty-factory-parent-monitoring";
    let runtime = Runtime::builder()
        .name(name)
        .thread_pool(ThreadPool::new().async_workers(1))
        .on(arty::runtime::hook::TaskPanic::ignore())
        .monitor(MonitorPolicy::enabled())
        .build()
        .unwrap();
    seismograph::recorder::clear_buffers().unwrap();

    // Remote factory spawns a child task directly while building its future.
    let remote = runtime.scheduler().spawn_anywhere((), |cx, ()| {
        let child = cx.scheduler().spawn(|_| std::future::ready(1_u8));
        async move { child.await.unwrap() }
    });
    assert_eq!(remote.join().unwrap(), 1);

    let remote_events = capture_runtime(name).events;
    let remote_spawns = remote_events
        .iter()
        .filter(|event| event.kind == EventKind::TaskSpawned)
        .map(|event| {
            let payload = event.runtime().unwrap();
            (payload.subject_id, payload.related_id)
        })
        .collect::<Vec<_>>();
    assert_eq!(remote_spawns.len(), 2);
    assert_eq!(remote_spawns[0].1, 0, "the remote root task has no parent");
    assert_eq!(
        remote_spawns[1].1, remote_spawns[0].0,
        "a child spawned inside a remote factory records the remote task as its parent"
    );

    seismograph::recorder::clear_buffers().unwrap();

    // Local factory spawns a grandchild task, and a panicking local factory restores the outer task identity.
    runtime
        .scheduler()
        .block_on(async |cx| {
            let local_parent = cx.scheduler().spawn(|child_cx| {
                let grandchild = child_cx.scheduler().spawn(|_| std::future::ready(2_u8));
                async move { grandchild.await.unwrap() }
            });
            assert_eq!(local_parent.await.unwrap(), 2);

            let panicked = cx.scheduler().spawn(|_| -> std::future::Ready<()> {
                panic!("factory panic restores current task identity");
            });
            assert!(panicked.await.unwrap_err().is_panic());

            let sibling = cx.scheduler().spawn(|_| std::future::ready(3_u8));
            assert_eq!(sibling.await.unwrap(), 3);
        })
        .unwrap();

    let local_events = capture_runtime(name).events;
    let local_spawns = local_events
        .iter()
        .filter(|event| event.kind == EventKind::TaskSpawned)
        .map(|event| {
            let payload = event.runtime().unwrap();
            (payload.subject_id, payload.related_id)
        })
        .collect::<Vec<_>>();
    assert_eq!(local_spawns.len(), 5);
    let (root_id, root_parent) = local_spawns[0];
    let (local_parent_id, local_parent_of) = local_spawns[1];
    let (_grandchild_id, grandchild_parent) = local_spawns[2];
    let (_panicked_id, panicked_parent) = local_spawns[3];
    let (_sibling_id, sibling_parent) = local_spawns[4];
    assert_eq!(root_parent, 0);
    assert_eq!(local_parent_of, root_id);
    assert_eq!(
        grandchild_parent, local_parent_id,
        "a child spawned inside a local factory records the factory task as its parent"
    );
    assert_eq!(panicked_parent, root_id);
    assert_eq!(
        sibling_parent, root_id,
        "a panicking local factory must restore the caller task identity"
    );

    runtime.stop().unwrap();
}

#[test]
#[cfg_attr(miri, ignore = "native snapshot symbolization covers this safe integration scenario")]
fn remote_task_records_spawn_before_the_destination_consumes_its_submission() {
    let _recording = RECORDING.lock().unwrap();
    let _guard = RecordingGuard::start();
    let name = "arty-remote-spawn-monitoring";
    let runtime = Runtime::builder()
        .name(name)
        .thread_pool(ThreadPool::new().async_workers(1))
        .monitor(MonitorPolicy::enabled())
        .build()
        .unwrap();
    let scheduler = runtime.scheduler().block_on(async |context| context.scheduler().clone()).unwrap();
    seismograph::recorder::clear_buffers().unwrap();
    let (started_tx, started_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel();
    let blocker = scheduler.spawn(move |_| {
        std::future::poll_fn(move |_| {
            started_tx.send(()).unwrap();
            release_rx.recv_timeout(TEST_TIMEOUT).unwrap();
            Poll::Ready(())
        })
    });
    started_rx.recv_timeout(TEST_TIMEOUT).unwrap();
    let queued = scheduler.spawn(|_| std::future::ready(42));
    let queued_after = scheduler.spawn(|_| std::future::ready(43));

    let capture = capture_runtime(name);
    let waiting = task_events(&capture.events)
        .values()
        .filter(|events| {
            events.iter().any(|event| event.kind == EventKind::TaskSpawned)
                && events.iter().all(|event| event.kind != EventKind::TaskPollStarted)
        })
        .count();

    release_tx.send(()).unwrap();
    blocker.join().unwrap();
    assert_eq!(queued.join().unwrap(), 42);
    assert_eq!(queued_after.join().unwrap(), 43);
    assert_eq!(waiting, 2);
    runtime.stop().unwrap();
}

fn wait_until_async_worker_parks(runtime_id: RuntimeId) {
    let deadline = std::time::Instant::now() + TEST_TIMEOUT;
    loop {
        let events = capture_events(runtime_id);
        let async_worker = events
            .iter()
            .find(|event| event.kind == EventKind::TaskPollStarted)
            .map(|event| event.thread_id);
        if let Some(async_worker) = async_worker
            && events
                .iter()
                .any(|event| event.kind == EventKind::WorkerParked && event.thread_id == async_worker)
        {
            return;
        }
        assert!(
            testing_aids::is_mutation_testing() || std::time::Instant::now() < deadline,
            "async worker did not park before shutdown"
        );
        std::thread::yield_now();
    }
}

#[test]
#[cfg_attr(miri, ignore = "native snapshot symbolization covers this safe integration scenario")]
fn async_tasks_record_queue_poll_timing_and_terminal_outcomes() {
    let _recording = RECORDING.lock().unwrap();
    let _guard = RecordingGuard::start();
    let name = "arty-async-task-monitoring";
    let runtime = Runtime::builder()
        .name(name)
        .thread_pool(ThreadPool::new().async_workers(1))
        .monitor(MonitorPolicy::enabled())
        .on(TaskPanic::ignore())
        .build()
        .unwrap();
    let control = runtime.scheduler().block_on(async |context| context.control().clone()).unwrap();
    let registration = runtime_registration(name);
    assert_eq!(
        capture_events(registration.id)
            .iter()
            .filter(|event| event.kind == EventKind::WorkerStarted)
            .count(),
        2
    );
    seismograph::recorder::clear_buffers().unwrap();

    let completed = runtime
        .scheduler()
        .block_on(async |context| context.scheduler().spawn(async |_| 42))
        .unwrap();
    assert_eq!(completed.join().unwrap(), 42);
    let panicked = runtime
        .scheduler()
        .block_on(async |context| context.scheduler().spawn(async |_| panic!("recorded async panic")))
        .unwrap();
    assert!(panicked.join().unwrap_err().is_panic());
    let (started_tx, started_rx) = mpsc::channel();
    let canceled = runtime
        .scheduler()
        .block_on(async |context| context.scheduler().spawn(move |_| PendingProbe(Some(started_tx))))
        .unwrap();
    started_rx.recv_timeout(TEST_TIMEOUT).unwrap();
    wait_until_async_worker_parks(registration.id);
    control.shutdown();
    assert!(canceled.join().unwrap_err().is_shutdown());
    runtime.stop().unwrap();

    let capture = RuntimeCapture {
        events: capture_events(registration.id),
    };
    let tasks = task_events(&capture.events);
    let mut outcomes = HashSet::new();
    let mut canceled_tasks = 0;
    for events in tasks.values() {
        assert_queue_and_execution_timing(events, false);
        assert_eq!(events.iter().filter(|event| event.kind == EventKind::TaskSpawned).count(), 1);
        outcomes.extend(assert_poll_timing(events));
        if events.iter().any(|event| event.kind == EventKind::TaskCanceled) {
            canceled_tasks += 1;
        }
    }
    assert!(
        outcomes.contains(&EventKind::TaskCompleted),
        "a successful terminal task is retained"
    );
    assert!(outcomes.contains(&EventKind::TaskPanicked), "a panicked terminal task is retained");
    assert_eq!(canceled_tasks, 1);
    assert_eq!(
        capture.events.iter().filter(|event| event.kind == EventKind::TaskSpawned).count(),
        6
    );
    let async_worker = capture
        .events
        .iter()
        .find(|event| event.kind == EventKind::TaskPollStarted)
        .unwrap()
        .thread_id;
    assert!(
        capture
            .events
            .iter()
            .any(|event| event.kind == EventKind::WorkerParked && event.thread_id == async_worker)
    );
    assert!(
        capture
            .events
            .iter()
            .any(|event| event.kind == EventKind::WorkerUnparked && event.thread_id == async_worker)
    );

    assert_eq!(
        capture.events.iter().filter(|event| event.kind == EventKind::WorkerStopped).count(),
        2
    );
}

#[test]
#[cfg_attr(miri, ignore = "native snapshot symbolization covers this safe integration scenario")]
fn blocking_tasks_record_queue_execution_timing_and_terminal_outcomes() {
    let _recording = RECORDING.lock().unwrap();
    let _guard = RecordingGuard::start();
    let name = "arty-blocking-task-monitoring";
    let runtime = Runtime::builder()
        .name(name)
        .thread_pool(ThreadPool::new().async_workers(1).max_blocking_threads(1))
        .monitor(MonitorPolicy::enabled())
        .build()
        .unwrap();
    let control = runtime.scheduler().block_on(async |context| context.control().clone()).unwrap();
    let scheduler = runtime.scheduler();
    let registration = runtime_registration(name);
    assert_eq!(
        capture_events(registration.id)
            .iter()
            .filter(|event| event.kind == EventKind::WorkerStarted)
            .count(),
        2
    );
    seismograph::recorder::clear_buffers().unwrap();

    let (release_tx, release_rx) = mpsc::channel();
    let (started_tx, started_rx) = mpsc::channel();
    let blocker = scheduler.spawn_blocking(move || {
        started_tx.send(()).unwrap();
        release_rx.recv_timeout(TEST_TIMEOUT).unwrap();
    });
    started_rx.recv_timeout(TEST_TIMEOUT).unwrap();
    let completed = scheduler.spawn_blocking(|| 42);
    let panicked = scheduler.spawn_blocking(|| panic!("recorded blocking panic"));
    release_tx.send(()).unwrap();
    blocker.join().unwrap();
    assert_eq!(completed.join().unwrap(), 42);
    assert!(panicked.join().unwrap_err().is_panic());

    let (release_tx, release_rx) = mpsc::channel();
    let (started_tx, started_rx) = mpsc::channel();
    let blocker = scheduler.spawn_blocking(move || {
        started_tx.send(()).unwrap();
        release_rx.recv_timeout(TEST_TIMEOUT).unwrap();
    });
    started_rx.recv_timeout(TEST_TIMEOUT).unwrap();
    let canceled = scheduler.spawn_blocking(|| 7);
    control.shutdown();
    release_tx.send(()).unwrap();
    let _ = blocker.join();
    assert!(canceled.join().unwrap_err().is_shutdown());
    runtime.stop().unwrap();

    let capture = RuntimeCapture {
        events: capture_events(registration.id),
    };
    let tasks = task_events(&capture.events);

    let mut completed_tasks = 0;
    let mut panicked_tasks = 0;
    let mut canceled_tasks = 0;
    for events in tasks.values() {
        assert_queue_and_execution_timing(events, true);
        let started = events.iter().find(|event| event.kind == EventKind::BlockingTaskStarted);
        let terminal = events.iter().find(|event| {
            matches!(
                event.kind,
                EventKind::BlockingTaskCompleted | EventKind::BlockingTaskPanicked | EventKind::BlockingTaskCanceled
            )
        });
        match terminal.map(|event| event.kind) {
            Some(EventKind::BlockingTaskCompleted) => completed_tasks += 1,
            Some(EventKind::BlockingTaskPanicked) => panicked_tasks += 1,
            Some(EventKind::BlockingTaskCanceled) => {
                canceled_tasks += 1;
                assert!(started.is_none(), "a canceled queued task never starts execution");
            }
            _ => {}
        }
        if let (Some(started), Some(terminal)) = (started, terminal) {
            let payload = terminal.runtime().unwrap();
            assert_eq!(payload.value_0, terminal.timestamp.ticks() - started.timestamp.ticks());
            assert_eq!(terminal.thread_id, started.thread_id);
        }
    }
    assert_eq!((completed_tasks, panicked_tasks, canceled_tasks), (3, 1, 1));
    assert_eq!(
        capture
            .events
            .iter()
            .filter(|event| event.kind == EventKind::BlockingTaskSpawned)
            .count(),
        5
    );
    assert_eq!(
        capture.events.iter().filter(|event| event.kind == EventKind::WorkerStopped).count(),
        2
    );
}

/// Returns the worker that started each blocking function, and the number of functions that completed and panicked.
fn blocking_runs(capture: &RuntimeCapture) -> (HashSet<seismograph::recorder::thread::ThreadId>, (usize, usize)) {
    let mut workers = HashSet::new();
    let (mut completed, mut panicked) = (0, 0);
    for events in task_events(&capture.events).values() {
        assert_queue_and_execution_timing(events, true);
        let started = events.iter().find(|event| event.kind == EventKind::BlockingTaskStarted).unwrap();
        workers.insert(started.thread_id);
        completed += events.iter().filter(|event| event.kind == EventKind::BlockingTaskCompleted).count();
        panicked += events.iter().filter(|event| event.kind == EventKind::BlockingTaskPanicked).count();
    }
    (workers, (completed, panicked))
}

#[test]
#[cfg_attr(miri, ignore = "native snapshot symbolization covers this safe integration scenario")]
fn a_thread_of_an_application_pool_registers_once_and_records_each_function() {
    let _recording = RECORDING.lock().unwrap();
    let _guard = RecordingGuard::start();
    let name = "arty-application-pool-monitoring";
    let runtime = Runtime::builder()
        .name(name)
        .thread_pool(WithBlocking {
            workers: ThreadPool::new().async_workers(1),
            execute: BlockingTask::run,
        })
        .monitor(MonitorPolicy::enabled())
        .build()
        .unwrap();
    let scheduler = runtime.scheduler().block_on(async |context| context.scheduler().clone()).unwrap();
    seismograph::recorder::clear_buffers().unwrap();

    // The pool runs each function on the submitting thread, so the nested function runs inside the outer one.
    let nested = scheduler.clone();
    let outer = scheduler.spawn_blocking(move || nested.spawn_blocking(|| 41).join().unwrap() + 1);
    assert_eq!(outer.join().unwrap(), 42);
    assert!(
        scheduler
            .spawn_blocking(|| panic!("recorded blocking panic"))
            .join()
            .unwrap_err()
            .is_panic()
    );

    let capture = capture_runtime(name);
    let (workers, outcomes) = blocking_runs(&capture);
    assert_eq!(outcomes, (2, 1));
    assert_eq!(workers.len(), 1, "the thread registers one worker for the pool");
    let worker = workers.into_iter().next();
    let transitions = |kind| {
        capture
            .events
            .iter()
            .filter(|event| event.kind == kind && Some(event.thread_id) == worker)
            .count()
    };
    // The worker runs from the start of the outer function to its end, also while the nested function runs.
    assert_eq!(
        (transitions(EventKind::WorkerUnparked), transitions(EventKind::WorkerParked)),
        (2, 2)
    );

    runtime.stop().unwrap();
}

#[test]
#[cfg_attr(miri, ignore = "native snapshot symbolization covers this safe integration scenario")]
fn a_function_that_an_application_pool_forwards_records_the_thread_pool_thread_that_runs_it() {
    let _recording = RECORDING.lock().unwrap();
    let _guard = RecordingGuard::start();
    let name = "arty-forwarded-function-monitoring";
    let forward_to = ThreadPool::new().max_blocking_threads(1);
    let runtime = Runtime::builder()
        .name(name)
        .thread_pool(WithBlocking {
            workers: ThreadPool::new().async_workers(1),
            execute: move |job| forward_to.execute_blocking(job),
        })
        .monitor(MonitorPolicy::enabled())
        .build()
        .unwrap();
    seismograph::recorder::clear_buffers().unwrap();

    let thread = runtime.scheduler().spawn_blocking(|| std::thread::current().id()).join().unwrap();

    let capture = capture_runtime(name);
    let (workers, outcomes) = blocking_runs(&capture);
    assert_eq!((workers.len(), outcomes), (1, (1, 0)));
    assert!(
        capture
            .events
            .iter()
            .any(|event| event.kind == EventKind::WorkerUnparked && workers.contains(&event.thread_id))
    );
    assert_ne!(thread, std::thread::current().id());

    runtime.stop().unwrap();
}

#[test]
#[cfg_attr(miri, ignore = "native snapshot symbolization covers this safe integration scenario")]
fn async_worker_drive_reports_executor_cycles_with_task_counts() {
    let _recording = RECORDING.lock().unwrap();
    let _guard = RecordingGuard::start();
    let name = "arty-worker-cycle-monitoring";
    let runtime = Runtime::builder()
        .name(name)
        .thread_pool(ThreadPool::new().async_workers(1))
        .monitor(MonitorPolicy::enabled())
        .build()
        .unwrap();
    let registration = runtime_registration(name);

    // Run a task that wakes itself immediately so consecutive executor cycles complete without parking.
    let result = runtime
        .scheduler()
        .block_on(async |_| {
            let mut yielded = false;
            std::future::poll_fn(|cx| {
                if yielded {
                    Poll::Ready(7_u32)
                } else {
                    yielded = true;
                    cx.waker().wake_by_ref();
                    Poll::Pending
                }
            })
            .await
        })
        .unwrap();
    assert_eq!(result, 7);

    runtime.stop().unwrap();
    let events = capture_events(registration.id);
    let cycle_events = events
        .iter()
        .filter(|event| matches!(event.kind, EventKind::WorkerCycleStarted | EventKind::WorkerCycleFinished))
        .collect::<Vec<_>>();
    let started_count = cycle_events
        .iter()
        .filter(|event| event.kind == EventKind::WorkerCycleStarted)
        .count();
    let finished_cycles = cycle_events
        .iter()
        .filter(|event| event.kind == EventKind::WorkerCycleFinished)
        .map(|event| {
            let payload = event.runtime().unwrap();
            (payload.value_0, payload.value_1)
        })
        .collect::<Vec<_>>();
    assert_eq!(started_count, finished_cycles.len());
    assert_eq!(finished_cycles, [(1, 0), (0, 1)]);
}

struct SizedYield {
    body: [u8; 17],
    first_poll: bool,
}

impl Future for SizedYield {
    type Output = ();

    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        let this = self.get_mut();
        assert_eq!(this.body[0], 1);
        if std::mem::take(&mut this.first_poll) {
            seismograph::recorder(seismograph::recorder::Configuration::default().runtime_tasks(seismograph::recorder::Policy::enabled()));
            cx.waker().wake_by_ref();
            Poll::Pending
        } else {
            Poll::Ready(())
        }
    }
}

#[test]
#[cfg_attr(miri, ignore = "native snapshot symbolization covers this safe integration scenario")]
fn normal_and_late_recordings_report_the_same_body_size() {
    fn future(_: arty::task::Context, (): ()) -> SizedYield {
        SizedYield {
            body: [1; 17],
            first_poll: true,
        }
    }

    let _recording = RECORDING.lock().unwrap();
    let _guard = RecordingGuard::start();
    let name = "arty-stored-future-size";
    let runtime = Runtime::builder()
        .name(name)
        .thread_pool(ThreadPool::new().async_workers(1))
        .monitor(MonitorPolicy::enabled())
        .build()
        .unwrap();
    let registration = runtime_registration(name);

    let run_and_measure = |record_from_spawn: bool, run: &dyn Fn()| {
        seismograph::recorder(if record_from_spawn {
            seismograph::recorder::Configuration::default().runtime_tasks(seismograph::recorder::Policy::enabled())
        } else {
            seismograph::recorder::Configuration::default()
        });
        seismograph::recorder::clear_buffers().unwrap();
        run();
        let events = capture_events(registration.id);
        let tasks = task_events(&events);
        assert_eq!(tasks.len(), 1);
        let events = tasks.values().next().unwrap();
        let finished_sizes = events
            .iter()
            .filter(|event| event.kind == EventKind::TaskPollFinished)
            .map(|event| event.runtime().unwrap().value_0)
            .collect::<Vec<_>>();
        let size = *finished_sizes.first().unwrap();
        assert!(size > 0);
        assert!(finished_sizes.iter().all(|&value| value == size));
        let spawned = events.iter().find(|event| event.kind == EventKind::TaskSpawned);
        if record_from_spawn {
            assert_eq!(spawned.unwrap().runtime().unwrap().value_0, size);
        } else {
            assert!(spawned.is_none());
        }
        size
    };

    let scheduler = runtime.scheduler().block_on(async |context| context.scheduler().clone()).unwrap();
    let spawn_normal = run_and_measure(true, &|| scheduler.spawn(|cx| future(cx, ())).join().unwrap());
    let spawn_late = run_and_measure(false, &|| scheduler.spawn(|cx| future(cx, ())).join().unwrap());
    assert_eq!(spawn_normal, spawn_late);

    let spawn_anywhere_normal = run_and_measure(true, &|| runtime.scheduler().spawn_anywhere((), future).join().unwrap());
    let spawn_anywhere_late = run_and_measure(false, &|| runtime.scheduler().spawn_anywhere((), future).join().unwrap());
    assert_eq!(spawn_anywhere_normal, spawn_anywhere_late);
    assert!(spawn_anywhere_normal >= size_of::<SizedYield>() as u64);

    let block_on_normal = run_and_measure(true, &|| runtime.scheduler().block_on(|cx| future(cx, ())).unwrap());
    let block_on_late = run_and_measure(false, &|| runtime.scheduler().block_on(|cx| future(cx, ())).unwrap());
    assert_eq!(block_on_normal, block_on_late);

    runtime.stop().unwrap();
}
