// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Ready fast paths and blocking fallbacks retain their public telemetry.

#![expect(clippy::panic, clippy::unwrap_used, reason = "test helpers surface setup and snapshot failures")]

use std::sync::{Mutex, MutexGuard, mpsc};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use performables::sync as mode;
use performables::sync::barrier::Barrier;
use performables::sync::channel::{Receiver, bounded, oneshot, watch};
use performables::sync::condition::Condvar;
use seismograph::recorder::event::{Event, EventKind, ObjectId};
use seismograph::recorder::{Configuration, EventBufferCapacity, Policy};
use seismograph::snapshot::{SnapshotOptions, decode};
use testing::is_mutation_testing;

const DEADLINE: Duration = Duration::from_secs(if cfg!(miri) { 120 } else { 5 });

// This last-chance watchdog is deliberately generous so only a genuinely stuck scenario
// aborts. Mutation testing disables it so a mutation that hangs is measured as a timeout.
const WATCHDOG_TIMEOUT: Duration = Duration::from_secs(if cfg!(miri) { 300 } else { 30 });

/// Serializes recorder use within this integration-test executable.
static RECORDING: Mutex<()> = Mutex::new(());

/// Aborts a stuck scenario before any worker can survive recorder restoration.
struct ScenarioWatchdog {
    armed: Option<(mpsc::Sender<()>, JoinHandle<()>)>,
}

impl ScenarioWatchdog {
    /// Starts the watchdog unless mutation testing needs hangs to remain observable.
    fn start() -> Self {
        if is_mutation_testing() {
            return Self { armed: None };
        }

        let (sender, receiver) = mpsc::channel::<()>();
        let watchdog = std::thread::spawn(move || {
            if receiver.recv_timeout(WATCHDOG_TIMEOUT) == Err(mpsc::RecvTimeoutError::Timeout) {
                std::process::abort();
            }
        });

        Self {
            armed: Some((sender, watchdog)),
        }
    }
}

impl Drop for ScenarioWatchdog {
    fn drop(&mut self) {
        if let Some((sender, watchdog)) = self.armed.take() {
            _ = sender.send(());
            _ = watchdog.join();
        }
    }
}

/// Restores recorder configuration before releasing exclusive test access.
///
/// The worker finishes and all snapshots complete while the mutex stays held.
struct RecordingGuard {
    _lock: MutexGuard<'static, ()>,
}

impl RecordingGuard {
    fn start() -> Self {
        let guard = Self {
            _lock: RECORDING.lock().unwrap_or_else(std::sync::PoisonError::into_inner),
        };
        seismograph::recorder(
            Configuration::default()
                .general_events(Policy::enabled())
                .event_capacity_per_thread(EventBufferCapacity::new(256)),
        );
        guard
    }
}

impl Drop for RecordingGuard {
    fn drop(&mut self) {
        seismograph::recorder(Configuration::default());
    }
}

fn events() -> Vec<Event> {
    let encoded = seismograph::snapshot(SnapshotOptions::default()).unwrap();
    decode(encoded.as_bytes()).unwrap().events.events
}

/// Joins a worker before the recorder guard drops, including during unwind.
struct WorkerGuard<T>(Option<std::thread::JoinHandle<T>>);

impl<T> WorkerGuard<T> {
    fn new(worker: std::thread::JoinHandle<T>) -> Self {
        Self(Some(worker))
    }

    fn is_finished(&self) -> bool {
        self.0.as_ref().unwrap().is_finished()
    }

    fn join(&mut self) -> T {
        match self.0.take().unwrap().join() {
            Ok(result) => result,
            Err(payload) => std::panic::resume_unwind(payload),
        }
    }
}

impl<T> Drop for WorkerGuard<T> {
    fn drop(&mut self) {
        if let Some(worker) = self.0.take() {
            _ = worker.join();
        }
    }
}

/// Receives a worker message while preserving a worker panic that closed the channel.
fn receive_worker_message<T, U>(
    receiver: &mpsc::Receiver<T>,
    worker: &mut WorkerGuard<U>,
    timeout_message: &'static str,
    disconnect_message: &'static str,
) -> T {
    if is_mutation_testing() {
        if let Ok(message) = receiver.recv() {
            return message;
        }
        worker.join();
        panic!("{disconnect_message}");
    }

    match receiver.recv_timeout(DEADLINE) {
        Ok(message) => message,
        Err(mpsc::RecvTimeoutError::Disconnected) => {
            worker.join();
            panic!("{disconnect_message}");
        }
        Err(mpsc::RecvTimeoutError::Timeout) => panic!("{timeout_message}"),
    }
}

/// Frees a queue slot before a blocking-send worker is joined during unwind.
struct ReleaseQueueOnDrop<'a, T>(&'a Receiver<T>);

impl<T> Drop for ReleaseQueueOnDrop<'_, T> {
    fn drop(&mut self) {
        _ = self.0.try_recv();
    }
}

fn ready_events() {
    let thread_id = seismograph::recorder::thread_id();
    let native = Box::new(Barrier::<mode::Sync>::new(1));
    let asynchronous = Box::new(Barrier::<mode::Async>::new(1));
    let condition = Box::new(Condvar::<mode::Sync>::new());
    let ids = [
        ObjectId::from_ptr(std::ptr::from_ref(&*native).cast::<()>()),
        ObjectId::from_ptr(std::ptr::from_ref(&*asynchronous).cast::<()>()),
        ObjectId::from_ptr(std::ptr::from_ref(&*condition).cast::<()>()),
    ];
    for _ in 0..3 {
        assert!(native.wait().is_leader());
        assert!(asynchronous.wait().is_leader());
    }
    condition.notify_one();
    condition.notify_all();

    let (sender, receiver) = bounded(1);
    sender.send(7).unwrap();
    assert_eq!(receiver.recv(), Ok(7));
    assert!(receiver.recv_timeout(Duration::ZERO).unwrap_err().is_timeout());
    let (sender, receiver) = oneshot();
    sender.send(11).unwrap();
    assert_eq!(receiver.recv(), Ok(11));
    let (_sender, receiver) = oneshot::<u64>();
    assert!(receiver.recv_timeout(Duration::ZERO).unwrap_err().is_timeout());
    let (sender, receiver) = watch(0);
    sender.send(17).unwrap();
    assert_eq!(receiver.changed(), Ok(()));

    let captured = events();
    for id in &ids[..2] {
        let observed = captured
            .iter()
            .filter(|event| event.object_id() == Some(*id))
            .map(|event| event.kind)
            .collect::<Vec<_>>();
        assert_eq!(observed, [EventKind::BarrierAccess, EventKind::BarrierRelease].repeat(3));
    }
    assert_eq!(
        captured
            .iter()
            .filter(|event| event.object_id() == Some(ids[2]))
            .map(|event| event.kind)
            .collect::<Vec<_>>(),
        [EventKind::CondvarNotify; 2],
    );
    let count = |kind| {
        captured
            .iter()
            .filter(|event| event.thread_id == thread_id && event.kind == kind)
            .count()
    };
    assert_eq!(
        (
            count(EventKind::ChannelSend),
            count(EventKind::ChannelReceive),
            count(EventKind::ChannelSendContention),
            count(EventKind::ChannelReceiveContention),
        ),
        (3, 3, 0, 2),
    );
}

fn blocking_send_contention() {
    let (sender, receiver) = bounded(1);
    sender.send(7).unwrap();
    let (started_tx, started_rx) = mpsc::channel();
    let (finished_tx, finished_rx) = mpsc::channel();
    let mut worker = WorkerGuard::new(std::thread::spawn(move || {
        started_tx.send(seismograph::recorder::thread_id()).unwrap();
        finished_tx.send(sender.send(11)).unwrap();
    }));
    let _release = ReleaseQueueOnDrop(&receiver);
    let thread_id = receive_worker_message(
        &started_rx,
        &mut worker,
        "the worker must start before the deadline",
        "the worker must report its startup state",
    );
    let deadline = (!is_mutation_testing()).then(|| Instant::now() + DEADLINE);
    loop {
        if worker.is_finished() {
            worker.join();
            panic!("the full queue must block its sender");
        }
        if events()
            .iter()
            .any(|event| event.thread_id == thread_id && event.kind == EventKind::ChannelSendContention)
        {
            break;
        }
        if let Some(deadline) = deadline {
            assert!(Instant::now() < deadline, "the blocked sender must record contention");
        }
        std::thread::yield_now();
    }
    assert_eq!(receiver.recv(), Ok(7));
    let result = receive_worker_message(
        &finished_rx,
        &mut worker,
        "the blocked sender must finish before the deadline",
        "the worker must report its completion",
    );
    assert_eq!(result, Ok(()));
    worker.join();
    assert_eq!(receiver.recv(), Ok(11));
    assert_eq!(
        events()
            .iter()
            .filter(|event| event.thread_id == thread_id && event.kind == EventKind::ChannelSendContention)
            .count(),
        1,
    );
}

#[test]
fn disconnected_worker_reports_its_original_panic() {
    for channel_name in ["started_rx", "finished_rx"] {
        let panic_message = match channel_name {
            "started_rx" => "worker panicked before sending startup state",
            "finished_rx" => "worker panicked before sending completion state",
            _ => unreachable!(),
        };
        let (sender, receiver) = mpsc::channel::<()>();
        let mut worker = WorkerGuard::new(std::thread::spawn(move || {
            drop(sender);
            panic!("{panic_message}");
        }));

        let panic = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            receive_worker_message(&receiver, &mut worker, "worker timed out", "worker channel disconnected");
        }))
        .unwrap_err();
        let message = panic
            .downcast_ref::<String>()
            .map(String::as_str)
            .or_else(|| panic.downcast_ref::<&str>().copied())
            .unwrap();
        assert_eq!(message, panic_message, "{channel_name}");
    }
}

#[test]
fn ready_operations_and_blocking_handoffs_preserve_events() {
    let _watchdog = ScenarioWatchdog::start();
    let _recording = RecordingGuard::start();
    ready_events();
    blocking_send_contention();
}
