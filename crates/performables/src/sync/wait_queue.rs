// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use std::pin::pin;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, OnceLock};
use std::task::{Context, Poll, Wake, Waker};
use std::thread::{Thread, current, park, park_timeout};
use std::time::{Duration, Instant};

use crate::sync::raw_mutex::{RawMutex as Mutex, RawMutexGuard};
use crate::sync::slot_list::SlotList;

#[derive(Debug)]
struct ThreadWaker(Thread);

impl Wake for ThreadWaker {
    fn wake(self: Arc<Self>) {
        self.0.unpark();
    }

    // #[gamma::skip(fn_value.unit, tag = "timeout", reason = "Without the unpark a parked thread never resumes; Gamma reports the hang as a timeout.")]
    fn wake_by_ref(self: &Arc<Self>) {
        // #[gamma::skip(stmt.delete_call, tag = "timeout", reason = "Without the unpark a parked thread never resumes; Gamma reports the hang as a timeout.")]
        self.0.unpark();
    }
}

thread_local! {
    // With one waker per thread, only the first blocking wait on a thread allocates a waker.
    // A stale clone retained by a primitive can only cause a spurious unpark,
    // which every blocking loop tolerates by polling again.
    static THREAD_WAKER: Waker = Waker::from(Arc::new(ThreadWaker(current())));
}

fn thread_waker() -> Waker {
    THREAD_WAKER
        .try_with(Waker::clone)
        .unwrap_or_else(|_| Waker::from(Arc::new(ThreadWaker(current()))))
}

pub(super) fn block_on<F: Future>(future: F) -> F::Output {
    let waker = thread_waker();
    let mut context = Context::from_waker(&waker);
    let mut future = pin!(future);
    #[cfg(test)]
    let deadline = test_deadline();
    #[cfg(not(test))]
    let deadline = None;
    loop {
        match future.as_mut().poll(&mut context) {
            Poll::Ready(output) => return output,
            // #[gamma::skip(call.replace_with_default, tag = "timeout", reason = "November 4 campaign: removing the pending-future park exceeded the test timeout.")]
            // #[gamma::skip(call_result.default, tag = "equivalent", reason = "The park still runs and returns unit, which is also its default result.")]
            Poll::Pending => park_current(deadline),
        }
    }
}

/// Spins, then yields, until `ready` returns `true` or a short time passes.
///
/// A blocking wait calls this before its first poll where another thread
/// often makes progress possible within a few microseconds. To park a thread
/// and wake it again costs far more. Returns whether `ready` returned `true`.
pub(super) fn wait_briefly_until(ready: impl Fn() -> bool) -> bool {
    // The spin steps double their pause hints: 1 + 2 + ... + 64 = 127 in
    // total. The channels of crossbeam and the standard library use the same
    // bounded backoff before they block.
    const SPIN_STEPS: u32 = 7;
    const YIELD_STEPS: u32 = 2;
    for step in 0..SPIN_STEPS {
        // #[gamma::skip(literal.int_increment, literal.int_decrement, range.exclusive_to_inclusive, shift.shl_to_shr, tag = "equivalent", reason = "The pause count only sets how long a step spins; the steps check the same state either way.")]
        for _ in 0..1_u32 << step {
            // #[gamma::skip(stmt.delete_call, tag = "equivalent", reason = "A pause hint only makes spinning cheaper for the processor; it changes no state.")]
            std::hint::spin_loop();
        }
        if ready() {
            return true;
        }
    }
    for _ in 0..YIELD_STEPS {
        // #[gamma::skip(stmt.delete_call, tag = "equivalent", reason = "Yielding only lets other threads run sooner; the step checks the same state either way.")]
        std::thread::yield_now();
        if ready() {
            return true;
        }
    }
    false
}

// #[gamma::skip(fn_value.unit, tag = "timeout", reason = "November 4 campaign: an empty parker made pending-future loops exceed the test timeout.")]
// #[gamma::skip(parameter.default_shadow, tag = "equivalent", reason = "The deadline only bounds the test watchdog; production ignores it and parks without a deadline.")]
#[inline]
fn park_current(deadline: Option<Instant>) {
    #[cfg(not(test))]
    let _ = deadline;
    #[cfg(test)]
    if crate::sync::effects::injected_park() {
        return;
    }
    #[cfg(test)]
    test_park(deadline);
    // #[gamma::skip(stmt.delete_call, reason = "The native parking adapter is replaced by the injected parker in deterministic tests; blocking-poll tests verify one park per pending result.")]
    #[cfg(not(test))]
    park();
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
fn test_deadline() -> Option<Instant> {
    if crate::sync::effects::park_is_injected() {
        return None;
    }
    (!testing_aids::is_mutation_testing()).then(|| Instant::now() + Duration::from_secs(if cfg!(miri) { 120 } else { 2 }))
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))] // Test watchdog; mutation runs deliberately park without a deadline.
fn test_park(deadline: Option<Instant>) {
    if let Some(deadline) = deadline {
        let remaining = deadline
            .checked_duration_since(Instant::now())
            .expect("test future must make progress before the deadline");
        park_timeout(remaining);
    } else {
        park();
    }
}

pub(super) fn block_on_timeout<F: Future>(future: F, timeout: Duration) -> Option<F::Output> {
    block_on_until(future, Timeout::new(timeout))
}

/// An elapsed-time budget that does not overflow when the duration exceeds Instant's range.
#[derive(Clone, Copy, Debug)]
pub(super) struct Timeout {
    started: Instant,
    duration: Duration,
}

impl Timeout {
    pub(super) fn new(duration: Duration) -> Self {
        Self {
            started: Instant::now(),
            duration,
        }
    }

    pub(super) fn elapsed(&self) -> Duration {
        self.started.elapsed()
    }

    pub(super) fn remaining_after(&self, elapsed: Duration) -> Option<Duration> {
        let remaining = self.duration.saturating_sub(elapsed);
        // Windows reserves u32::MAX milliseconds for infinity; keep every park finite.
        let maximum_park = Duration::from_millis(u64::from(u32::MAX - 1));
        (!remaining.is_zero()).then_some(remaining.min(maximum_park))
    }

    fn remaining(&self) -> Option<Duration> {
        self.remaining_after(self.elapsed())
    }
}

/// Keeps readiness probes inside the original finite budget; readiness wins at expiry.
pub(super) fn block_on_until<F: Future>(future: F, timeout: Timeout) -> Option<F::Output> {
    block_on_until_with(future, || timeout.remaining())
}

fn block_on_until_with<F: Future>(future: F, mut remaining: impl FnMut() -> Option<Duration>) -> Option<F::Output> {
    let waker = thread_waker();
    let mut context = Context::from_waker(&waker);
    let mut future = pin!(future);
    loop {
        match future.as_mut().poll(&mut context) {
            Poll::Ready(output) => return Some(output),
            Poll::Pending => {
                // #[gamma::skip(stmt.delete_call, tag = "timeout", reason = "November 4 campaign: this mutation exceeded the test timeout")]
                park_timeout(remaining()?);
            }
        }
    }
}

#[derive(Debug)]
pub(super) struct Waiter {
    active: AtomicBool,
    queued: AtomicBool,
    position: AtomicUsize,
    waker: Mutex<Option<Waker>>,
}

impl Waiter {
    #[cfg(test)]
    pub(super) fn new() -> Self {
        Self::from_waker(None)
    }

    fn from_waker(waker: Option<Waker>) -> Self {
        Self {
            active: AtomicBool::new(true),
            queued: AtomicBool::new(false),
            position: AtomicUsize::new(usize::MAX),
            waker: Mutex::new(waker),
        }
    }

    /// Returns the future's waiter after registering `waker` with it.
    ///
    /// A new waiter starts with its waker, so the first poll takes no waker lock.
    pub(super) fn registered(slot: &mut Option<Arc<Self>>, waker: &Waker) -> Arc<Self> {
        if let Some(waiter) = slot {
            waiter.register(waker);
            Arc::clone(waiter)
        } else {
            // Clone before publishing the waiter: a panicking clone leaves no registration.
            let waiter = Arc::new(Self::from_waker(Some(waker.clone())));
            Arc::clone(slot.insert(waiter))
        }
    }

    pub(super) fn register(&self, waker: &Waker) {
        // Comparing wakers runs no caller code, so it is safe under the lock.
        // A later poll from the same task then neither clones nor drops a waker.
        if self.waker.lock().as_ref().is_some_and(|stored| stored.will_wake(waker)) {
            return;
        }
        // Custom clone/drop hooks may re-enter the primitive being awaited.
        let replacement = waker.clone();
        let previous = self.waker.lock().replace(replacement);
        drop(previous);
    }

    pub(super) fn deactivate(&self) {
        self.active.store(false, Ordering::Release);
    }

    fn take_waker(&self) -> Option<Waker> {
        self.waker.lock().take()
    }
}

#[derive(Debug)]
pub(super) struct WaitQueue {
    state: OnceLock<Box<EagerWaitQueue>>,
    initialization: Mutex<()>,
}

impl WaitQueue {
    pub(super) const fn new() -> Self {
        Self {
            state: OnceLock::new(),
            initialization: Mutex::new(()),
        }
    }

    fn state(&self) -> &EagerWaitQueue {
        if let Some(state) = self.state.get() {
            return state;
        }
        // Empty notifications and first registration share this lock, so a
        // notification cannot miss publication while registration misses it.
        let _initialization = self.initialization.lock();
        self.state.get_or_init(|| Box::new(EagerWaitQueue::new()))
    }

    fn with_existing_state<R>(&self, operation: impl FnOnce(Option<&EagerWaitQueue>) -> R) -> R {
        if let Some(state) = self.state.get() {
            return operation(Some(state));
        }
        let initialization = self.initialization.lock();
        self.with_existing_state_after_initialization(initialization, operation)
    }

    fn with_existing_state_after_initialization<R>(
        &self,
        initialization: RawMutexGuard<'_, ()>,
        operation: impl FnOnce(Option<&EagerWaitQueue>) -> R,
    ) -> R {
        if let Some(state) = self.state.get() {
            drop(initialization);
            operation(Some(state))
        } else {
            // Keep an empty marked clear serialized with first publication.
            operation(None)
        }
    }

    pub(super) fn enqueue_if_needed(&self, waiter: &Arc<Waiter>, retry: impl FnOnce() -> bool) -> bool {
        self.state().enqueue_if_needed(waiter, retry)
    }

    pub(super) fn enqueue_if_needed_marked(
        &self,
        waiter: &Arc<Waiter>,
        mark_waiting: impl FnOnce(),
        retry: impl FnOnce() -> bool,
        clear_waiting: impl FnOnce(),
    ) -> bool {
        self.state().enqueue_if_needed_marked(waiter, mark_waiting, retry, clear_waiting)
    }

    pub(super) fn wake_one(&self) {
        // Conditions need the queue lock to order notification against the
        // generation recheck; the eager channel queue has a separate fast hint.
        self.wake_one_marked(|| {});
    }

    pub(super) fn wake_one_marked(&self, clear_waiting: impl FnOnce()) {
        #[cfg(test)]
        crate::sync::effects::record_wake_dispatch();
        self.with_existing_state(|state| {
            if let Some(state) = state {
                state.wake_one_marked(clear_waiting);
            } else {
                clear_waiting();
            }
        });
    }

    pub(super) fn cancel(&self, waiter: &Arc<Waiter>) -> bool {
        self.cancel_marked(waiter, || {})
    }

    // Out of line, so dropping a future after a ready poll stays small.
    #[inline(never)]
    pub(super) fn cancel_marked(&self, waiter: &Arc<Waiter>, clear_waiting: impl FnOnce()) -> bool {
        waiter.deactivate();
        let removed = self.with_existing_state(|state| {
            if let Some(state) = state {
                state.cancel_marked(waiter, clear_waiting)
            } else {
                clear_waiting();
                false
            }
        });
        drop(waiter.take_waker());
        removed
    }

    pub(super) fn wake_all(&self) {
        self.wake_all_marked(|| {});
    }

    pub(super) fn wake_all_marked(&self, clear_waiting: impl FnOnce()) {
        #[cfg(test)]
        crate::sync::effects::record_wake_dispatch();
        self.with_existing_state(|state| {
            if let Some(state) = state {
                state.wake_all_marked(clear_waiting);
            } else {
                clear_waiting();
            }
        });
    }
}

#[derive(Debug)]
pub(super) struct EagerWaitQueue {
    waiters: Mutex<SlotList<Arc<Waiter>>>,
}

impl EagerWaitQueue {
    pub(super) const fn new() -> Self {
        Self {
            waiters: Mutex::new(SlotList::new()),
        }
    }

    #[cfg(test)]
    pub(super) fn has_waiters(&self) -> bool {
        !self.waiters.lock().is_empty()
    }

    pub(super) fn enqueue_if_needed(&self, waiter: &Arc<Waiter>, retry: impl FnOnce() -> bool) -> bool {
        self.enqueue_if_needed_marked(waiter, || {}, retry, || {})
    }

    pub(super) fn enqueue_if_needed_marked(
        &self,
        waiter: &Arc<Waiter>,
        mark_waiting: impl FnOnce(),
        retry: impl FnOnce() -> bool,
        clear_waiting: impl FnOnce(),
    ) -> bool {
        let mut waiters = self.waiters.lock();
        mark_waiting();
        if retry() {
            waiter.deactivate();
            if waiter.queued.swap(false, Ordering::AcqRel) {
                let index = waiter.position.swap(usize::MAX, Ordering::Relaxed);
                waiters.remove_index_if(index, |queued| Arc::ptr_eq(queued, waiter));
            }
            let discarded = waiter.take_waker();
            if waiters.is_empty() {
                clear_waiting();
            }
            drop(waiters);
            drop(discarded);
            return true;
        }
        if !waiter.queued.swap(true, Ordering::AcqRel) {
            let key = waiters.push_back(Arc::clone(waiter));
            waiter.position.store(key.index(), Ordering::Relaxed);
        }
        false
    }

    pub(super) fn wake_one_marked(&self, clear_waiting: impl FnOnce()) {
        let waker = {
            let mut waiters = self.waiters.lock();
            let waker = loop {
                let Some(waiter) = waiters.pop_front() else {
                    // #[gamma::skip(loop.break_value_default, reason = "The inferred Option<Waker> default is already None.")]
                    break None;
                };
                waiter.queued.store(false, Ordering::Release);
                waiter.position.store(usize::MAX, Ordering::Relaxed);
                if waiter.active.load(Ordering::Acquire) {
                    break waiter.take_waker();
                }
            };
            if waiters.is_empty() {
                clear_waiting();
            }
            waker
        };
        if let Some(waker) = waker {
            waker.wake();
        }
    }

    pub(super) fn cancel_marked(&self, waiter: &Arc<Waiter>, clear_waiting: impl FnOnce()) -> bool {
        waiter.deactivate();
        let removed = {
            let mut waiters = self.waiters.lock();
            let index = waiter.position.swap(usize::MAX, Ordering::Relaxed);
            let removed = waiters.remove_index_if(index, |queued| Arc::ptr_eq(queued, waiter)).is_some();
            // #[gamma::skip(cond.always_true, reason = "An absent registration was never queued or was already popped or cancelled, each of which leaves queued=false.")]
            if removed {
                waiter.queued.store(false, Ordering::Release);
            }
            if waiters.is_empty() {
                clear_waiting();
            }
            removed
        };
        drop(waiter.take_waker());
        removed
    }

    pub(super) fn wake_all_marked(&self, clear_waiting: impl FnOnce()) {
        let wakers = {
            let mut waiters = self.waiters.lock();
            let mut wakers = WakeList::new();
            while let Some(waiter) = waiters.pop_front() {
                waiter.queued.store(false, Ordering::Release);
                waiter.position.store(usize::MAX, Ordering::Relaxed);
                if waiter.active.load(Ordering::Acquire)
                    && let Some(waker) = waiter.take_waker()
                {
                    wakers.push(waker, waiters.len());
                }
            }
            clear_waiting();
            wakers
        };
        wakers.wake();
    }
}

/// Wakers collected under a lock and woken after it is released.
///
/// The first waker is stored inline, so waking a single waiter does not allocate.
#[derive(Debug)]
pub(super) struct WakeList {
    first: Option<Waker>,
    rest: Vec<Waker>,
}

impl WakeList {
    pub(super) const fn new() -> Self {
        Self {
            first: None,
            rest: Vec::new(),
        }
    }

    /// Adds `waker`; `remaining` sizes the overflow storage on its first use.
    pub(super) fn push(&mut self, waker: Waker, remaining: usize) {
        if self.first.is_none() {
            self.first = Some(waker);
        } else {
            // #[gamma::skip(cond.always_true, tag = "equivalent", reason = "Once the first reservation holds every remaining waker, reserve_exact does nothing.")]
            if self.rest.capacity() == 0 {
                // #[gamma::skip(literal.int_increment, tag = "equivalent", reason = "Reserving one spare slot only wastes capacity; the list still allocates once.")]
                self.rest.reserve_exact(remaining + 1);
            }
            self.rest.push(waker);
        }
    }

    pub(super) fn wake(self) {
        if let Some(first) = self.first {
            first.wake();
        }
        for waker in self.rest {
            waker.wake();
        }
    }
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    #[test]
    fn blocking_poll_dispatches_exactly_one_injected_park_per_pending_result() {
        let parks = std::rc::Rc::new(std::cell::Cell::new(0));
        let observed = std::rc::Rc::clone(&parks);
        crate::sync::effects::with_park(
            move || observed.set(observed.get() + 1),
            || {
                let mut polls = 0;
                let output = super::block_on(std::future::poll_fn(|_| {
                    polls += 1;
                    if polls == 1 {
                        std::task::Poll::Pending
                    } else {
                        std::task::Poll::Ready(17)
                    }
                }));
                assert_eq!(output, 17);
                assert_eq!(polls, 2);
            },
        );
        assert_eq!(parks.get(), 1);
    }
    #[test]
    fn ready_recheck_of_one_waiter_preserves_the_other_waiters_wake_hint() {
        let queue = super::EagerWaitQueue::new();
        let first = Arc::new(Waiter::new());
        let ready = Arc::new(Waiter::new());
        let counter = Arc::new(WakeCounter::default());
        let waker = Waker::from(Arc::clone(&counter));
        first.register(&waker);
        ready.register(Waker::noop());
        assert!(!queue.enqueue_if_needed(&first, || false));
        assert!(!queue.enqueue_if_needed(&ready, || false));
        let cleared = AtomicBool::new(false);
        assert!(queue.enqueue_if_needed_marked(&ready, || {}, || true, || cleared.store(true, Ordering::Relaxed)));
        assert!(!cleared.load(Ordering::Relaxed));
        assert!(queue.has_waiters());
        queue.wake_one_marked(|| {});
        assert_eq!(counter.0.load(Ordering::Relaxed), 1);
        assert!(!queue.has_waiters());
    }

    #[test]
    fn park_budget_reserves_exactly_one_infinite_timeout_sentinel() {
        let infinite = super::Timeout::new(std::time::Duration::MAX);
        assert_eq!(
            infinite.remaining_after(std::time::Duration::ZERO),
            Some(std::time::Duration::from_millis(u64::from(u32::MAX) - 1))
        );
        let finite = super::Timeout::new(std::time::Duration::from_millis(7));
        assert_eq!(
            finite.remaining_after(std::time::Duration::from_millis(2)),
            Some(std::time::Duration::from_millis(5))
        );
        assert_eq!(finite.remaining_after(std::time::Duration::from_millis(7)), None);
    }

    #[test]
    fn cancel_distinguishes_membership_and_clears_the_empty_queue_flag() {
        let queue = super::EagerWaitQueue::new();
        let first = Arc::new(Waiter::new());
        let absent = Arc::new(Waiter::new());
        first.register(Waker::noop());
        assert!(!queue.enqueue_if_needed(&first, || false));
        assert!(!queue.cancel_marked(&absent, || {}));
        assert!(queue.has_waiters());
        assert!(queue.cancel_marked(&first, || {}));
        assert!(!queue.has_waiters());
        assert!(!queue.cancel_marked(&first, || {}));
        assert!(!queue.has_waiters());
        assert!(queue.waiters.lock().is_empty());
    }

    #[test]
    fn ready_recheck_clears_previously_enqueued_waiter_membership() {
        let queue = super::EagerWaitQueue::new();
        let waiter = std::sync::Arc::new(super::Waiter::new());
        waiter.register(std::task::Waker::noop());
        assert!(!queue.enqueue_if_needed(&waiter, || false));
        assert!(waiter.queued.load(std::sync::atomic::Ordering::Acquire));
        assert_eq!(std::sync::Arc::strong_count(&waiter), 2);
        assert!(queue.enqueue_if_needed(&waiter, || true));
        assert!(!waiter.queued.load(std::sync::atomic::Ordering::Acquire));
        assert!(!waiter.active.load(std::sync::atomic::Ordering::Acquire));
        assert_eq!(waiter.position.load(std::sync::atomic::Ordering::Relaxed), usize::MAX);
        assert!(queue.waiters.lock().is_empty());
        assert!(!queue.has_waiters());
        assert_eq!(std::sync::Arc::strong_count(&waiter), 1);
    }

    use std::pin::Pin;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::task::{Context, Poll, Wake, Waker};
    use std::time::{Duration, Instant};

    use super::{Timeout, WaitQueue, Waiter, block_on, block_on_timeout, block_on_until, block_on_until_with};

    #[derive(Default)]
    struct WakeCounter(AtomicUsize);

    impl Wake for WakeCounter {
        fn wake(self: Arc<Self>) {
            self.0.fetch_add(1, Ordering::Relaxed);
        }
    }

    #[test]
    fn wait_queue_cancellation_and_draining_reset_registration_metadata() {
        let queue = super::EagerWaitQueue::new();
        let first = Arc::new(Waiter::new());
        let second = Arc::new(Waiter::new());
        assert_eq!(first.position.load(Ordering::Relaxed), usize::MAX);
        for waiter in [&first, &second] {
            waiter.register(Waker::noop());
            assert!(!queue.enqueue_if_needed(waiter, || false));
        }
        assert!(queue.has_waiters());
        assert!(queue.cancel_marked(&first, || {}));
        assert!(!first.active.load(Ordering::Acquire));
        assert!(!first.queued.load(Ordering::Acquire));
        assert_eq!(first.position.load(Ordering::Relaxed), usize::MAX);
        assert!(first.waker.lock().is_none());
        assert!(queue.has_waiters());
        queue.wake_one_marked(|| {});
        assert!(!queue.has_waiters());
        assert!(!second.queued.load(Ordering::Acquire));
        assert_eq!(second.position.load(Ordering::Relaxed), usize::MAX);
        assert!(second.waker.lock().is_none());
        assert!(!queue.cancel_marked(&second, || {}));

        let completed = Arc::new(Waiter::new());
        completed.register(Waker::noop());
        assert!(!queue.enqueue_if_needed(&completed, || false));
        assert!(queue.enqueue_if_needed(&completed, || true));
        assert!(!completed.active.load(Ordering::Acquire));
        assert!(!completed.queued.load(Ordering::Acquire));
        assert_eq!(completed.position.load(Ordering::Relaxed), usize::MAX);
        assert!(!queue.has_waiters());
        assert!(completed.waker.lock().is_none());

        let last = Arc::new(Waiter::new());
        last.register(Waker::noop());
        assert!(!queue.enqueue_if_needed(&last, || false));
        queue.wake_all_marked(|| {});
        assert!(!last.queued.load(Ordering::Acquire));
        assert_eq!(last.position.load(Ordering::Relaxed), usize::MAX);
        assert!(!queue.has_waiters());
    }

    struct PendingOnce(bool);

    impl Future for PendingOnce {
        type Output = usize;

        fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
            if self.0 {
                Poll::Ready(7)
            } else {
                self.0 = true;
                cx.waker().wake_by_ref();
                Poll::Pending
            }
        }
    }

    #[test]
    fn block_on_allows_a_woken_future_to_make_progress() {
        assert_eq!(block_on(PendingOnce(false)), 7);
    }

    #[test]
    fn an_expired_deadline_still_checks_readiness_without_restarting_the_budget() {
        let budget = Duration::from_millis(1);
        let timeout = Timeout::new(budget);
        let remaining_at_expiry = || timeout.remaining_after(budget);
        assert_eq!(remaining_at_expiry(), None);
        assert_eq!(block_on_until_with(std::future::ready(7), remaining_at_expiry), Some(7));
        assert_eq!(block_on_until_with(std::future::pending::<usize>(), remaining_at_expiry), None);

        let aged = Timeout {
            started: Instant::now().checked_sub(Duration::from_secs(1)).unwrap(),
            duration: budget,
        };
        assert_eq!(aged.remaining(), None);

        let deadline = Timeout::new(Duration::ZERO);
        assert_eq!(block_on_until(std::future::ready(7), deadline), Some(7));
        assert_eq!(block_on_until(std::future::pending::<usize>(), deadline), None);
        assert_eq!(
            block_on_until_with(std::future::ready(11), || panic!("readiness must precede expiry")),
            Some(11)
        );
    }

    #[test]
    fn overflowing_budgets_stay_finite_and_expire_using_elapsed_time() {
        let timeout = Timeout::new(Duration::MAX);
        assert!(
            timeout
                .remaining_after(Duration::ZERO)
                .is_some_and(|wait| !wait.is_zero() && wait.as_millis() < u128::from(u32::MAX))
        );
        assert_eq!(timeout.remaining_after(Duration::MAX), None);
        let mut probes = 0;
        let result = block_on_until_with(std::future::pending::<()>(), || {
            probes += 1;
            (probes == 1).then_some(Duration::ZERO)
        });
        assert_eq!((result, probes), (None, 2));
    }

    #[test]
    fn retry_removes_an_already_queued_waiter() {
        let queue = WaitQueue::new();
        let waiter = Arc::new(Waiter::new());
        waiter.register(Waker::noop());
        assert!(!queue.enqueue_if_needed(&waiter, || false));

        assert!(queue.enqueue_if_needed(&waiter, || true));
        assert!(!queue.state().has_waiters());
        assert!(queue.state().waiters.lock().is_empty());
        assert!(!queue.cancel(&waiter));
    }

    #[test]
    fn wake_one_skips_inactive_waiters() {
        let queue = WaitQueue::new();
        let inactive = Arc::new(Waiter::new());
        inactive.register(Waker::noop());
        assert!(!queue.enqueue_if_needed(&inactive, || false));
        inactive.deactivate();

        let active = Arc::new(Waiter::new());
        active.register(Waker::noop());
        assert!(!queue.enqueue_if_needed(&active, || false));
        queue.wake_one();

        assert!(!queue.state().has_waiters());
    }

    #[test]
    fn registering_a_new_waker_replaces_the_old_one() {
        let queue = WaitQueue::new();
        let waiter = Arc::new(Waiter::new());
        let first = Arc::new(WakeCounter::default());
        let second = Arc::new(WakeCounter::default());
        waiter.register(&Waker::from(Arc::clone(&first)));
        waiter.register(&Waker::from(Arc::clone(&second)));
        assert!(!queue.enqueue_if_needed(&waiter, || false));

        queue.wake_one();

        assert_eq!((first.0.load(Ordering::Relaxed), second.0.load(Ordering::Relaxed)), (0, 1));
    }

    #[test]
    fn enqueueing_the_same_waiter_twice_keeps_one_queue_entry() {
        let queue = WaitQueue::new();
        let waiter = Arc::new(Waiter::new());
        waiter.register(Waker::noop());

        assert!(!queue.enqueue_if_needed(&waiter, || false));
        assert!(!queue.enqueue_if_needed(&waiter, || false));

        assert_eq!(queue.state().waiters.lock().len(), 1);
    }

    #[test]
    fn wake_all_wakes_every_registered_waiter() {
        let queue = WaitQueue::new();
        let first_waiter = Arc::new(Waiter::new());
        let first = Arc::new(WakeCounter::default());
        first_waiter.register(&Waker::from(Arc::clone(&first)));
        assert!(!queue.enqueue_if_needed(&first_waiter, || false));
        let second_waiter = Arc::new(Waiter::new());
        let second = Arc::new(WakeCounter::default());
        second_waiter.register(&Waker::from(Arc::clone(&second)));
        assert!(!queue.enqueue_if_needed(&second_waiter, || false));

        queue.wake_all_marked(|| {});

        assert_eq!((first.0.load(Ordering::Relaxed), second.0.load(Ordering::Relaxed)), (1, 1));
    }

    #[test]
    fn wake_all_skips_inactive_waiters_without_losing_active_wakes() {
        let queue = WaitQueue::new();
        let inactive = Arc::new(Waiter::new());
        let skipped = Arc::new(WakeCounter::default());
        inactive.register(&Waker::from(Arc::clone(&skipped)));
        assert!(!queue.enqueue_if_needed(&inactive, || false));
        inactive.deactivate();
        let active = Arc::new(Waiter::new());
        let notified = Arc::new(WakeCounter::default());
        active.register(&Waker::from(Arc::clone(&notified)));
        assert!(!queue.enqueue_if_needed(&active, || false));

        queue.wake_all();

        assert_eq!((skipped.0.load(Ordering::Relaxed), notified.0.load(Ordering::Relaxed)), (0, 1));
        assert!(!queue.state().has_waiters());
        assert!(queue.state().waiters.lock().is_empty());
        for waiter in [&inactive, &active] {
            assert!(!waiter.queued.load(Ordering::Acquire));
            assert_eq!(waiter.position.load(Ordering::Relaxed), usize::MAX);
        }
    }

    #[test]
    fn idle_unmarked_operations_do_not_allocate_queue_storage() {
        let queue = WaitQueue::new();
        let waiter = Arc::new(Waiter::new());
        waiter.register(Waker::noop());
        queue.wake_one();
        queue.wake_all();
        assert!(!queue.cancel(&waiter));

        assert_eq!(
            (
                queue.state.get().is_none(),
                waiter.active.load(Ordering::Acquire),
                waiter.take_waker().is_none(),
            ),
            (true, false, true),
        );
    }

    #[test]
    fn empty_marked_clears_serialize_with_first_publication_without_allocating() {
        let queue = WaitQueue::new();
        let clears = AtomicUsize::new(0);
        queue.wake_one_marked(|| {
            assert!(queue.initialization.try_lock().is_none());
            clears.fetch_add(1, Ordering::Relaxed);
        });
        queue.wake_all_marked(|| {
            assert!(queue.initialization.try_lock().is_none());
            clears.fetch_add(1, Ordering::Relaxed);
        });
        let waiter = Arc::new(Waiter::new());
        assert!(!queue.cancel_marked(&waiter, || {
            assert!(queue.initialization.try_lock().is_none());
            clears.fetch_add(1, Ordering::Relaxed);
        }));

        assert_eq!(clears.load(Ordering::Relaxed), 3);
        assert!(queue.state.get().is_none());
    }

    #[test]
    fn publication_after_an_empty_operation_starts_is_observed() {
        let queue = WaitQueue::new();
        let initialization = queue.initialization.lock();
        queue.state.set(Box::new(super::EagerWaitQueue::new())).unwrap();

        assert!(queue.with_existing_state_after_initialization(initialization, |state| state.is_some()));
    }

    #[test]
    fn contention_reuses_one_queue_allocation() {
        let queue = WaitQueue::new();
        let first = Arc::new(Waiter::new());
        first.register(Waker::noop());
        assert!(!queue.enqueue_if_needed(&first, || false));
        let storage = std::ptr::from_ref(queue.state());
        queue.wake_one();
        let second = Arc::new(Waiter::new());
        second.register(Waker::noop());
        assert!(!queue.enqueue_if_needed(&second, || false));

        assert_eq!(std::ptr::from_ref(queue.state()), storage);
        queue.wake_one();
    }

    #[test]
    fn blocking_executor_is_woken_by_another_thread() {
        struct WakeAfterSpawn {
            ready: Arc<AtomicBool>,
            spawned: bool,
        }

        impl Future for WakeAfterSpawn {
            type Output = ();

            #[cfg_attr(coverage_nightly, coverage(off))] // Test-driver scheduling edges are not product behavior.
            fn poll(mut self: std::pin::Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
                if self.ready.load(Ordering::Acquire) {
                    return Poll::Ready(());
                }
                if !self.spawned {
                    self.spawned = true;
                    let ready = Arc::clone(&self.ready);
                    let waker = cx.waker().clone();
                    std::thread::spawn(move || {
                        std::thread::sleep(Duration::from_millis(20));
                        ready.store(true, Ordering::Release);
                        waker.wake();
                    });
                }
                Poll::Pending
            }
        }

        let started = Instant::now();
        let completed = block_on_timeout(
            WakeAfterSpawn {
                ready: Arc::new(AtomicBool::new(false)),
                spawned: false,
            },
            Duration::from_secs(1),
        );

        assert_eq!(completed, Some(()));
        assert!(started.elapsed() < Duration::from_millis(500));
    }

    #[test]
    fn brief_waits_end_as_soon_as_the_state_is_ready() {
        // The third check follows a spin step, and the eighth check follows the first yield.
        for ready_at in [3, 8] {
            let checks = std::cell::Cell::new(0);
            assert!(super::wait_briefly_until(|| {
                checks.set(checks.get() + 1);
                checks.get() == ready_at
            }));
            assert_eq!(checks.get(), ready_at);
        }
    }

    #[test]
    fn brief_waits_give_up_after_spinning_and_yielding() {
        let checks = std::cell::Cell::new(0);
        assert!(!super::wait_briefly_until(|| {
            checks.set(checks.get() + 1);
            false
        }));
        // Seven spin steps and two yields check the state once each.
        assert_eq!(checks.get(), 9);
    }

    #[test]
    fn registering_the_same_waker_again_clones_nothing() {
        let counts = Arc::new(crate::sync::test_waker::WakerCounts::default());
        let waker = crate::sync::test_waker::counting_waker(&counts);
        let mut slot = None;
        let waiter = Waiter::registered(&mut slot, &waker);
        waiter.register(&waker);
        assert_eq!(counts.clones(), 1);
    }
}
