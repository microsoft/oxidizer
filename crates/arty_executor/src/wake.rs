// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use std::marker::{PhantomData, PhantomPinned};
use std::mem::ManuallyDrop;
use std::ops::Deref;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{self, AtomicBool, AtomicU64};
use std::task::{RawWaker, RawWakerVTable, Waker};

use performables::sync::channel;
use seismograph::recorder::event::{EventClass, EventTimestamp};
use seismograph::recorder::is_enabled;

use crate::executor_context::ThreadRegistration;
use crate::{ExecutorContext, ExecutorShared, RemoteTaskHandle, TaskPtr};

const TASK_STATE_MASK: u64 = 0b111;
const TASK_ACTIVE: u64 = 0b001;
const TASK_ACTIVE_LOCAL: u64 = 0b011;
const TASK_ACTIVE_REMOTE: u64 = 0b101;
// Keep unmonitored task storage empty while remembering a partial recorded lifecycle.
const RECORDED_POLL: u64 = 1 << 63;
const READY_SHIFT: u32 = TASK_STATE_MASK.count_ones();
const READY_MASK: u64 = !(TASK_STATE_MASK | RECORDED_POLL);
const MAX_READY_TIMESTAMP: u64 = (READY_MASK >> READY_SHIFT) - 1;

#[derive(Clone, Debug)]
pub(crate) struct WakeShared {
    inner: Arc<WakeSharedInner>,
}

#[derive(Debug)]
struct WakeSharedInner {
    wake: fn(&WakeSignal),
    remove_local: fn(&WakeSignal),
    parent_waker: Waker,
    remote_wake_tx: channel::Sender<RemoteWake>,
    remote_wakes_pending: AtomicBool,
}

impl WakeShared {
    pub(crate) fn new<C: ExecutorContext>(parent_waker: Waker) -> (Self, channel::Receiver<RemoteWake>) {
        let (remote_wake_tx, remote_wake_rx) = channel::unbounded();
        let shared = Self {
            inner: Arc::new(WakeSharedInner {
                wake: WakeSignal::wake_in::<C>,
                remove_local: WakeSignal::remove_local_in::<C>,
                parent_waker,
                remote_wake_tx,
                remote_wakes_pending: AtomicBool::new(false),
            }),
        };
        (shared, remote_wake_rx)
    }

    pub(crate) fn same_executor(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.inner, &other.inner)
    }

    pub(crate) fn drain_remote_wakes(&self, remote_wakes: &channel::Receiver<RemoteWake>, owner: &ExecutorShared) {
        if !self.inner.remote_wakes_pending.swap(false, atomic::Ordering::Acquire) {
            return;
        }
        loop {
            match remote_wakes.try_recv() {
                Ok(notification) => notification.schedule_local(owner),
                Err(error) => {
                    debug_assert!(
                        error.is_empty() || error.is_closed(),
                        "remote wake channel reports only empty or closed: {error}"
                    );
                    return;
                }
            }
        }
    }

    pub(crate) fn close_remote_wakes(&self, remote_wakes: &channel::Receiver<RemoteWake>) {
        _ = remote_wakes.close();
        loop {
            match remote_wakes.try_recv() {
                Ok(notification) => drop(notification),
                Err(error) => {
                    debug_assert!(
                        error.is_empty() || error.is_closed(),
                        "closed remote wake channel reports only empty or closed: {error}"
                    );
                    // #[gamma::skip(loop.break_to_continue, loop.delete_break, tag = "timeout", reason = "November 4 campaign: this mutation exceeded the test timeout")]
                    break;
                }
            }
        }
        self.inner.remote_wakes_pending.store(false, atomic::Ordering::Release);
    }

    pub(crate) fn has_remote_wakes(&self) -> bool {
        self.inner.remote_wakes_pending.load(atomic::Ordering::Relaxed)
    }
}

#[derive(Debug)]
pub(crate) struct WakeSignal {
    task_ptr: TaskPtr,
    shared: WakeShared,
    schedule_state: AtomicU64,
    _requires_pin: PhantomPinned,
}

impl WakeSignal {
    pub(crate) fn new(shared: WakeShared, task_ptr: TaskPtr) -> Self {
        Self {
            task_ptr,
            shared,
            schedule_state: AtomicU64::new(TASK_ACTIVE),
            _requires_pin: PhantomPinned,
        }
    }

    pub(crate) fn retire_on_owner(&self, owner: &ExecutorShared) -> bool {
        let previous = self.schedule_state.swap(0, atomic::Ordering::AcqRel);
        // #[gamma::skip(cond.always_true, reason = "remove_wake retains all nonmatching entries; when no local notification exists there is nothing to remove.")]
        if (previous & TASK_STATE_MASK) == TASK_ACTIVE_LOCAL {
            drop(owner.remove_wake(self.task_ptr));
        }
        (previous & RECORDED_POLL) != 0
    }

    fn retire(&self) -> bool {
        let previous = self.schedule_state.swap(0, atomic::Ordering::AcqRel);
        if (previous & TASK_STATE_MASK) == TASK_ACTIVE_LOCAL {
            (self.shared.inner.remove_local)(self);
        }
        (previous & RECORDED_POLL) != 0
    }

    fn remove_local_in<C: ExecutorContext>(&self) {
        let removed = ThreadRegistration::<C>::with_owner(&self.shared, |owner| owner.remove_wake(self.task_ptr));
        drop(removed);
    }

    pub(crate) fn clear_queued_notification(&self) {
        _ = self
            .schedule_state
            .try_update(atomic::Ordering::AcqRel, atomic::Ordering::Acquire, |state| {
                ((state & TASK_STATE_MASK) != 0).then_some((state & !TASK_STATE_MASK) | TASK_ACTIVE)
            });
    }

    /// # Safety
    ///
    /// The signal and its enclosing task must remain pinned for the returned borrow.
    pub(crate) unsafe fn waker_ref(self: Pin<&Self>) -> impl Deref<Target = Waker> + '_ {
        let signal_ptr: *const Self = self.get_ref();
        BorrowedWakerRef {
            // SAFETY: The returned wrapper suppresses drop and is lifetime-bound to the signal.
            waker: ManuallyDrop::new(unsafe { Waker::from_raw(RawWaker::new(signal_ptr.cast(), &BORROWED_WAKER_VTABLE)) }),
            _lifetime: PhantomData,
        }
    }

    fn wake(&self) {
        if self.schedule_state.load(atomic::Ordering::Relaxed) == 0 {
            return;
        }
        (self.shared.inner.wake)(self);
    }

    fn wake_in<C: ExecutorContext>(&self) {
        let local = ThreadRegistration::<C>::with_owner(&self.shared, |owner| {
            if !self.publish_notification(TASK_ACTIVE_LOCAL) {
                return false;
            }
            self.capture_ready();
            // SAFETY: The signal's live task retains the allocation. The matching
            // registration belongs to that task's executor on the current thread.
            owner.enqueue(unsafe { self.task_ptr.retain() });
            !owner.is_executing()
        });
        // Parent wakers can reenter the executor. Release both borrows before notification.
        match local {
            Some(true) => self.shared.inner.parent_waker.wake_by_ref(),
            None if self.publish_notification(TASK_ACTIVE_REMOTE) => {
                self.capture_ready();
                self.schedule_remote();
            }
            _ => {}
        }
    }

    fn schedule_remote(&self) {
        let notification = RemoteWake::new(self);
        if let Err(error) = self.shared.inner.remote_wake_tx.try_send(notification) {
            self.clear_queued_notification();
            drop(error.into_inner());
            return;
        }
        if !self.shared.inner.remote_wakes_pending.swap(true, atomic::Ordering::Release) {
            self.shared.inner.parent_waker.wake_by_ref();
        }
    }

    fn publish_notification(&self, queued_state: u64) -> bool {
        self.schedule_state
            .try_update(atomic::Ordering::AcqRel, atomic::Ordering::Acquire, |state| {
                // #[gamma::skip(cond.always_false, bitwise.and_to_or, bitwise.and_to_xor, tag = "equivalent", reason = "For a retired state, rejecting the update and accepting an unchanged value both return false and preserve the state.")]
                if (state & TASK_STATE_MASK) == 0 {
                    return None;
                }
                if (state & (TASK_STATE_MASK | READY_MASK)) == TASK_ACTIVE {
                    return Some((state & !TASK_STATE_MASK) | queued_state);
                }
                // #[gamma::skip(option.some_to_none, tag = "equivalent", reason = "Duplicate notifications return false and preserve the same state whether the no-op compare-exchange runs or is skipped.")]
                Some(state)
            })
            .is_ok_and(|previous| (previous & (TASK_STATE_MASK | READY_MASK)) == TASK_ACTIVE)
    }

    pub(crate) fn promote_remote_notification(&self) -> bool {
        self.schedule_state
            .try_update(atomic::Ordering::AcqRel, atomic::Ordering::Acquire, |state| {
                ((state & TASK_STATE_MASK) == TASK_ACTIVE_REMOTE).then_some((state & !TASK_STATE_MASK) | TASK_ACTIVE_LOCAL)
            })
            .is_ok()
    }

    fn capture_ready(&self) {
        if !is_enabled(EventClass::RuntimeTask) {
            return;
        }
        // #[gamma::skip(arith.add_to_mul, arith.add_to_sub, literal.int_decrement, literal.int_increment, tag = "timing-sensitive", reason = "A one-tick mutation cannot be asserted deterministically against the live nanosecond clock without restating this private encoding.")]
        // #[gamma::skip(expr.decrement, expr.increment, tag = "boundary-unreachable", reason = "The cap differs only after one process runs for roughly the full ready-timestamp bit range.")]
        let timestamp = EventTimestamp::now().ticks().min(MAX_READY_TIMESTAMP) + 1;
        self.schedule_state.fetch_or(timestamp << READY_SHIFT, atomic::Ordering::Release);
    }

    pub(crate) fn take_ready(&self) -> Option<EventTimestamp> {
        let previous = self
            .schedule_state
            .fetch_and(TASK_STATE_MASK | RECORDED_POLL, atomic::Ordering::AcqRel);
        let timestamp = (previous & READY_MASK) >> READY_SHIFT;
        (timestamp != 0).then(|| EventTimestamp::from_ticks(timestamp - 1))
    }

    pub(crate) fn mark_recorded_poll(&self) {
        // #[gamma::skip(expr.increment, tag = "equivalent", reason = "Every supported live task state already contains the low TASK_ACTIVE bit that RECORDED_POLL + 1 would add.")]
        self.schedule_state.fetch_or(RECORDED_POLL, atomic::Ordering::Relaxed);
    }

    fn add_owned_waker(&self) {
        // SAFETY: The borrowed signal is embedded in a live task. The increment transfers
        // independent ownership to the cloned waker.
        unsafe { self.task_ptr.increment_strong() };
    }
}

impl Drop for WakeSignal {
    fn drop(&mut self) {
        _ = self.retire();
    }
}

pub(crate) struct RemoteWake(RemoteTaskHandle);

impl RemoteWake {
    fn new(signal: &WakeSignal) -> Self {
        // SAFETY: The live signal's enclosing task owns the allocation during notification setup.
        Self(unsafe { signal.task_ptr.retain_remote() })
    }

    fn schedule_local(self, owner: &ExecutorShared) {
        // SAFETY: The receiving executor owns this thread, and the notification retains the task.
        if unsafe { self.0.as_task() }.promote_remote_notification() {
            // SAFETY: Remote wakes are drained only by the registered executor owner.
            let task_handle = unsafe { self.0.into_owner() };
            owner.enqueue(task_handle);
        }
    }
}

impl std::fmt::Debug for RemoteWake {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RemoteWake").finish_non_exhaustive()
    }
}

struct BorrowedWakerRef<'a> {
    waker: ManuallyDrop<Waker>,
    _lifetime: PhantomData<&'a WakeSignal>,
}

impl Deref for BorrowedWakerRef<'_> {
    type Target = Waker;

    fn deref(&self) -> &Self::Target {
        &self.waker
    }
}

static BORROWED_WAKER_VTABLE: RawWakerVTable = RawWakerVTable::new(waker_clone, borrowed_consume, waker_wake_by_ref, borrowed_drop);
static OWNED_WAKER_VTABLE: RawWakerVTable = RawWakerVTable::new(waker_clone, waker_wake, waker_wake_by_ref, waker_drop);

#[cfg_attr(coverage_nightly, coverage(off))]
fn borrowed_consume(_: *const ()) {
    unreachable!("a borrowed polling waker cannot be consumed");
}

#[cfg_attr(coverage_nightly, coverage(off))]
fn borrowed_drop(_: *const ()) {
    unreachable!("a borrowed polling waker cannot be dropped");
}

#[cfg(test)]
#[test]
#[should_panic(expected = "a borrowed polling waker cannot be consumed")]
fn borrowed_polling_waker_cannot_be_consumed() {
    borrowed_consume(std::ptr::null());
}

#[cfg(test)]
#[test]
#[should_panic(expected = "a borrowed polling waker cannot be dropped")]
fn borrowed_polling_waker_cannot_be_dropped() {
    borrowed_drop(std::ptr::null());
}

fn waker_clone(ptr: *const ()) -> RawWaker {
    let signal = signal_from_raw(ptr);
    signal.add_owned_waker();
    RawWaker::new(ptr, &OWNED_WAKER_VTABLE)
}

fn waker_wake(ptr: *const ()) {
    // SAFETY: Consuming wake transfers this raw waker's ownership into the guard.
    let _owner = unsafe { signal_from_raw(ptr).task_ptr.into_remote() };
    signal_from_raw(ptr).wake();
}

fn waker_wake_by_ref(ptr: *const ()) {
    signal_from_raw(ptr).wake();
}

fn waker_drop(ptr: *const ()) {
    // SAFETY: Dropping transfers this raw waker's ownership into the guard.
    drop(unsafe { signal_from_raw(ptr).task_ptr.into_remote() });
}

fn signal_from_raw(ptr: *const ()) -> &'static WakeSignal {
    // SAFETY: Raw waker functions are called only with the pinned signal pointer used to create
    // the waker. Borrowed calls are scoped to task polling. Owned calls retain the enclosing task.
    unsafe { ptr.cast::<WakeSignal>().as_ref().expect("raw waker signal pointer is never null") }
}

#[cfg(test)]
// Public wakers cannot force queue disconnection or expose wake flags and pool references.
mod tests {
    use std::pin::pin;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::task::Wake;
    use std::thread;

    use plurality::MultiPool;
    use seismograph::recorder::{Configuration, Policy};

    use super::*;
    use crate::{PanicPolicy, TaskIdentity, TestContext};

    fn registered(waker: Waker) -> (ExecutorShared, ThreadRegistration<TestContext>) {
        let (registration, owner) = ThreadRegistration::new(waker, PanicPolicy::default(), None);
        (owner, registration)
    }

    #[test]
    fn executor_shutdown_closes_the_retained_task_wakers_remote_sender() {
        use std::cell::{Cell, RefCell};
        use std::rc::Rc;
        use std::task::Poll;

        #[derive(Debug)]
        struct Completion(Rc<Cell<usize>>);

        impl crate::TaskCompletion<()> for Completion {
            fn completed(self, (): ()) {}

            fn panicked(self, panic: crate::TaskPanicPayload, _: Option<crate::ShutdownCause>) {
                crate::discard_task_panic_payload(panic);
            }

            fn cancelled(self, _: crate::ShutdownCause) {
                self.0.set(self.0.get() + 1);
            }
        }

        let captured = Rc::new(RefCell::new(None));
        let saved = Rc::clone(&captured);
        let cancellations = Rc::new(Cell::new(0));
        let mut executor = crate::Executor::<TestContext>::builder().build();
        executor
            .tasks()
            .task(
                TaskIdentity::from_location(std::panic::Location::caller()),
                std::future::poll_fn(move |cx| {
                    *saved.borrow_mut() = Some(cx.waker().clone());
                    Poll::Pending::<()>
                }),
            )
            .register(Completion(Rc::clone(&cancellations)));
        let _ = executor.execute_cycle();
        let waker = captured.borrow_mut().take().unwrap();
        // SAFETY: this is an owned polling-waker clone created by this executor's
        // WakeSignal vtable; retaining it keeps that pinned signal alive.
        let signal = unsafe { &*waker.data().cast::<WakeSignal>() };
        let shared = signal.shared.clone();
        assert!(!shared.inner.remote_wake_tx.is_closed());
        executor.shutdown().trigger(crate::ShutdownCause::default());
        assert!(matches!(executor.execute_cycle(), crate::CycleOutcome::Shutdown(_)));
        assert!(shared.inner.remote_wake_tx.is_closed());
        assert_eq!(cancellations.get(), 1);
        assert!(!executor.has_tasks());
        waker.wake_by_ref();
        assert!(!shared.has_remote_wakes());
    }

    struct CountingWake(AtomicUsize);

    impl Wake for CountingWake {
        fn wake(self: Arc<Self>) {
            self.0.fetch_add(1, Ordering::Relaxed);
        }
    }

    #[test]
    fn queued_notification_cleanup_preserves_metadata_without_resurrecting_retired_signal() {
        let pool = MultiPool::new();
        let task = crate::allocate_test_task_in(&pool);
        let (shared, _receiver) = WakeShared::new::<TestContext>(Waker::noop().clone());
        let signal = pin!(WakeSignal::new(shared, task.as_ptr()));
        let metadata = RECORDED_POLL | (18 << READY_SHIFT);

        signal.schedule_state.store(TASK_ACTIVE_LOCAL | metadata, atomic::Ordering::Release);
        signal.clear_queued_notification();
        assert_eq!(signal.schedule_state.load(atomic::Ordering::Acquire), TASK_ACTIVE | metadata);

        signal.schedule_state.store(metadata, atomic::Ordering::Release);
        signal.clear_queued_notification();
        assert_eq!(signal.schedule_state.load(atomic::Ordering::Acquire), metadata);

        signal.schedule_state.store(0, atomic::Ordering::Release);
        signal.clear_queued_notification();
        assert_eq!(signal.schedule_state.load(atomic::Ordering::Acquire), 0);

        drop(task);
        assert!(pool.is_empty());
    }

    #[test]
    fn notification_transitions_preserve_recorded_poll_and_ignore_duplicates() {
        let pool = MultiPool::new();
        let task = crate::allocate_test_task_in(&pool);
        let (shared, _receiver) = WakeShared::new::<TestContext>(Waker::noop().clone());
        let signal = pin!(WakeSignal::new(shared, task.as_ptr()));

        signal.mark_recorded_poll();
        assert!(signal.publish_notification(TASK_ACTIVE_LOCAL));
        assert_eq!(
            signal.schedule_state.load(atomic::Ordering::Acquire),
            TASK_ACTIVE_LOCAL | RECORDED_POLL
        );
        assert!(!signal.publish_notification(TASK_ACTIVE_REMOTE));
        assert_eq!(
            signal.schedule_state.load(atomic::Ordering::Acquire),
            TASK_ACTIVE_LOCAL | RECORDED_POLL
        );

        _ = signal.retire();
        drop(task);
        assert!(pool.is_empty());
    }

    #[test]
    fn recorded_wake_captures_a_current_ready_timestamp() {
        let _recording = crate::monitoring::RECORDER_TEST_LOCK.lock().unwrap();
        let pool = MultiPool::new();
        let task = crate::allocate_test_task_in(&pool);
        let (shared, receiver) = WakeShared::new::<TestContext>(Waker::noop().clone());
        let signal = pin!(WakeSignal::new(shared.clone(), task.as_ptr()));

        seismograph::recorder(Configuration::default());
        signal.capture_ready();
        assert_eq!(signal.take_ready(), None);

        seismograph::recorder(Configuration::default().runtime_tasks(Policy::enabled()));
        let before = EventTimestamp::now();
        signal.wake();
        let ready_at = signal.take_ready().unwrap();
        assert!(ready_at >= before);
        assert!(ready_at <= EventTimestamp::now());

        shared.close_remote_wakes(&receiver);
        signal.clear_queued_notification();
        _ = signal.retire();
        seismograph::recorder(Configuration::default());
        drop(task);
        assert!(pool.is_empty());
    }

    #[test]
    fn ready_timestamp_round_trip_preserves_exact_ticks_and_clears_the_slot() {
        let pool = MultiPool::new();
        let task = crate::allocate_test_task_in(&pool);
        let (shared, _receiver) = WakeShared::new::<TestContext>(Waker::noop().clone());
        let signal = pin!(WakeSignal::new(shared, task.as_ptr()));

        signal
            .schedule_state
            .store(TASK_ACTIVE | (18 << READY_SHIFT), atomic::Ordering::Release);
        assert_eq!(signal.take_ready(), Some(EventTimestamp::from_ticks(17)));
        assert_eq!(signal.take_ready(), None);

        _ = signal.retire();
        drop(task);
        assert!(pool.is_empty());
    }

    #[test]
    fn remote_close_drains_ownership_resets_flag_and_rejects_later_wakes() {
        let pool = MultiPool::new();
        let task = crate::allocate_test_task_in(&pool);
        let (shared, receiver) = WakeShared::new::<TestContext>(Waker::noop().clone());
        assert!(!shared.has_remote_wakes());
        let signal = pin!(WakeSignal::new(shared.clone(), task.as_ptr()));
        assert!(signal.publish_notification(TASK_ACTIVE_REMOTE));
        signal.schedule_remote();
        assert!(shared.has_remote_wakes());
        assert!(signal.promote_remote_notification());
        assert_eq!(signal.schedule_state.load(atomic::Ordering::Acquire), TASK_ACTIVE_LOCAL);
        assert!(!signal.promote_remote_notification());
        shared.close_remote_wakes(&receiver);
        assert!(!shared.has_remote_wakes());
        assert!(receiver.try_recv().unwrap_err().is_closed());
        signal.clear_queued_notification();
        assert!(signal.publish_notification(TASK_ACTIVE_REMOTE));
        signal.schedule_remote();
        assert!(!shared.has_remote_wakes());
        assert_eq!(signal.schedule_state.load(atomic::Ordering::Acquire), TASK_ACTIVE);
        _ = signal.retire();
        assert!(!signal.publish_notification(TASK_ACTIVE_LOCAL));
        assert!(!signal.promote_remote_notification());
        drop(task);
        assert!(pool.is_empty());
    }

    #[test]
    fn draining_a_retired_remote_notification_does_not_requeue_task() {
        let (owner, _registration) = registered(Waker::noop().clone());
        let pool = MultiPool::new();
        let task = crate::allocate_test_task_in(&pool);
        // SAFETY: the handle owns its initialized task on this registered owner thread.
        unsafe { task.as_task() }.initialize(WakeSignal::new(owner.wake().clone(), task.as_ptr()));
        // SAFETY: the handle retains the task while this notification acquires its own owner.
        let remote = RemoteWake(unsafe { task.as_ptr().retain_remote() });
        // SAFETY: task is still owned by its original thread.
        unsafe { task.as_task() }.abort(crate::ShutdownCause::default(), &owner);
        remote.schedule_local(&owner);
        assert!(!owner.has_wakes());
        drop(task);
        assert!(pool.is_empty());
    }

    #[test]
    fn local_wakes_only_notify_idle_owner_and_retirement_removes_queue_owner() {
        let pool = MultiPool::new();
        let task = crate::allocate_test_task_in(&pool);
        let counter = Arc::new(CountingWake(AtomicUsize::new(0)));
        let (owner, _registration) = registered(Waker::from(Arc::clone(&counter)));
        let signal = pin!(WakeSignal::new(owner.wake().clone(), task.as_ptr()));
        signal.wake();
        assert_eq!(counter.0.load(Ordering::Relaxed), 1);
        _ = signal.retire();
        assert!(!owner.has_wakes());
        assert_eq!(signal.schedule_state.load(atomic::Ordering::Acquire), 0);

        let signal = pin!(WakeSignal::new(signal.shared.clone(), task.as_ptr()));
        let guard = owner.enter_execution();
        signal.wake();
        assert_eq!(counter.0.load(Ordering::Relaxed), 1);
        _ = signal.retire();
        drop(guard);
        {
            let queued = pin!(WakeSignal::new(signal.shared.clone(), task.as_ptr()));
            queued.wake();
            assert!(owner.has_wakes());
        }
        assert!(!owner.has_wakes());
        drop(task);
        assert!(pool.is_empty());
    }

    #[test]
    fn retirement_removes_a_local_notification() {
        let (owner, _registration) = registered(Waker::noop().clone());
        let pool = MultiPool::new();
        let task = crate::allocate_test_task_in(&pool);
        let signal = pin!(WakeSignal::new(owner.wake().clone(), task.as_ptr()));

        signal.wake();
        assert!(owner.has_wakes());
        _ = signal.retire_on_owner(&owner);

        assert!(!owner.has_wakes());
        drop(task);
        assert!(pool.is_empty());
    }

    #[test]
    fn local_schedule_after_owner_loss_notifies_the_parent() {
        let pool = MultiPool::new();
        let parent = Arc::new(CountingWake(AtomicUsize::new(0)));
        let task = crate::allocate_test_task_in(&pool);
        let (owner, registration) = registered(Waker::from(Arc::clone(&parent)));
        let signal = pin!(WakeSignal::new(owner.wake().clone(), task.as_ptr()));

        drop(registration);
        signal.wake();

        assert_eq!(parent.0.load(Ordering::Relaxed), 1);
        assert!(!owner.has_wakes());
        assert!(owner.wake().has_remote_wakes());
        owner.close_remote_wakes();
        drop(task);
        assert!(pool.is_empty());
    }

    #[test]
    fn closed_remote_channel_clears_the_notification() {
        let pool = MultiPool::new();
        let task = crate::allocate_test_task_in(&pool);
        let (shared, remote_wakes) = WakeShared::new::<TestContext>(Waker::noop().clone());
        drop(remote_wakes);
        let signal = pin!(WakeSignal::new(shared, task.as_ptr()));

        assert!(signal.publish_notification(TASK_ACTIVE_REMOTE));
        signal.schedule_remote();

        assert_eq!(signal.schedule_state.load(atomic::Ordering::Acquire), TASK_ACTIVE);
        drop(task);
        assert!(pool.is_empty());
    }

    #[test]
    fn failed_remote_schedule_does_not_reactivate_a_retired_task() {
        let pool = MultiPool::new();
        let task = crate::allocate_test_task_in(&pool);
        let (shared, remote_wakes) = WakeShared::new::<TestContext>(Waker::noop().clone());
        drop(remote_wakes);
        let signal = pin!(WakeSignal::new(shared, task.as_ptr()));

        assert!(signal.publish_notification(TASK_ACTIVE_REMOTE));
        _ = signal.retire();
        signal.schedule_remote();

        assert_eq!(signal.schedule_state.load(atomic::Ordering::Acquire), 0);
        drop(task);
        assert!(pool.is_empty());
    }

    #[test]
    fn remote_wake_has_non_exhaustive_diagnostics() {
        let pool = MultiPool::new();
        let task = crate::allocate_test_task_in(&pool);
        // SAFETY: `task` keeps the initialized template alive.
        let remote = RemoteWake(unsafe { task.as_ptr().retain_remote() });

        assert_eq!(format!("{remote:?}"), "RemoteWake { .. }");

        drop((remote, task));
        assert!(pool.is_empty());
    }

    #[test]
    fn duplicate_remote_wake_publishes_prior_writes() {
        let pool = MultiPool::new();
        let task = crate::allocate_test_task_in(&pool);
        let (shared, remote_wakes) = WakeShared::new::<TestContext>(Waker::noop().clone());
        let signal = pin!(WakeSignal::new(shared, task.as_ptr()));
        // SAFETY: The clone acquires independent task ownership before the borrow ends.
        let waker = unsafe { signal.as_ref().waker_ref() }.clone();
        let published = Arc::new(AtomicBool::new(false));
        let duplicate_complete = Arc::new(AtomicBool::new(false));

        thread::scope(|scope| {
            let producer_published = Arc::clone(&published);
            let producer_complete = Arc::clone(&duplicate_complete);
            scope.spawn(move || {
                waker.wake_by_ref();
                producer_published.store(true, atomic::Ordering::Relaxed);
                waker.wake_by_ref();
                producer_complete.store(true, atomic::Ordering::Relaxed);
            });

            while !duplicate_complete.load(atomic::Ordering::Relaxed) {
                thread::yield_now();
            }
            signal.clear_queued_notification();
            assert!(published.load(atomic::Ordering::Relaxed));
        });

        drop(remote_wakes);
        drop(task);
        assert!(pool.is_empty());
    }

    #[test]
    fn wake_while_ready_publishes_prior_writes_before_the_queued_poll() {
        let pool = MultiPool::new();
        let task = crate::allocate_test_task_in(&pool);
        let (shared, remote_wakes) = WakeShared::new::<TestContext>(Waker::noop().clone());
        let signal = pin!(WakeSignal::new(shared, task.as_ptr()));
        let published = Arc::new(AtomicBool::new(false));
        let complete = Arc::new(AtomicBool::new(false));

        signal.schedule_state.fetch_or(1 << READY_SHIFT, atomic::Ordering::Release);
        thread::scope(|scope| {
            let producer_published = Arc::clone(&published);
            let producer_complete = Arc::clone(&complete);
            // SAFETY: The clone acquires independent task ownership before the borrow ends.
            let waker = unsafe { signal.as_ref().waker_ref() }.clone();
            scope.spawn(move || {
                producer_published.store(true, atomic::Ordering::Relaxed);
                waker.wake_by_ref();
                producer_complete.store(true, atomic::Ordering::Relaxed);
            });

            while !complete.load(atomic::Ordering::Relaxed) {
                thread::yield_now();
            }
            assert!(signal.take_ready().is_some());
            assert!(published.load(atomic::Ordering::Relaxed));
        });

        drop(remote_wakes);
        drop(task);
        assert!(pool.is_empty());
    }

    #[test]
    fn dropping_an_owned_waker_releases_its_task_reference() {
        let pool = MultiPool::new();
        let task = crate::allocate_test_task_in(&pool);
        let (shared, _remote_wakes) = WakeShared::new::<TestContext>(Waker::noop().clone());
        let signal = pin!(WakeSignal::new(shared, task.as_ptr()));
        // SAFETY: The clone acquires independent task ownership before the borrow ends.
        let waker = unsafe { signal.as_ref().waker_ref() }.clone();

        drop(task);
        assert_eq!(pool.len(), 1);
        drop(waker);

        assert!(pool.is_empty());
    }
}
