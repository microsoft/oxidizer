// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Integration tests for synchronization runtime telemetry.

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::pin::pin;
use std::task::Context;

use performables::arc::{Arc, PerThread};
use performables::sync::once::OnceLock;
use performables::sync::{self, barrier, condition, lock, mutex};
use performables_testing::edge_cases::join;
use seismograph::recorder::Configuration;
use seismograph::recorder::event::{self as recorder, EventKind};
use thread_aware::Relocator;

type Mutex<T> = mutex::Mutex<T, sync::Async>;
type RwLock<T> = lock::RwLock<T, sync::Async>;
type Barrier = barrier::Barrier<sync::Async>;
type Condvar = condition::Condvar<sync::Async>;

#[test]
#[cfg_attr(miri, ignore)]
#[expect(clippy::too_many_lines, reason = "one scenario verifies all telemetry-enabled primitives")]
fn ownership_and_lock_operations_emit_runtime_telemetry() {
    seismograph::recorder(
        Configuration::default()
            .general_events(seismograph::recorder::Policy::enabled().capture_backtraces(true))
            .arc_dereferences(seismograph::recorder::Policy::enabled().capture_backtraces(true))
            .event_capacity_per_thread(seismograph::recorder::EventBufferCapacity::new(4_096)),
    );

    let value = Arc::new(7_u64);
    let arc_id = recorder::ObjectId::from_ptr(Arc::as_ptr(&value).cast::<()>());
    let other_thread = Arc::clone(&value);
    join(std::thread::spawn(move || std::hint::black_box(*other_thread)));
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
    let barrier_thread = std::thread::spawn(move || other_barrier.wait());
    let barrier_result = barrier.wait();
    let other_barrier_result = join(barrier_thread);
    assert_ne!(barrier_result.is_leader(), other_barrier_result.is_leader());

    let condition = Condvar::new();
    let condition_id = recorder::ObjectId::from_ptr(std::ptr::from_ref(&condition).cast::<()>());
    let condition_mutex = Mutex::new(());
    let mut condition_context = Context::from_waker(std::task::Waker::noop());
    let mut condition_wait = pin!(condition.wait_async(condition_mutex.lock()));
    assert!(condition_wait.as_mut().poll(&mut condition_context).is_pending());
    condition.notify_one();
    assert!(condition_wait.as_mut().poll(&mut condition_context).is_ready());

    let once = OnceLock::<_>::new();
    let once_id = recorder::ObjectId::from_ptr(std::ptr::from_ref(&once).cast::<()>());
    assert_eq!(once.get_or_init(|| 17), &17);
    let waiting_once = Arc::new(OnceLock::<_>::new());
    let waiting_once_id = recorder::ObjectId::from_ptr(std::ptr::from_ref(&*waiting_once).cast::<()>());
    let setter_once = Arc::clone(&waiting_once);
    let once_setter = std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_millis(10));
        setter_once.set(19).unwrap();
    });
    assert_eq!(waiting_once.wait(), &19);
    join(once_setter);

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
    assert!(
        arc_events
            .iter()
            .any(|event| event.kind == EventKind::ArcCreate && !event.call_stack.is_empty())
    );
    assert!(arc_events.iter().any(|event| event.kind == EventKind::ArcClone));
    assert!(
        arc_events
            .iter()
            .any(|event| event.kind == EventKind::ArcDeref && !event.call_stack.is_empty())
    );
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

    seismograph::recorder(Configuration::default());
}
