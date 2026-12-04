// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use std::cell::{Cell, OnceCell, UnsafeCell};
use std::fmt::Debug;
use std::marker::PhantomPinned;
use std::mem::MaybeUninit;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::pin::Pin;
use std::task;

use pin_project::{pin_project, pinned_drop};
use plurality::{Arc as PoolArc, MultiPool};

#[cfg(test)]
use crate::TaskHandle;
use crate::monitoring::{MonitoringState, Unmonitored};
use crate::{
    ExecutorShared, ShutdownCause, TaskHandleSlot, TaskIdentity, TaskObserver, TaskPanicPayload, TaskPtr, WakeSignal,
    discard_task_panic_payload,
};

#[derive(Debug, Default)]
pub(crate) struct TaskLinks {
    pub(crate) previous: Cell<Option<TaskPtr>>,
    pub(crate) next: Cell<Option<TaskPtr>>,
    pub(crate) linked: Cell<bool>,
}

/// The typed form of a task that is registered with the executor.
///
/// The task stores its future, completion target, wake state, and bookkeeping.
/// The executor usually accesses it through [`TypeErasedTask`] because only the
/// task needs its concrete types.
#[derive(Debug)]
struct Task<F, T, I = (), M = Unmonitored>
where
    F: Future + 'static,
    F::Output: 'static,
    T: TaskCompletion<F::Output>,
    I: TaskObserver,
    M: MonitoringState,
{
    /// Empty after the task completes or the executor abandons it during shutdown.
    ///
    /// We use `UnsafeCell` to allow the `Task` to be accessed from multiple viewpoints, with the
    /// executor using both the payload and the wake signal, and the wakers emitted by the
    /// wake signal using the wake signal. All access is through shared references, so there are no
    /// aliasing violations, with `UnsafeCell` used when mutation of the contents is needed.
    /// (Outer) mutation of the fields only occurs by the executor, ensuring thread-safety.
    payload: UnsafeCell<PayloadSlot<Payload<F, T, I, M>>>,

    /// Initialized once on the owner, before any waker is exposed. The signal is never replaced.
    wake_signal: OnceCell<WakeSignal>,

    handle_slot: TaskHandleSlot,

    links: TaskLinks,

    _requires_pin: PhantomPinned,
}

#[expect(
    clippy::non_send_fields_in_send_ty,
    reason = "remote owners retain only the allocation; the executor retires non-Send payloads on their owner thread"
)]
// SAFETY: Remote threads can retain and reference-count task cells, but task access is
// private and owner-thread-only. Cross-thread wakers touch only separately synchronized wake
// metadata. Completion and cancellation empty the non-Send payload before the owner releases its
// final scheduling reference, so remote final reclamation cannot drop user state.
// The optional observer belongs to that payload and is also retired on the owner thread.
// The owner initializes the handle cell before publishing pointers. Remote owners read only
// its immutable template through those pointers, never the cell's initialization state.
unsafe impl<F, T, I, M> Send for Task<F, T, I, M>
where
    F: Future + 'static,
    F::Output: 'static,
    T: TaskCompletion<F::Output>,
    I: TaskObserver,
    M: MonitoringState,
{
}

// SAFETY: Same invariant as `Send`; shared remote access never reaches task payload fields.
unsafe impl<F, T, I, M> Sync for Task<F, T, I, M>
where
    F: Future + 'static,
    F::Output: 'static,
    T: TaskCompletion<F::Output>,
    I: TaskObserver,
    M: MonitoringState,
{
}

impl<F, T, I, M> Task<F, T, I, M>
where
    F: Future + 'static,
    F::Output: 'static,
    T: TaskCompletion<F::Output>,
    I: TaskObserver,
    M: MonitoringState,
{
    fn new(identity: TaskIdentity, future: F, result_target: T, observer: I, monitoring: M) -> Self {
        Self {
            payload: UnsafeCell::new(PayloadSlot::new(Payload {
                identity,
                future: FutureStorage::new(future),
                result_target: Some(result_target),
                observer,
                monitoring,
            })),
            wake_signal: OnceCell::new(),
            handle_slot: TaskHandleSlot::new(),
            links: TaskLinks::default(),
            _requires_pin: PhantomPinned,
        }
    }
}

pub(crate) fn allocate_task<F, T, I, M>(
    pool: &MultiPool,
    identity: TaskIdentity,
    future: F,
    observer: I,
    monitoring: M,
    completion: T,
) -> Pin<PoolArc<impl TypeErasedTask + 'static>>
where
    F: Future + 'static,
    F::Output: 'static,
    T: TaskCompletion<F::Output>,
    I: TaskObserver,
    M: MonitoringState,
{
    pool.alloc_arc_pin_with(|| Task::new(identity, future, completion, observer, monitoring))
}

#[cfg(test)]
#[derive(Debug)]
struct TestCompletion;

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
impl<R: 'static> TaskCompletion<R> for TestCompletion {
    fn completed(self, _result: R) {}

    fn panicked(self, panic: TaskPanicPayload, _cause: Option<ShutdownCause>) {
        discard_task_panic_payload(panic);
    }

    fn cancelled(self, _cause: ShutdownCause) {}
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
pub(crate) fn allocate_test_task_in(pool: &MultiPool) -> TaskHandle {
    TaskHandle::new(allocate_task(
        pool,
        TaskIdentity::from_location(std::panic::Location::caller()),
        std::future::pending::<()>(),
        (),
        Unmonitored,
        TestCompletion,
    ))
}

impl<F, T, I, M> TypeErasedTask for Task<F, T, I, M>
where
    F: Future + 'static,
    F::Output: 'static,
    T: TaskCompletion<F::Output>,
    I: TaskObserver,
    M: MonitoringState,
{
    fn poll(self: Pin<&Self>, shared: &ExecutorShared) -> task::Poll<()> {
        _ = self.pinned_wake_signal().take_ready();
        self.poll_with(shared, M::poll_silent_started, M::poll_silent_finished)
    }

    fn poll_recorded(self: Pin<&Self>, shared: &ExecutorShared) -> task::Poll<()> {
        self.pinned_wake_signal().mark_recorded_poll();
        let ready_at = self.pinned_wake_signal().take_ready();
        self.poll_with(
            shared,
            |monitoring, identity, shared| M::poll_recorded_started(monitoring, identity, shared, ready_at),
            M::poll_recorded_finished,
        )
    }

    fn links(&self) -> &TaskLinks {
        &self.links
    }

    fn handle_slot(&self) -> &TaskHandleSlot {
        &self.handle_slot
    }

    fn clear_queued_notification(&self) {
        self.wake_signal
            .get()
            .expect("task must be initialized before clearing a wake notification")
            .clear_queued_notification();
    }

    fn promote_remote_notification(&self) -> bool {
        self.wake_signal
            .get()
            .expect("remote notifications retain initialized tasks")
            .promote_remote_notification()
    }

    fn abort(self: Pin<&Self>, cause: ShutdownCause, shared: &ExecutorShared) {
        let recorded_poll = self.wake_signal.get().is_some_and(WakeSignal::retire);

        // SAFETY: The `Task` is single-threaded and we only ever create temporary references
        // to `payload` that do not escape `Task` methods, so we know there cannot be a conflicting
        // reference to this field.
        let payload_slot = unsafe { self.payload.get().as_mut() }.expect("UnsafeCell pointer cannot be null");

        Self::finish_cancelled(payload_slot, cause, shared, recorded_poll);
    }

    fn initialize(self: Pin<&Self>, wake_signal: WakeSignal) {
        self.wake_signal.set(wake_signal).expect("task must be initialized exactly once");
    }
}

impl<F, T, I, M> Task<F, T, I, M>
where
    F: Future + 'static,
    F::Output: 'static,
    T: TaskCompletion<F::Output>,
    I: TaskObserver,
    M: MonitoringState,
{
    fn poll_with<A, S, E>(self: Pin<&Self>, shared: &ExecutorShared, start: S, finish: E) -> task::Poll<()>
    where
        S: FnOnce(&mut M, TaskIdentity, &ExecutorShared) -> A,
        E: FnOnce(&mut M, A, Option<seismograph_runtime::TaskOutcome>),
    {
        // SAFETY: The `Task` is single-threaded and we only ever create temporary references
        // to `payload` that do not escape `Task` methods, so we know there cannot be a conflicting
        // reference to this field.
        let payload_slot = unsafe { self.payload.get().as_mut().expect("UnsafeCell pointer cannot be null") };

        let Some(payload) = payload_slot.as_mut() else {
            unreachable!("attempted to poll a task whose future was already dropped");
        };

        // SAFETY: Our future and the task that owns it are always pinned by design, the
        // `Pin` annotation just gets lost in the type layering. We add it back here.
        let mut future_as_mut_pinned = unsafe { Pin::new_unchecked(&mut payload.future) };
        let observer = &mut payload.observer;
        let monitoring_poll = start(&mut payload.monitoring, payload.identity, shared);

        let wake_signal = self.pinned_wake_signal();

        let poll_result = {
            // SAFETY: The borrowed polling waker cannot escape this block. Clones retain the
            // pinned pooled task allocation. Owner retirement empties its payload before a remote
            // clone can release the final reference.
            let waker = unsafe { wake_signal.waker_ref() };

            let mut cx = task::Context::from_waker(&waker);
            shared.with_current(payload.identity, || future_as_mut_pinned.as_mut().poll_observed(observer, &mut cx))
        };

        match poll_result {
            Err(panic) => {
                finish(
                    &mut payload.monitoring,
                    monitoring_poll,
                    Some(seismograph_runtime::TaskOutcome::Panicked),
                );
                Self::finish_panicked(payload_slot, wake_signal, panic, shared)
            }
            Ok(task::Poll::Ready(result)) => {
                finish(
                    &mut payload.monitoring,
                    monitoring_poll,
                    Some(seismograph_runtime::TaskOutcome::Completed),
                );
                _ = wake_signal.retire();
                Self::finish_succeeded(payload_slot, result);
                task::Poll::Ready(())
            }
            Ok(task::Poll::Pending) => {
                finish(&mut payload.monitoring, monitoring_poll, None);
                task::Poll::Pending
            }
        }
    }
}

impl<F, T, I, M> Task<F, T, I, M>
where
    F: Future + 'static,
    F::Output: 'static,
    T: TaskCompletion<F::Output>,
    I: TaskObserver,
    M: MonitoringState,
{
    fn pinned_wake_signal(self: Pin<&Self>) -> Pin<&WakeSignal> {
        let signal = self.get_ref().wake_signal.get().expect("task must be initialized before poll()");
        // SAFETY: OnceCell never removes or replaces the signal, which stays pinned with Task.
        unsafe { Pin::new_unchecked(signal) }
    }

    fn finish_panicked(
        payload_slot: &mut PayloadSlot<Payload<F, T, I, M>>,
        wake_signal: Pin<&WakeSignal>,
        panic: TaskPanicPayload,
        shared: &ExecutorShared,
    ) -> task::Poll<()> {
        let payload = payload_slot.as_mut().expect("a polled task retains its payload");
        let result_target = payload.result_target.take().expect("a polled task retains its result target");
        _ = wake_signal.retire();
        // SAFETY: The future remains pinned with its task and is destroyed in place.
        if let Err(disposal) = unsafe { Pin::new_unchecked(&mut payload.future) }.destroy_pinned() {
            discard_task_panic_payload(disposal);
        }
        // #[gamma::skip(stmt.delete_call, tag = "non-contractual", reason = "Deleting this changes only observer and monitoring cleanup timing; the task allocation still drops the retired payload before release.")]
        Self::retire_payload(payload_slot);
        let shutdown = shared.shutdown();
        let (action, panic) = shared.panic_policy().resolve(panic);
        if action == crate::PanicAction::Shutdown {
            _ = shutdown.publish(ShutdownCause::panic(panic.as_ref()));
        }
        let cause = shutdown.is_triggered().then(|| shutdown.cause());
        result_target.panicked(panic, cause);
        task::Poll::Ready(())
    }

    fn finish_succeeded(payload_slot: &mut PayloadSlot<Payload<F, T, I, M>>, result: F::Output) {
        let payload = payload_slot.as_mut().expect("a completed task retains its payload");
        let result_target = payload
            .result_target
            .take()
            .expect("the result target is present until the task enters a terminal state");
        // #[gamma::skip(stmt.delete_call, tag = "non-contractual", reason = "Deleting this changes only observer and monitoring cleanup timing; the task allocation still drops the retired payload before release.")]
        Self::retire_payload(payload_slot);
        result_target.completed(result);
    }

    fn finish_cancelled(
        payload_slot: &mut PayloadSlot<Payload<F, T, I, M>>,
        cause: ShutdownCause,
        shared: &ExecutorShared,
        recorded_poll: bool,
    ) {
        let Some(payload) = payload_slot.as_mut() else {
            return;
        };
        M::cancelled(&mut payload.monitoring, payload.identity, shared, recorded_poll);
        let result_target = payload
            .result_target
            .take()
            .expect("the result target is present until the task enters a terminal state");
        // SAFETY: The future is pinned with Task and destroyed in place.
        let future_panic = unsafe { Pin::new_unchecked(&mut payload.future) }.destroy_pinned().err();
        Self::retire_payload(payload_slot);
        result_target.cancelled(cause);
        if let Some(panic) = future_panic {
            discard_task_panic_payload(panic);
        }
    }

    fn retire_payload(payload_slot: &mut PayloadSlot<Payload<F, T, I, M>>) {
        // The future is retired and the completion target has been transferred.
        // TaskObserver and monitoring cleanup have non-panicking contracts.
        // SAFETY: payload_slot remains pinned with Task.
        unsafe { Pin::new_unchecked(payload_slot) }.retire_without_containment();
    }
}

#[cfg_attr(
    not(test),
    expect(clippy::needless_pass_by_value, reason = "semantically correct to consume the panic")
)]
#[cfg_attr(coverage_nightly, coverage(off))]
pub(crate) fn on_unhandled_task_panic(panic: TaskPanicPayload) -> ! {
    #[cfg(test)]
    {
        tests::UNHANDLED_TASK_PANICS.with(|count| count.set(count.get() + 1));
        std::panic::resume_unwind(panic);
    }

    #[cfg(not(test))]
    if let Some(s) = panic.downcast_ref::<&str>() {
        eprintln!("unhandled panic in async task - terminating process: {s}");
    } else {
        eprintln!("unhandled panic in async task - terminating process");
    }

    #[cfg(not(test))]
    std::process::abort();
}

/// Stores the future and completion target for a task.
struct Payload<F, T, I, M>
where
    F: Future + 'static,
    F::Output: 'static,
    T: TaskCompletion<F::Output>,
    I: TaskObserver,
    M: MonitoringState,
{
    identity: TaskIdentity,

    /// The future that will be polled by the executor to progress the task.
    future: FutureStorage<F>,

    /// The task owns its completion target until it publishes a terminal outcome.
    result_target: Option<T>,

    /// The runtime-owned value that observes each top-level task poll.
    observer: I,

    monitoring: M,
}

#[derive(Debug)]
struct PayloadSlot<P> {
    occupied: bool,
    payload: MaybeUninit<P>,
}

impl<P> PayloadSlot<P> {
    const fn new(payload: P) -> Self {
        Self {
            occupied: true,
            payload: MaybeUninit::new(payload),
        }
    }

    fn as_mut(&mut self) -> Option<&mut P> {
        self.occupied.then(|| {
            // SAFETY: occupied is true only while payload is initialized, and
            // the owner thread has exclusive access to the slot.
            unsafe { self.payload.assume_init_mut() }
        })
    }

    #[cfg(test)]
    fn retire(self: Pin<&mut Self>) -> Result<(), TaskPanicPayload> {
        // SAFETY: The slot remains pinned with Task. Clearing occupied before
        // drop prevents its Drop implementation from retrying a panicking
        // user destructor.
        let this = unsafe { self.get_unchecked_mut() };
        if !std::mem::replace(&mut this.occupied, false) {
            return Ok(());
        }
        catch_unwind(AssertUnwindSafe(|| {
            // SAFETY: occupied was true, so payload is initialized. The value
            // is dropped in place and the flag already records it as retired.
            unsafe { this.payload.assume_init_drop() };
        }))
    }

    fn retire_without_containment(self: Pin<&mut Self>) {
        // SAFETY: The slot remains pinned with Task. The caller uses this only
        // after removing user values whose destructors require containment.
        let this = unsafe { self.get_unchecked_mut() };
        if std::mem::replace(&mut this.occupied, false) {
            // SAFETY: occupied was true, so payload is initialized.
            unsafe { this.payload.assume_init_drop() };
        }
    }
}

impl<P> Drop for PayloadSlot<P> {
    fn drop(&mut self) {
        if self.occupied {
            // SAFETY: occupied is true only while payload is initialized.
            unsafe { self.payload.assume_init_drop() };
        }
    }
}

/// Delivers a terminal task result. Each method consumes the target.
pub trait TaskCompletion<R>: Debug + 'static {
    /// Publishes a successful task result.
    ///
    /// Implementations must not panic.
    fn completed(self, result: R);

    /// Publishes a captured task panic. Implementations must not panic.
    ///
    /// `cause` contains the executor's first shutdown cause, or `None` if the
    /// executor continues running. The executor records the cause before this
    /// notification.
    fn panicked(self, panic: TaskPanicPayload, cause: Option<ShutdownCause>);

    /// Publishes task cancellation caused by executor shutdown.
    ///
    /// Implementations must not panic.
    fn cancelled(self, cause: ShutdownCause);
}

#[pin_project(PinnedDrop)]
struct FutureStorage<F> {
    #[pin]
    inner: Option<F>,
}

impl<F> FutureStorage<F> {
    fn new(inner: F) -> Self {
        Self { inner: Some(inner) }
    }

    fn destroy_pinned(self: Pin<&mut Self>) -> Result<(), TaskPanicPayload> {
        let mut inner = self.project().inner;
        // #[gamma::skip(cond.always_false, tag = "equivalent", reason = "Setting an empty Option to None drops no future and returns the same success result.")]
        if inner.is_none() {
            return Ok(());
        }
        catch_unwind(AssertUnwindSafe(|| inner.set(None)))
    }
}

impl<F: Future> FutureStorage<F> {
    fn poll_observed<I>(
        mut self: Pin<&mut Self>,
        observer: &mut I,
        cx: &mut task::Context<'_>,
    ) -> Result<task::Poll<F::Output>, TaskPanicPayload>
    where
        I: TaskObserver,
    {
        // TaskObserver callbacks have a non-panicking contract. They remain
        // outside panic containment so the poll path stays direct.
        observer.poll_start();
        let outcome = {
            let mut projected = self.as_mut().project();
            let future = projected
                .inner
                .as_mut()
                .as_pin_mut()
                .expect("task future must not be polled after completion");
            catch_unwind(AssertUnwindSafe(|| future.poll(cx)))
        };
        let observer_outcome = match &outcome {
            Ok(task::Poll::Pending) => task::Poll::Pending,
            Ok(task::Poll::Ready(_)) | Err(_) => task::Poll::Ready(()),
        };
        observer.poll_end(observer_outcome);
        let outcome = outcome?;
        if outcome.is_ready() {
            self.destroy_pinned()?;
        }
        Ok(outcome)
    }
}

#[pinned_drop]
impl<F> PinnedDrop for FutureStorage<F> {
    #[cfg_attr(coverage_nightly, coverage(off))] // The production fallback terminates the process.
    fn drop(self: Pin<&mut Self>) {
        if let Err(panic) = self.destroy_pinned() {
            on_unhandled_task_panic(panic);
        }
    }
}

pub(crate) trait TypeErasedTask: Send + Sync {
    /// Polls the task future.
    ///
    /// The task delivers its result separately. Returns `Poll::Ready(())` when
    /// the task completes or panics, and `Poll::Pending` otherwise.
    ///
    /// Do not poll a completed task. Completion drops the state that polling needs.
    ///
    /// # Panics
    ///
    /// Panics if the task has not been initialized.
    ///
    /// Panics if the task has already been completed.
    fn poll(self: Pin<&Self>, shared: &ExecutorShared) -> task::Poll<()>;

    /// Polls the task and records its Seismograph lifecycle.
    fn poll_recorded(self: Pin<&Self>, shared: &ExecutorShared) -> task::Poll<()>;

    /// Returns owner-thread intrusive-list links for this task.
    fn links(&self) -> &TaskLinks;

    /// Returns storage for the immutable handle template embedded in this task.
    fn handle_slot(&self) -> &TaskHandleSlot;

    /// Records that the executor drained this task's queued wake notification.
    fn clear_queued_notification(&self);

    /// Promotes an active remote notification to local scheduling.
    fn promote_remote_notification(&self) -> bool;

    /// Drops the task payload and prevents more polling.
    ///
    /// Retained wakers keep the empty task allocation alive but become inert.
    fn abort(self: Pin<&Self>, cause: ShutdownCause, shared: &ExecutorShared);

    /// Initializes the task with its wake signal.
    ///
    /// # Panics
    ///
    /// Panics if called more than once.
    fn initialize(self: Pin<&Self>, wake_signal: WakeSignal);

    // Keep diagnostics last so they do not shift ordinary hot-path vtable entries.
}

#[cfg(test)]
// The executor prevents repolling retired tasks and repeated pinned-storage destruction.
mod tests {
    use std::pin::pin;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::task::{Context, Waker};

    use super::*;
    use crate::monitoring::Monitored;

    #[test]
    fn unmonitored_task_storage_excludes_monitoring_state() {
        type Future = std::future::Pending<()>;
        type UnmonitoredTask = Task<Future, TestCompletion, (), Unmonitored>;
        type MonitoredTask = Task<Future, TestCompletion, (), Monitored>;

        assert!(std::mem::size_of::<UnmonitoredTask>() < std::mem::size_of::<MonitoredTask>());
    }

    std::thread_local! {
        pub(super) static UNHANDLED_TASK_PANICS: Cell<usize> = const { Cell::new(0) };
    }

    fn initialized_task<R: 'static>(pool: &MultiPool, future: impl Future<Output = R> + 'static) -> TaskHandle {
        let handle = TaskHandle::new(allocate_task(
            pool,
            TaskIdentity::from_location(std::panic::Location::caller()),
            future,
            (),
            Unmonitored,
            TestCompletion,
        ));
        let (shared, _remote_wakes) = crate::WakeShared::new(Waker::noop().clone(), std::thread::current().id());
        let signal = WakeSignal::new(shared, handle.as_ptr());
        // SAFETY: The handle owns the task on its creating thread.
        unsafe { handle.as_task() }.initialize(signal);
        handle
    }

    #[test]
    fn abort_is_idempotent_after_the_payload_is_cleared() {
        let pool = MultiPool::new();
        let handle = initialized_task(&pool, std::future::pending::<()>());
        // SAFETY: The handle owns the task on its creating thread.
        let task = unsafe { handle.as_task() };

        let shared =
            ExecutorShared::new_with_monitoring(Waker::noop().clone(), std::thread::current().id(), crate::PanicPolicy::IGNORE, None);
        task.abort(ShutdownCause::default(), &shared);
        task.abort(ShutdownCause::default(), &shared);

        drop(handle);
        assert!(pool.is_empty());
    }

    #[test]
    fn polling_after_completion_panics() {
        let pool = MultiPool::new();
        let handle = initialized_task(&pool, std::future::ready(()));
        let shared =
            ExecutorShared::new_with_monitoring(Waker::noop().clone(), std::thread::current().id(), crate::PanicPolicy::IGNORE, None);
        // SAFETY: The handle owns the task on its creating thread.
        let task = unsafe { handle.as_task() };

        assert!(task.poll(&shared).is_ready());
        catch_unwind(AssertUnwindSafe(|| task.poll(&shared))).unwrap_err();
    }

    struct DropCountingFuture(Arc<AtomicUsize>);

    impl Future for DropCountingFuture {
        type Output = ();

        fn poll(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> task::Poll<Self::Output> {
            task::Poll::Pending
        }
    }

    impl Drop for DropCountingFuture {
        fn drop(&mut self) {
            self.0.fetch_add(1, Ordering::Relaxed);
        }
    }

    #[test]
    fn uninitialized_task_can_be_aborted() {
        let pool = MultiPool::new();
        let drops = Arc::new(AtomicUsize::new(0));
        let handle = allocate_task(
            &pool,
            TaskIdentity::from_location(std::panic::Location::caller()),
            DropCountingFuture(Arc::clone(&drops)),
            (),
            Unmonitored,
            TestCompletion,
        );
        let task = handle.as_ref();

        let shared =
            ExecutorShared::new_with_monitoring(Waker::noop().clone(), std::thread::current().id(), crate::PanicPolicy::IGNORE, None);
        task.abort(ShutdownCause::default(), &shared);
        drop(handle);

        assert_eq!(drops.load(Ordering::Relaxed), 1);
        assert!(pool.is_empty());
    }

    #[test]
    fn future_storage_destroys_the_future_exactly_once() {
        let drops = Arc::new(AtomicUsize::new(0));
        {
            let mut storage = pin!(FutureStorage::new(DropCountingFuture(Arc::clone(&drops))));

            storage.as_mut().destroy_pinned().unwrap();
            storage.as_mut().destroy_pinned().unwrap();
        }

        assert_eq!(drops.load(Ordering::Relaxed), 1);
    }

    #[test]
    fn future_storage_retires_a_panicking_destructor_exactly_once() {
        struct PanickingDropFuture(Arc<AtomicUsize>);

        impl Future for PanickingDropFuture {
            type Output = ();

            fn poll(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> task::Poll<Self::Output> {
                task::Poll::Ready(())
            }
        }

        impl Drop for PanickingDropFuture {
            fn drop(&mut self) {
                self.0.fetch_add(1, Ordering::Relaxed);
                panic!("future destructor panic");
            }
        }

        for completes in [false, true] {
            let drops = Arc::new(AtomicUsize::new(0));
            {
                let mut storage = pin!(FutureStorage::new(PanickingDropFuture(Arc::clone(&drops))));
                if completes {
                    storage
                        .as_mut()
                        .poll_observed(&mut (), &mut Context::from_waker(Waker::noop()))
                        .unwrap_err();
                } else {
                    storage.as_mut().destroy_pinned().unwrap_err();
                }
                storage.as_mut().destroy_pinned().unwrap();
            }

            assert_eq!(drops.load(Ordering::Relaxed), 1);
        }

        let drops = Arc::new(AtomicUsize::new(0));
        let before = UNHANDLED_TASK_PANICS.get();
        // The destructor runs inline before catch_unwind returns. The count publishes no other state.
        let panic = catch_unwind(|| drop(FutureStorage::new(PanickingDropFuture(Arc::clone(&drops))))).unwrap_err();
        assert_eq!(panic.downcast_ref::<&str>(), Some(&"future destructor panic"));
        assert_eq!(drops.load(Ordering::Relaxed), 1);
        assert_eq!(UNHANDLED_TASK_PANICS.get(), before + 1);
    }

    #[test]
    fn payload_slot_marks_itself_empty_before_a_panicking_drop() {
        struct PanickingDrop(Arc<AtomicUsize>);

        impl Drop for PanickingDrop {
            fn drop(&mut self) {
                self.0.fetch_add(1, Ordering::Relaxed);
                panic!("payload destructor panic");
            }
        }

        let drops = Arc::new(AtomicUsize::new(0));
        {
            let mut slot = pin!(PayloadSlot::new(PanickingDrop(Arc::clone(&drops))));
            let panic = slot.as_mut().retire().unwrap_err();
            discard_task_panic_payload(panic);
            slot.as_mut().retire().unwrap();
        }

        assert_eq!(drops.load(Ordering::Relaxed), 1);
    }

    #[test]
    fn payload_slot_drops_an_occupied_payload() {
        let drops = Arc::new(AtomicUsize::new(0));
        drop(PayloadSlot::new(DropCountingFuture(Arc::clone(&drops))));

        assert_eq!(drops.load(Ordering::Relaxed), 1);
    }

    #[test]
    fn payload_slot_retirement_is_idempotent() {
        let drops = Arc::new(AtomicUsize::new(0));
        let mut slot = pin!(PayloadSlot::new(DropCountingFuture(Arc::clone(&drops))));

        slot.as_mut().retire_without_containment();
        slot.as_mut().retire_without_containment();

        assert_eq!(drops.load(Ordering::Relaxed), 1);
    }
}
