// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Runtime telemetry for ownership and synchronization primitives.

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::pin::pin;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc as StdArc, Mutex as StdMutex, MutexGuard, mpsc};
use std::task::{Context, Poll, Wake, Waker};
use std::thread::JoinHandle;
use std::time::Duration;

use performables::arc::{Arc, PerThread};
use performables::sync::once::OnceLock;
use performables::sync::{Async, barrier, condition, lock, mutex};
use seismograph::recorder::Configuration;
use seismograph::recorder::event::{self as recorder, EventKind};
use thread_aware::Relocator;

type Mutex<T> = mutex::Mutex<T, performables::sync::Async>;
type RwLock<T> = lock::RwLock<T, performables::sync::Async>;
type Barrier = barrier::Barrier<performables::sync::Async>;
type Condvar = condition::Condvar<performables::sync::Async>;

// This last-chance watchdog is deliberately generous so only a genuinely stuck scenario
// aborts. Mutation testing disables it so a mutation that hangs is measured as a timeout.
const WATCHDOG_TIMEOUT: Duration = Duration::from_secs(30);
/// Serializes recorder use within this integration-test executable.
static RECORDING: StdMutex<()> = StdMutex::new(());

/// Aborts a stuck scenario before any worker can survive recorder restoration.
struct ScenarioWatchdog {
    sender: Option<mpsc::Sender<()>>,
    watchdog: Option<JoinHandle<()>>,
}

impl ScenarioWatchdog {
    /// Starts the watchdog unless mutation testing or Miri needs hangs to remain observable.
    fn start() -> Self {
        if testing::watchdogs_disabled() {
            return Self {
                sender: None,
                watchdog: None,
            };
        }

        let (sender, receiver) = mpsc::channel::<()>();
        let watchdog = std::thread::spawn(move || {
            if receiver.recv_timeout(WATCHDOG_TIMEOUT) == Err(mpsc::RecvTimeoutError::Timeout) {
                eprintln!("telemetry test scenario exceeded its last-chance watchdog timeout");
                std::process::abort();
            }
        });

        Self {
            sender: Some(sender),
            watchdog: Some(watchdog),
        }
    }
}

impl Drop for ScenarioWatchdog {
    fn drop(&mut self) {
        if let Some(sender) = self.sender.take() {
            _ = sender.send(());
        }
        if let Some(watchdog) = self.watchdog.take() {
            _ = watchdog.join();
        }
    }
}

/// Restores recorder configuration before releasing exclusive test access.
///
/// The mutex guard remains held through worker joins and snapshot assertions.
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
                .general_events(seismograph::recorder::Policy::enabled().capture_backtraces(true))
                .arc_dereferences(seismograph::recorder::Policy::enabled().capture_backtraces(true))
                .event_capacity_per_thread(seismograph::recorder::EventBufferCapacity::new(if cfg!(miri) { 64 } else { 4_096 })),
        );
        guard
    }
}

/// Joins a worker before the recorder guard drops, including during unwind.
struct WorkerGuard<T>(Option<std::thread::JoinHandle<T>>);

impl<T> WorkerGuard<T> {
    fn new(worker: std::thread::JoinHandle<T>) -> Self {
        Self(Some(worker))
    }

    fn join(&mut self) -> T {
        self.0
            .take()
            .expect("worker is joined at most once")
            .join()
            .expect("worker panic should fail the test with its captured backtrace")
    }
}

impl<T> Drop for WorkerGuard<T> {
    fn drop(&mut self) {
        if let Some(worker) = self.0.take() {
            _ = worker.join();
        }
    }
}

/// Releases a barrier participant before a blocked worker is joined on unwind.
struct BarrierReleaseGuard<'a> {
    barrier: &'a Barrier,
    armed: bool,
}

impl<'a> BarrierReleaseGuard<'a> {
    fn new(barrier: &'a Barrier) -> Self {
        Self { barrier, armed: true }
    }

    fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for BarrierReleaseGuard<'_> {
    fn drop(&mut self) {
        if self.armed {
            _ = self.barrier.wait();
        }
    }
}

impl Drop for RecordingGuard {
    fn drop(&mut self) {
        seismograph::recorder(Configuration::default());
    }
}

/// Counts wakes used to create a controlled waker for the condition wait.
#[derive(Default)]
struct WakeCounter(AtomicUsize);

impl Wake for WakeCounter {
    fn wake(self: StdArc<Self>) {
        self.0.fetch_add(1, Ordering::Relaxed);
    }
}

fn waker(counter: &StdArc<WakeCounter>) -> Waker {
    Waker::from(StdArc::clone(counter))
}

#[test]
#[expect(clippy::too_many_lines, reason = "one scenario verifies all telemetry-enabled primitives")]
fn ownership_and_lock_operations_emit_runtime_telemetry() {
    let _watchdog = ScenarioWatchdog::start();
    let _recording = RecordingGuard::start();
    let value = Arc::new(7_u64);
    let arc_id = recorder::ObjectId::from_ptr(Arc::as_ptr(&value).cast::<()>());
    let other_thread = Arc::clone(&value);
    let mut worker = WorkerGuard::new(std::thread::spawn(move || std::hint::black_box(*other_thread)));
    worker.join();
    std::hint::black_box(*value);
    let dropped = Arc::new(8_u64);
    let dropped_id = recorder::ObjectId::from_ptr(Arc::as_ptr(&dropped).cast::<()>());
    drop(dropped);

    let mut relocated = Arc::<u64, PerThread>::new_with(|| 13);
    let relocated_id = recorder::ObjectId::from_ptr(Arc::as_ptr(&relocated).cast::<()>());
    _ = Relocator::between_threads().relocate(&mut relocated);

    let mutex = Mutex::new(());
    let mutex_id = recorder::ObjectId::from_ptr(std::ptr::from_ref(&mutex).cast::<()>());
    let mutex_guard = mutex.try_lock().unwrap();
    assert!(mutex.try_lock().is_none());
    drop(mutex_guard);
    let poison_panic = catch_unwind(AssertUnwindSafe(|| {
        let _guard = mutex.lock();
        panic!("poison telemetry mutex");
    }));
    assert!(poison_panic.is_err());
    drop(mutex.lock_result().unwrap_err().into_inner());
    mutex.clear_poison();
    mutex.clear_poison();

    let rw_lock = RwLock::new(());
    let rw_lock_id = recorder::ObjectId::from_ptr(std::ptr::from_ref(&rw_lock).cast::<()>());
    let read_guard = rw_lock.try_read().unwrap();
    assert!(rw_lock.try_write().is_none());
    drop(read_guard);
    let write_guard = rw_lock.try_write().unwrap();
    assert!(rw_lock.try_read().is_none());
    drop(write_guard);

    let barrier = Arc::new(Barrier::new(2));
    let barrier_id = recorder::ObjectId::from_ptr(std::ptr::from_ref(&*barrier).cast::<()>());
    let other_barrier = Arc::clone(&barrier);
    let mut barrier_thread = WorkerGuard::new(std::thread::spawn(move || other_barrier.wait()));
    let mut release_barrier = BarrierReleaseGuard::new(&barrier);
    let barrier_result = barrier.wait();
    release_barrier.disarm();
    let other_barrier_result = barrier_thread.join();
    assert_ne!(barrier_result.is_leader(), other_barrier_result.is_leader());

    let condition = Condvar::new();
    let condition_id = recorder::ObjectId::from_ptr(std::ptr::from_ref(&condition).cast::<()>());
    let condition_mutex = Mutex::new(());
    let counter = StdArc::new(WakeCounter::default());
    let condition_waker = waker(&counter);
    let mut condition_context = Context::from_waker(&condition_waker);
    let mut condition_wait = pin!(condition.wait_async(condition_mutex.lock()));
    assert!(condition_wait.as_mut().poll(&mut condition_context).is_pending());
    condition.notify_one();
    assert!(condition_wait.as_mut().poll(&mut condition_context).is_ready());

    let once = OnceLock::<_>::new();
    let once_id = recorder::ObjectId::from_ptr(std::ptr::from_ref(&once).cast::<()>());
    assert_eq!(once.get_or_init(|| 17), &17);
    let waiting_once = OnceLock::<_, Async>::new();
    let waiting_once_id = recorder::ObjectId::from_ptr(std::ptr::from_ref(&waiting_once).cast::<()>());
    let ready = StdArc::new(AtomicBool::new(false));
    let mut initialize = {
        let ready = StdArc::clone(&ready);
        pin!(waiting_once.get_or_init_async(move || std::future::poll_fn(move |_| {
            if ready.load(Ordering::Acquire) {
                Poll::Ready(19)
            } else {
                Poll::Pending
            }
        })))
    };
    let mut wait = pin!(waiting_once.get_or_init_async(|| async { 23 }));
    let mut context = Context::from_waker(Waker::noop());
    assert!(initialize.as_mut().poll(&mut context).is_pending());
    assert!(wait.as_mut().poll(&mut context).is_pending());
    ready.store(true, Ordering::Release);
    assert_eq!(initialize.as_mut().poll(&mut context), Poll::Ready(&19));
    assert_eq!(wait.as_mut().poll(&mut context), Poll::Ready(&19));

    let (channel_sender, channel_receiver) = performables::sync::channel::unbounded::<usize>();
    assert!(channel_receiver.try_recv().unwrap_err().is_empty());
    drop(channel_sender);

    let encoded = seismograph::snapshot(seismograph::snapshot::SnapshotOptions::default()).unwrap();
    let snapshot = seismograph::snapshot::decode(encoded.as_bytes()).unwrap().events;
    let arc_events = snapshot
        .events
        .iter()
        .filter(|event| event.object_id() == Some(arc_id))
        .collect::<Vec<_>>();
    let arc_threads = arc_events
        .iter()
        .map(|event| event.thread_id)
        .collect::<std::collections::HashSet<_>>();
    assert!(arc_events.iter().any(|event| event.kind == EventKind::ArcCreate));
    if !cfg!(miri) {
        assert!(
            arc_events
                .iter()
                .any(|event| event.kind == EventKind::ArcCreate && !event.call_stack.is_empty())
        );
    }
    assert!(arc_events.iter().any(|event| event.kind == EventKind::ArcClone));
    assert!(arc_events.iter().any(|event| event.kind == EventKind::ArcDeref));
    if !cfg!(miri) {
        assert!(
            arc_events
                .iter()
                .any(|event| event.kind == EventKind::ArcDeref && !event.call_stack.is_empty())
        );
    }
    assert!(arc_threads.len() >= 2);
    assert!(
        snapshot
            .events
            .iter()
            .any(|event| event.object_id() == Some(dropped_id) && event.kind == EventKind::ArcDrop)
    );
    assert!(
        snapshot
            .events
            .iter()
            .any(|event| event.object_id() == Some(relocated_id) && event.kind == EventKind::ArcRelocate)
    );
    assert!(
        snapshot
            .events
            .iter()
            .any(|event| event.object_id() == Some(mutex_id) && event.kind == EventKind::MutexContention)
    );
    assert!(
        snapshot
            .events
            .iter()
            .any(|event| event.object_id() == Some(mutex_id) && event.kind == EventKind::MutexRelease)
    );
    let poison_events = snapshot
        .events
        .iter()
        .filter(|event| event.object_id() == Some(mutex_id))
        .filter_map(|event| {
            matches!(
                event.kind,
                EventKind::LockPoisoned | EventKind::LockPoisonObserved | EventKind::LockPoisonCleared
            )
            .then_some(event.kind)
        })
        .collect::<Vec<_>>();
    assert_eq!(
        poison_events,
        vec![EventKind::LockPoisoned, EventKind::LockPoisonObserved, EventKind::LockPoisonCleared,]
    );
    if !cfg!(miri) {
        assert!(
            snapshot
                .events
                .iter()
                .filter(|event| event.object_id() == Some(mutex_id))
                .filter(|event| {
                    matches!(
                        event.kind,
                        EventKind::LockPoisoned | EventKind::LockPoisonObserved | EventKind::LockPoisonCleared
                    )
                })
                .all(|event| !event.call_stack.is_empty())
        );
    }
    assert!(
        snapshot
            .events
            .iter()
            .any(|event| event.object_id() == Some(rw_lock_id) && event.kind == EventKind::RwLockReadAccess)
    );
    assert!(
        snapshot
            .events
            .iter()
            .any(|event| event.object_id() == Some(rw_lock_id) && event.kind == EventKind::RwLockWriteContention)
    );
    assert!(
        snapshot
            .events
            .iter()
            .any(|event| event.object_id() == Some(rw_lock_id) && event.kind == EventKind::RwLockReadContention)
    );
    assert!(
        snapshot
            .events
            .iter()
            .any(|event| event.object_id() == Some(rw_lock_id) && event.kind == EventKind::RwLockReadRelease)
    );
    assert!(
        snapshot
            .events
            .iter()
            .any(|event| event.object_id() == Some(rw_lock_id) && event.kind == EventKind::RwLockWriteRelease)
    );
    assert!(
        snapshot
            .events
            .iter()
            .any(|event| event.object_id() == Some(barrier_id) && event.kind == EventKind::BarrierContention)
    );
    assert!(
        snapshot
            .events
            .iter()
            .any(|event| event.object_id() == Some(barrier_id) && event.kind == EventKind::BarrierRelease)
    );
    assert!(
        snapshot
            .events
            .iter()
            .any(|event| event.object_id() == Some(condition_id) && event.kind == EventKind::CondvarNotify)
    );
    assert!(
        snapshot
            .events
            .iter()
            .any(|event| event.object_id() == Some(condition_id) && event.kind == EventKind::CondvarContention)
    );
    assert!(
        snapshot
            .events
            .iter()
            .any(|event| event.object_id() == Some(condition_id) && event.kind == EventKind::CondvarAccess)
    );
    assert!(
        snapshot
            .events
            .iter()
            .any(|event| event.object_id() == Some(once_id) && event.kind == EventKind::OnceInitialize)
    );
    assert!(
        snapshot
            .events
            .iter()
            .any(|event| event.object_id() == Some(waiting_once_id) && event.kind == EventKind::OnceContention)
    );
    assert!(
        snapshot
            .events
            .iter()
            .any(|event| event.kind == EventKind::ChannelReceiveContention)
    );
}
