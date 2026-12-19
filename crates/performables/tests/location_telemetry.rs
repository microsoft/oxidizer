// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Caller source-location tracking for instrumented `performables` operations.

#![expect(clippy::unwrap_used, reason = "test failures use unwrap for concise backtraces")]

use std::pin::Pin;
use std::sync::{Mutex as StdMutex, MutexGuard};
use std::task::{Context, Poll, Waker};
use std::time::Duration;

use performables::arc::{Arc, PerThread};
use performables::sync::barrier::Barrier;
use performables::sync::channel::{bounded, oneshot, watch};
use performables::sync::condition::Condvar;
use performables::sync::lock::RwLock;
use performables::sync::mutex::Mutex;
use performables::sync::notify::Notify;
use performables::sync::once::{LazyLock, OnceLock};
use performables::sync::semaphore::Semaphore;
use performables::sync::waker::AtomicWaker;
use performables::sync::{Async, Sync};
use seismograph::recorder::event::{Event, EventKind};
use seismograph::recorder::{Configuration, EventBufferCapacity, Policy};
use thread_aware::{Relocator, ThreadAware};

static RECORDING: StdMutex<()> = StdMutex::new(());

struct RecordingGuard {
    _lock: MutexGuard<'static, ()>,
}

impl RecordingGuard {
    fn start() -> Self {
        // Construct the restoration guard before changing the process-global recorder.
        let guard = Self {
            _lock: RECORDING.lock().unwrap_or_else(std::sync::PoisonError::into_inner),
        };
        let policy = Policy::enabled();
        seismograph::recorder(
            Configuration::new()
                .general_events(policy)
                .arc_dereferences(policy)
                .event_capacity_per_thread(EventBufferCapacity::new(1024)),
        );
        seismograph::recorder::clear_buffers().unwrap();
        guard
    }
}

impl Drop for RecordingGuard {
    fn drop(&mut self) {
        // `Drop` restores the recorder before the mutex field unlocks.
        seismograph::recorder(Configuration::default());
    }
}

fn current_events() -> Vec<Event> {
    seismograph::recorder::current_thread_events().unwrap()
}

fn poll_once<F: Future>(mut future: Pin<&mut F>) -> Poll<F::Output> {
    let mut context = Context::from_waker(Waker::noop());
    future.as_mut().poll(&mut context)
}

fn assert_event_line(events: &[Event], kind: EventKind, expected_line: u32) {
    let matching: Vec<_> = events.iter().filter(|event| event.kind == kind).collect();
    assert!(
        !matching.is_empty(),
        "expected at least one {kind:?} event at line {expected_line}, got none"
    );
    for event in matching {
        let location = event.location.as_ref().unwrap();
        assert_eq!(
            (location.file(), location.line()),
            (file!(), expected_line),
            "event {kind:?} recorded wrong location {location}"
        );
    }
}

#[test]
fn mutex_sync_and_async_operations_record_caller_locations() {
    let _recording = RecordingGuard::start();

    let sync_mutex = Mutex::<_, Sync>::new(1_u32);
    let before = current_events().len();
    let lock_line = line!() + 1;
    let guard = sync_mutex.lock();
    let try_contended_line = line!() + 1;
    assert!(sync_mutex.try_lock().is_none());
    drop(guard);
    let try_ok_line = line!() + 1;
    let guard = sync_mutex.try_lock().unwrap();
    drop(guard);

    let events = current_events();
    let slice = &events[before..];
    let accesses: Vec<_> = slice.iter().filter(|e| e.kind == EventKind::MutexAccess).collect();
    assert_eq!(accesses.len(), 2);
    assert_eq!(accesses[0].location.as_ref().unwrap().file(), file!());
    assert_eq!(accesses[0].location.as_ref().unwrap().line(), lock_line);
    assert_eq!(accesses[1].location.as_ref().unwrap().file(), file!());
    assert_eq!(accesses[1].location.as_ref().unwrap().line(), try_ok_line);
    assert_event_line(slice, EventKind::MutexContention, try_contended_line);
    let releases: Vec<_> = slice.iter().filter(|e| e.kind == EventKind::MutexRelease).collect();
    assert_eq!(releases.len(), 2);
    assert!(releases.iter().all(|e| e.location.is_none()));

    let async_mutex = Mutex::<_, Async>::new(2_u32);
    let held = async_mutex.lock();
    let before = current_events().len();
    let lock_async_line = line!() + 1;
    let mut future = std::pin::pin!(async_mutex.lock_async());
    // Polling happens inside a helper function on a different line, but events
    // must still point back to the `lock_async()` call site above.
    assert!(poll_once(future.as_mut()).is_pending());
    drop(held);
    let Poll::Ready(guard) = poll_once(future.as_mut()) else {
        panic!("released async mutex must become ready");
    };
    drop(guard);

    let events = current_events();
    let slice = &events[before..];
    assert_event_line(slice, EventKind::MutexContention, lock_async_line);
    assert_event_line(slice, EventKind::MutexAccess, lock_async_line);
    let async_releases: Vec<_> = slice.iter().filter(|e| e.kind == EventKind::MutexRelease).collect();
    assert_eq!(async_releases.len(), 2);
    assert!(async_releases.iter().all(|e| e.location.is_none()));
}

#[test]
fn rwlock_sync_and_async_operations_record_caller_locations() {
    let _recording = RecordingGuard::start();

    let lock = RwLock::<_, Async>::new(5_u32);
    let before = current_events().len();
    let read_line = line!() + 1;
    let read_guard = lock.read();
    let try_write_contended_line = line!() + 1;
    assert!(lock.try_write().is_none());
    let write_async_line = line!() + 1;
    let mut write_future = std::pin::pin!(lock.write_async());
    assert!(poll_once(write_future.as_mut()).is_pending());
    drop(read_guard);
    let Poll::Ready(write_guard) = poll_once(write_future.as_mut()) else {
        panic!("released rwlock must grant write access");
    };
    let read_async_line = line!() + 1;
    let mut read_future = std::pin::pin!(lock.read_async());
    assert!(poll_once(read_future.as_mut()).is_pending());
    drop(write_guard);
    let Poll::Ready(read_guard) = poll_once(read_future.as_mut()) else {
        panic!("released rwlock must grant read access");
    };
    drop(read_guard);

    let events = current_events();
    let slice = &events[before..];
    let read_accesses: Vec<_> = slice.iter().filter(|e| e.kind == EventKind::RwLockReadAccess).collect();
    assert_eq!(read_accesses.len(), 2);
    assert_eq!(read_accesses[0].location.as_ref().unwrap().line(), read_line);
    assert_eq!(read_accesses[1].location.as_ref().unwrap().line(), read_async_line);
    assert_event_line(slice, EventKind::RwLockReadContention, read_async_line);

    let write_contentions: Vec<_> = slice.iter().filter(|e| e.kind == EventKind::RwLockWriteContention).collect();
    assert_eq!(write_contentions.len(), 2);
    assert_eq!(write_contentions[0].location.as_ref().unwrap().line(), try_write_contended_line);
    assert_eq!(write_contentions[1].location.as_ref().unwrap().line(), write_async_line);
    assert_event_line(slice, EventKind::RwLockWriteAccess, write_async_line);
    assert!(
        slice
            .iter()
            .filter(|e| matches!(e.kind, EventKind::RwLockReadRelease | EventKind::RwLockWriteRelease))
            .all(|e| e.location.is_none())
    );
}

#[test]
fn condvar_barrier_notify_and_once_record_caller_locations() {
    let _recording = RecordingGuard::start();

    // Condvar
    let mutex = Mutex::<_, Async>::new(false);
    let condvar = Condvar::<Async>::new();
    let before = current_events().len();
    let guard = mutex.lock();
    let condvar_wait_line = line!() + 1;
    let mut wait = std::pin::pin!(condvar.wait_async(guard));
    assert!(poll_once(wait.as_mut()).is_pending());
    let notify_line = line!() + 1;
    condvar.notify_one();
    let Poll::Ready(guard) = poll_once(wait.as_mut()) else {
        panic!("notified condvar wait must reacquire mutex");
    };
    drop(guard);
    let events = current_events();
    let slice = &events[before..];
    assert_event_line(slice, EventKind::CondvarContention, condvar_wait_line);
    assert_event_line(slice, EventKind::CondvarNotify, notify_line);
    assert_event_line(slice, EventKind::CondvarAccess, condvar_wait_line);

    // Barrier
    let barrier = Barrier::<Async>::new(2);
    let before = current_events().len();
    let first_wait_line = line!() + 1;
    let mut first = std::pin::pin!(barrier.wait_async());
    assert!(poll_once(first.as_mut()).is_pending());
    let second_wait_line = line!() + 1;
    let mut second = std::pin::pin!(barrier.wait_async());
    assert!(poll_once(second.as_mut()).is_ready());
    assert!(poll_once(first.as_mut()).is_ready());
    let events = current_events();
    let slice = &events[before..];
    assert_event_line(slice, EventKind::BarrierContention, first_wait_line);
    assert_event_line(slice, EventKind::BarrierRelease, second_wait_line);
    let barrier_accesses: Vec<_> = slice.iter().filter(|e| e.kind == EventKind::BarrierAccess).collect();
    assert_eq!(barrier_accesses.len(), 2);
    assert_eq!(barrier_accesses[0].location.as_ref().unwrap().line(), second_wait_line);
    assert_eq!(barrier_accesses[1].location.as_ref().unwrap().line(), first_wait_line);

    // Notify
    let notify = Notify::new();
    let before = current_events().len();
    let notify_wait_line = line!() + 1;
    let mut wait = std::pin::pin!(notify.wait_async());
    assert!(poll_once(wait.as_mut()).is_pending());
    let notify_signal_line = line!() + 1;
    notify.notify_one();
    assert!(poll_once(wait.as_mut()).is_ready());
    let events = current_events();
    let slice = &events[before..];
    assert_event_line(slice, EventKind::NotifyContention, notify_wait_line);
    assert_event_line(slice, EventKind::NotifySignal, notify_signal_line);
    assert_event_line(slice, EventKind::NotifyAccess, notify_wait_line);

    // OnceLock & LazyLock
    let cell = OnceLock::<u32>::new();
    let before = current_events().len();
    let init_line = line!() + 1;
    assert_eq!(*cell.get_or_init(|| 99_u32), 99);
    let get_line = line!() + 1;
    assert_eq!(cell.get(), Some(&99));
    let events = current_events();
    let slice = &events[before..];
    assert_event_line(slice, EventKind::OnceInitialize, init_line);
    let once_accesses: Vec<_> = slice.iter().filter(|e| e.kind == EventKind::OnceAccess).collect();
    assert_eq!(once_accesses.len(), 2);
    assert_eq!(once_accesses[0].location.as_ref().unwrap().line(), init_line);
    assert_eq!(once_accesses[1].location.as_ref().unwrap().line(), get_line);

    let lazy = LazyLock::new(|| 7_u32);
    let before = current_events().len();
    let lazy_line = line!() + 1;
    assert_eq!(*lazy, 7);
    let events = current_events();
    let slice = &events[before..];
    assert_event_line(slice, EventKind::OnceInitialize, lazy_line);
    assert_event_line(slice, EventKind::OnceAccess, lazy_line);
}

#[test]
fn channels_record_caller_locations_for_sync_and_async_operations() {
    let _recording = RecordingGuard::start();

    // Bounded queue
    let (sender, receiver) = bounded::<u32>(1);
    let before = current_events().len();
    let send_line = line!() + 1;
    sender.try_send(10).unwrap();
    let send_async_line = line!() + 1;
    let mut send_fut = std::pin::pin!(sender.send_async(20));
    assert!(poll_once(send_fut.as_mut()).is_pending());
    let recv_line = line!() + 1;
    assert_eq!(receiver.try_recv().unwrap(), 10);
    assert!(poll_once(send_fut.as_mut()).is_ready());
    let recv_async_line = line!() + 1;
    let mut recv_fut = std::pin::pin!(receiver.recv_async());
    assert_eq!(poll_once(recv_fut.as_mut()), Poll::Ready(Ok(20)));
    let close_line = line!() + 1;
    assert!(sender.close());
    let events = current_events();
    let slice = &events[before..];
    let sends: Vec<_> = slice.iter().filter(|e| e.kind == EventKind::ChannelSend).collect();
    assert_eq!(sends.len(), 2);
    assert_eq!(sends[0].location.as_ref().unwrap().line(), send_line);
    assert_eq!(sends[1].location.as_ref().unwrap().line(), send_async_line);
    assert_event_line(slice, EventKind::ChannelSendContention, send_async_line);
    assert_event_line(slice, EventKind::ChannelHighWatermark, send_line);
    let recv_events: Vec<_> = slice.iter().filter(|e| e.kind == EventKind::ChannelReceive).collect();
    assert_eq!(recv_events.len(), 2);
    assert_eq!(recv_events[0].location.as_ref().unwrap().line(), recv_line);
    assert_eq!(recv_events[1].location.as_ref().unwrap().line(), recv_async_line);
    assert_event_line(slice, EventKind::ChannelClose, close_line);

    // Oneshot
    let (tx, mut rx) = oneshot::<u32>();
    let before = current_events().len();
    let oneshot_contended_line = line!() + 1;
    assert!(rx.try_recv().unwrap_err().is_empty());
    let oneshot_send_line = line!() + 1;
    tx.send(42).unwrap();
    let oneshot_recv_line = line!() + 1;
    assert_eq!(rx.recv().unwrap(), 42);
    let events = current_events();
    let slice = &events[before..];
    assert_event_line(slice, EventKind::ChannelReceiveContention, oneshot_contended_line);
    assert_event_line(slice, EventKind::ChannelSend, oneshot_send_line);
    assert_event_line(slice, EventKind::ChannelReceive, oneshot_recv_line);
    assert_event_line(slice, EventKind::ChannelClose, oneshot_recv_line);

    // Oneshot (direct Future::poll repolled from a different call site)
    let (tx, mut rx) = oneshot::<u32>();
    let before = current_events().len();
    let mut context = Context::from_waker(Waker::noop());
    let oneshot_first_poll_line = line!() + 1;
    assert!(Pin::new(&mut rx).poll(&mut context).is_pending());
    let oneshot_async_send_line = line!() + 1;
    tx.send(99).unwrap();
    assert_eq!(poll_once(Pin::new(&mut rx)), Poll::Ready(Ok(99)));
    let events = current_events();
    let slice = &events[before..];
    assert_event_line(slice, EventKind::ChannelReceiveContention, oneshot_first_poll_line);
    assert_event_line(slice, EventKind::ChannelSend, oneshot_async_send_line);
    assert_event_line(slice, EventKind::ChannelReceive, oneshot_first_poll_line);
    assert_event_line(slice, EventKind::ChannelClose, oneshot_first_poll_line);

    // Watch
    let (wtx, wrx) = watch(1_u32);
    let before = current_events().len();
    let changed_async_line = line!() + 1;
    let mut changed = std::pin::pin!(wrx.changed_async());
    assert!(poll_once(changed.as_mut()).is_pending());
    let watch_send_line = line!() + 1;
    wtx.send(2).unwrap();
    assert_eq!(poll_once(changed.as_mut()), Poll::Ready(Ok(())));
    let borrow_line = line!() + 1;
    assert_eq!(*wrx.borrow(), 2);
    let events = current_events();
    let slice = &events[before..];
    assert_event_line(slice, EventKind::ChannelReceiveContention, changed_async_line);
    assert_event_line(slice, EventKind::ChannelSend, watch_send_line);
    let watch_receives: Vec<_> = slice.iter().filter(|e| e.kind == EventKind::ChannelReceive).collect();
    assert_eq!(watch_receives.len(), 2);
    assert_eq!(watch_receives[0].location.as_ref().unwrap().line(), changed_async_line);
    assert_eq!(watch_receives[1].location.as_ref().unwrap().line(), borrow_line);

    let before_drop_close = current_events().len();
    let (drop_wtx, drop_wrx) = watch(1_u32);
    drop(drop_wtx);
    drop(drop_wrx);
    let (drop_tx, drop_rx) = bounded::<u32>(1);
    drop(drop_tx);
    drop(drop_rx);
    let (os_tx, os_rx) = oneshot::<u32>();
    drop(os_tx);
    drop(os_rx);
    let drop_events = current_events();
    let drop_closes: Vec<_> = drop_events[before_drop_close..]
        .iter()
        .filter(|e| e.kind == EventKind::ChannelClose)
        .collect();
    assert_eq!(drop_closes.len(), 6);
    assert!(drop_closes.iter().all(|e| e.location.is_none()));
}

#[test]
fn arc_operations_record_caller_locations() {
    let _recording = RecordingGuard::start();

    let before = current_events().len();
    let create_line = line!() + 1;
    let arc = Arc::new(123_u32);
    let clone_line = line!() + 1;
    let cloned = Arc::clone(&arc);
    let deref_line = line!() + 1;
    assert_eq!(*cloned, 123);
    let mut per_thread = Arc::<u32, PerThread>::new_with(|| 456);
    let (source, destination) = Relocator::between_threads().relocate(&mut ());
    let relocate_line = line!() + 1;
    ThreadAware::relocate(&mut per_thread, source.as_ref(), &destination);
    drop(per_thread);
    drop(cloned);
    drop(arc);

    let events = current_events();
    let slice = &events[before..];
    let creates: Vec<_> = slice.iter().filter(|e| e.kind == EventKind::ArcCreate).collect();
    assert_eq!(creates.len(), 2);
    assert_eq!(creates[0].location.as_ref().unwrap().line(), create_line);
    assert_event_line(slice, EventKind::ArcClone, clone_line);
    assert_event_line(slice, EventKind::ArcDeref, deref_line);
    assert_event_line(slice, EventKind::ArcRelocate, relocate_line);
    let drops: Vec<_> = slice.iter().filter(|e| e.kind == EventKind::ArcDrop).collect();
    assert_eq!(drops.len(), 2);
    assert!(drops.iter().all(|e| e.location.is_none()));

    let before_condvar = current_events().len();
    let mutex = Mutex::<_, Sync>::new(1_u32);
    let guard = mutex.lock();
    let condvar = Condvar::<Sync>::new();
    let timeout_line = line!() + 1;
    let (_guard, _) = condvar.wait_timeout(guard, Duration::ZERO);
    let events = current_events();
    let slice = &events[before_condvar..];
    assert_event_line(slice, EventKind::CondvarContention, timeout_line);
}

#[test]
fn async_wait_combinators_and_arc_constructors_track_caller_locations() {
    let _recording = RecordingGuard::start();

    let before = current_events().len();
    let from_line = line!() + 1;
    let arc = Arc::from(7_u32);
    drop(arc);
    let default_line = line!() + 1;
    let default_arc: Arc<u32> = Arc::default();
    drop(default_arc);
    let cyclic_line = line!() + 1;
    let cyclic = Arc::new_cyclic(|_| 9_u32);
    drop(cyclic);
    let uninit_line = line!() + 1;
    let uninit = Arc::<std::mem::MaybeUninit<u32>>::new_uninit();
    drop(uninit);
    let zeroed_line = line!() + 1;
    let zeroed = Arc::<std::mem::MaybeUninit<u32>>::new_zeroed();
    drop(zeroed);
    let mutex = Mutex::<_, Async>::new(false);
    let condvar = Condvar::<Async>::new();
    let guard = mutex.lock();
    let wait_while_line = line!() + 1;
    let mut wait_while = std::pin::pin!(condvar.wait_while_async(guard, |ready| !*ready));
    assert!(poll_once(wait_while.as_mut()).is_pending());
    *mutex.lock() = true;
    condvar.notify_one();
    let Poll::Ready(guard) = poll_once(wait_while.as_mut()) else {
        panic!("wait_while_async must complete once condition clears");
    };
    drop(guard);

    let (wtx, wrx) = watch(0_u32);
    let wait_for_line = line!() + 1;
    let mut wait_for = std::pin::pin!(wrx.wait_for_async(|value| *value == 5));
    assert!(poll_once(wait_for.as_mut()).is_pending());
    wtx.send(5).unwrap();
    let Poll::Ready(Ok(value)) = poll_once(wait_for.as_mut()) else {
        panic!("wait_for_async must resolve once predicate matches");
    };
    assert_eq!(*value, 5);
    drop(value);

    let events = current_events();
    let slice = &events[before..];
    let creates: Vec<_> = slice.iter().filter(|e| e.kind == EventKind::ArcCreate).collect();
    assert_eq!(creates.len(), 5);
    assert_eq!(creates[0].location.as_ref().unwrap().line(), from_line);
    assert_eq!(creates[1].location.as_ref().unwrap().line(), default_line);
    assert_eq!(creates[2].location.as_ref().unwrap().line(), cyclic_line);
    assert_eq!(creates[3].location.as_ref().unwrap().line(), uninit_line);
    assert_eq!(creates[4].location.as_ref().unwrap().line(), zeroed_line);
    assert_event_line(slice, EventKind::CondvarContention, wait_while_line);
    assert_event_line(slice, EventKind::CondvarAccess, wait_while_line);
    assert_event_line(slice, EventKind::ChannelReceiveContention, wait_for_line);
    assert_event_line(slice, EventKind::ChannelReceive, wait_for_line);
}

#[test]
fn semaphore_operations_record_caller_locations() {
    let _recording = RecordingGuard::start();

    let semaphore = Arc::new(Semaphore::<Sync>::new(1));
    let before = current_events().len();
    let acquire_line = line!() + 1;
    let permit = semaphore.acquire();
    let try_line = line!() + 1;
    assert!(semaphore.try_acquire().is_none());
    let try_owned_line = line!() + 1;
    assert!(Semaphore::try_acquire_owned(&semaphore).is_none());
    drop(permit);
    let acquire_owned_line = line!() + 1;
    let owned = Semaphore::acquire_owned(&semaphore);
    drop(owned);
    let add_line = line!() + 1;
    semaphore.add_permits(2);

    let events = current_events();
    let slice = &events[before..];
    let accesses: Vec<_> = slice.iter().filter(|e| e.kind == EventKind::SemaphoreAccess).collect();
    assert_eq!(accesses.len(), 2);
    assert_eq!(accesses[0].location.as_ref().unwrap().line(), acquire_line);
    assert_eq!(accesses[1].location.as_ref().unwrap().line(), acquire_owned_line);
    let contentions: Vec<_> = slice.iter().filter(|e| e.kind == EventKind::SemaphoreContention).collect();
    assert_eq!(contentions.len(), 2);
    assert_eq!(contentions[0].location.as_ref().unwrap().line(), try_line);
    assert_eq!(contentions[1].location.as_ref().unwrap().line(), try_owned_line);
    // A dropped permit cannot name the code that released it. Added permits name their caller.
    let releases: Vec<_> = slice.iter().filter(|e| e.kind == EventKind::SemaphoreRelease).collect();
    assert_eq!(releases.len(), 3);
    assert!(releases[..2].iter().all(|e| e.location.is_none()));
    assert_eq!(releases[2].location.as_ref().unwrap().line(), add_line);

    // The events of a waiting acquisition name the call that created its future.
    let semaphore = Arc::new(Semaphore::<Async>::new(1));
    let held = semaphore.try_acquire().unwrap();
    let before = current_events().len();
    let acquire_async_line = line!() + 1;
    let mut acquiring = std::pin::pin!(semaphore.acquire_async());
    assert!(poll_once(acquiring.as_mut()).is_pending());
    drop(held);
    let Poll::Ready(permit) = poll_once(acquiring.as_mut()) else {
        panic!("a returned permit must complete the waiting acquisition");
    };
    drop(permit);
    let acquire_owned_async_line = line!() + 1;
    let mut owned = std::pin::pin!(Semaphore::acquire_owned_async(&semaphore));
    let Poll::Ready(permit) = poll_once(owned.as_mut()) else {
        panic!("a free permit must complete the acquisition at once");
    };
    drop(permit);

    let events = current_events();
    let slice = &events[before..];
    assert_event_line(slice, EventKind::SemaphoreContention, acquire_async_line);
    let accesses: Vec<_> = slice.iter().filter(|e| e.kind == EventKind::SemaphoreAccess).collect();
    assert_eq!(accesses.len(), 2);
    assert_eq!(accesses[0].location.as_ref().unwrap().line(), acquire_async_line);
    assert_eq!(accesses[1].location.as_ref().unwrap().line(), acquire_owned_async_line);
}

#[test]
fn atomic_waker_operations_record_caller_locations() {
    let _recording = RecordingGuard::start();

    let slot = AtomicWaker::new();
    let before = current_events().len();
    let register_line = line!() + 1;
    slot.register(Waker::noop());
    let wake_line = line!() + 1;
    slot.wake();
    let second_register_line = line!() + 1;
    slot.register(Waker::noop());
    let take_line = line!() + 1;
    assert!(slot.take().is_some());

    let events = current_events();
    let slice = &events[before..];
    let registrations: Vec<_> = slice.iter().filter(|e| e.kind == EventKind::WakerRegister).collect();
    assert_eq!(registrations.len(), 2);
    assert_eq!(registrations[0].location.as_ref().unwrap().line(), register_line);
    assert_eq!(registrations[1].location.as_ref().unwrap().line(), second_register_line);
    assert_event_line(slice, EventKind::WakerWake, wake_line);
    assert_event_line(slice, EventKind::WakerTake, take_line);
}

#[test]
fn async_once_lock_operations_record_caller_locations() {
    let _recording = RecordingGuard::start();

    let cell = OnceLock::<u32, Async>::new();
    let gate = std::cell::Cell::new(false);
    let pending_initializer = || std::future::poll_fn(|_| if gate.get() { Poll::Ready(7) } else { Poll::Pending });
    let ready_initializer = || std::future::ready(Ok::<u32, ()>(9));
    let before = current_events().len();
    let first_line = line!() + 1;
    let mut first = std::pin::pin!(cell.get_or_init_async(pending_initializer));
    assert!(poll_once(first.as_mut()).is_pending());
    let second_line = line!() + 1;
    let mut second = std::pin::pin!(cell.get_or_try_init_async(ready_initializer));
    assert!(poll_once(second.as_mut()).is_pending());
    gate.set(true);
    assert_eq!(poll_once(first.as_mut()), Poll::Ready(&7));
    assert_eq!(poll_once(second.as_mut()), Poll::Ready(Ok(&7)));

    let events = current_events();
    let slice = &events[before..];
    assert_event_line(slice, EventKind::OnceInitialize, first_line);
    assert_event_line(slice, EventKind::OnceContention, second_line);
    let accesses: Vec<_> = slice.iter().filter(|e| e.kind == EventKind::OnceAccess).collect();
    assert_eq!(accesses.len(), 2);
    assert_eq!(accesses[0].location.as_ref().unwrap().line(), first_line);
    assert_eq!(accesses[1].location.as_ref().unwrap().line(), second_line);

    // A blocking initialization of an async cell names its caller too.
    let cell = OnceLock::<u32, Async>::new();
    let before = current_events().len();
    let blocking_line = line!() + 1;
    assert_eq!(*cell.get_or_init(|| 5), 5);
    let events = current_events();
    let slice = &events[before..];
    assert_event_line(slice, EventKind::OnceInitialize, blocking_line);
    assert_event_line(slice, EventKind::OnceAccess, blocking_line);
}

#[test]
fn queue_polls_record_caller_locations() {
    let _recording = RecordingGuard::start();

    let (sender, mut receiver) = bounded::<u32>(1);
    let mut context = Context::from_waker(Waker::noop());
    let before = current_events().len();
    let pending_line = line!() + 1;
    assert!(receiver.poll_recv(&mut context).is_pending());
    sender.try_send(3).unwrap();
    let ready_line = line!() + 1;
    assert_eq!(receiver.poll_recv(&mut context), Poll::Ready(Ok(3)));

    let events = current_events();
    let slice = &events[before..];
    assert_event_line(slice, EventKind::ChannelReceiveContention, pending_line);
    assert_event_line(slice, EventKind::ChannelReceive, ready_line);
}

#[cfg(all(feature = "futures-sink", feature = "futures-stream"))]
#[test]
fn queue_streams_and_sinks_record_the_locations_of_their_calls() {
    use futures_core::Stream;
    use futures_sink::Sink;

    let _recording = RecordingGuard::start();

    let (mut sender, mut receiver) = bounded::<u32>(1);
    let mut context = Context::from_waker(Waker::noop());
    let before = current_events().len();
    let next_pending_line = line!() + 1;
    assert!(Pin::new(&mut receiver).poll_next(&mut context).is_pending());
    assert!(Pin::new(&mut sender).poll_ready(&mut context).is_ready());
    let start_line = line!() + 1;
    Pin::new(&mut sender).start_send(5).unwrap();
    let mut unreserved = sender.clone();
    let rejected_line = line!() + 1;
    assert!(Pin::new(&mut unreserved).start_send(6).unwrap_err().is_full());
    let next_ready_line = line!() + 1;
    assert_eq!(Pin::new(&mut receiver).poll_next(&mut context), Poll::Ready(Some(5)));

    let events = current_events();
    let slice = &events[before..];
    assert_event_line(slice, EventKind::ChannelReceiveContention, next_pending_line);
    assert_event_line(slice, EventKind::ChannelSend, start_line);
    assert_event_line(slice, EventKind::ChannelSendContention, rejected_line);
    assert_event_line(slice, EventKind::ChannelReceive, next_ready_line);
}
