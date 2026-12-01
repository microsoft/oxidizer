// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use std::any::TypeId;
use std::cell::{Cell, OnceCell, RefCell};
use std::marker::PhantomData;
use std::rc::Rc;
use std::task::Waker;
use std::thread::LocalKey;

use crate::metrics::ExecutorMetrics;
use crate::{ExecutorShared, PanicPolicy, WakeShared};

/// Supplies the thread-local storage for an [`Executor`](crate::Executor).
///
/// Return the same key on every call. On each thread, return the same
/// [`ExecutorSlot`] for the lifetime of that thread. A runtime can store
/// its own worker state beside the executor state.
///
/// The first executor built on a thread permanently selects its context type
/// for that thread. Replacement executors must use the same type and slot.
/// Executor metrics register each event name once per thread, so switching to
/// another slot can panic when it tries to register the same names again.
///
/// Task wakes call [`key`](Self::key) on any calling thread, including threads
/// that do not run an executor. Keep the thread-local initializer cheap and
/// free of side effects. Prefer a `const` initializer when the context permits
/// one. Calling `key` must not build an executor or wake a task.
///
/// # Examples
///
/// ```
/// use std::thread::LocalKey;
///
/// use arty_executor::{Executor, ExecutorContext, ExecutorSlot};
///
/// struct Worker(ExecutorSlot);
///
/// impl ExecutorContext for Worker {
///     fn key() -> &'static LocalKey<Self> {
///         thread_local! {
///             static WORKER: Worker = const { Worker(ExecutorSlot::new()) };
///         }
///         &WORKER
///     }
///
///     fn executor_slot(&self) -> &ExecutorSlot {
///         &self.0
///     }
/// }
///
/// let mut executor = Executor::<Worker>::builder().build();
/// let _ = executor.execute_cycle();
/// ```
pub trait ExecutorContext: Sized + 'static {
    /// Returns the key for the host's thread-local context.
    fn key() -> &'static LocalKey<Self>;

    /// Returns this thread's stable executor storage.
    ///
    /// Return the same slot for all calls on one thread.
    fn executor_slot(&self) -> &ExecutorSlot;
}

/// The executor's part of a host's [`ExecutorContext`].
///
/// An external thread can receive a wake without allocating executor storage.
#[derive(Default)]
pub struct ExecutorSlot {
    state: OnceCell<Rc<ThreadState>>,
}

impl std::fmt::Debug for ExecutorSlot {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ExecutorSlot").finish_non_exhaustive()
    }
}

impl ExecutorSlot {
    /// Creates empty thread-local storage.
    #[must_use]
    pub const fn new() -> Self {
        Self { state: OnceCell::new() }
    }
}

#[derive(Debug, Default)]
struct ThreadState {
    current: RefCell<Option<ExecutorShared>>,
    metrics: ExecutorMetrics,
}

// Unlike the host context, this key has no destructor. Do not consult it on a wake or a cycle.
thread_local! {
    static REGISTRATION: ThreadRegistrationState = const {
        ThreadRegistrationState { provider: Cell::new(None), claimed: Cell::new(false) }
    };
}

struct ThreadRegistrationState {
    provider: Cell<Option<TypeId>>,
    claimed: Cell<bool>,
}

#[derive(Debug)]
struct RegistrationClaim;

impl Drop for RegistrationClaim {
    fn drop(&mut self) {
        REGISTRATION.with(|state| state.claimed.set(false));
    }
}

#[derive(derive_more::Debug)]
pub(crate) struct ThreadRegistration<C> {
    state: Rc<ThreadState>,
    _claim: RegistrationClaim,
    #[debug(ignore)]
    _context: PhantomData<fn() -> C>,
}

impl<C: ExecutorContext> ThreadRegistration<C> {
    pub(crate) fn new(
        owner_waker: Waker,
        panic_policy: PanicPolicy,
        monitoring: Option<seismograph_runtime::Runtime>,
    ) -> (Self, ExecutorShared) {
        let provider = TypeId::of::<C>();
        let replacement = REGISTRATION.with(|state| {
            assert!(!state.claimed.get(), "only one live executor may exist on a thread");
            let previous = state.provider.get();
            assert!(
                previous.is_none_or(|previous| previous == provider),
                "a replacement executor must use the same context provider on this thread"
            );
            state.claimed.set(true);
            previous.is_some()
        });
        // Release the claim even if the host panics or its TLS has already been destroyed.
        let claim = RegistrationClaim;
        let shared = ExecutorShared::new::<C>(owner_waker, panic_policy, monitoring);
        let state = C::key().with(|context| {
            let slot = context.executor_slot();
            assert!(
                !replacement || slot.state.get().is_some(),
                "a replacement executor must use the same executor slot on this thread"
            );
            Rc::clone(slot.state.get_or_init(Rc::default))
        });
        state.metrics.initialize_abort_event();
        state.current.replace(Some(shared.clone()));
        REGISTRATION.with(|registration| registration.provider.set(Some(provider)));
        (
            Self {
                state,
                _claim: claim,
                _context: PhantomData,
            },
            shared,
        )
    }

    pub(crate) fn metrics(&self) -> &ExecutorMetrics {
        &self.state.metrics
    }

    pub(crate) fn with_owner<R>(wake: &WakeShared, f: impl FnOnce(&ExecutorShared) -> R) -> Option<R> {
        C::key()
            .try_with(|context| {
                let current = context.executor_slot().state.get()?.current.borrow();
                // Only registration installs a handle here. It cannot leave its OS thread (Rc).
                // Matching the executor's own wake allocation also rules out a replacement.
                let owner = current.as_ref().filter(|owner| owner.wake().same_executor(wake))?;
                Some(f(owner))
            })
            .ok()
            .flatten()
    }
}

impl<C> Drop for ThreadRegistration<C> {
    fn drop(&mut self) {
        // The slot outlives host TLS if the executor itself lives in a TLS destructor.
        // Drop its owner outside the borrow, before releasing the lifecycle claim.
        drop(self.state.current.take());
    }
}

#[cfg(test)]
pub(crate) struct TestContext(ExecutorSlot);

#[cfg(test)]
impl ExecutorContext for TestContext {
    fn key() -> &'static LocalKey<Self> {
        thread_local! {
            static TEST: TestContext = const { TestContext(ExecutorSlot::new()) };
        }
        &TEST
    }

    fn executor_slot(&self) -> &ExecutorSlot {
        &self.0
    }
}

#[cfg(test)]
mod tests {
    use std::collections::VecDeque;

    use plurality::MultiPool;

    use super::*;

    #[test]
    fn registration_and_execution_guards_cannot_modify_a_replacement() {
        let (first, old) = ThreadRegistration::<TestContext>::new(Waker::noop().clone(), PanicPolicy::default(), None);
        let old_guard = old.enter_execution();
        let state = Rc::clone(&first.state);
        drop(first);

        let (second, current) = ThreadRegistration::<TestContext>::new(Waker::noop().clone(), PanicPolicy::default(), None);
        assert!(Rc::ptr_eq(&state, &second.state));
        assert!(!current.is_executing());
        let current_guard = current.enter_execution();
        drop(old_guard);
        assert!(current.is_executing());
        assert!(!old.is_executing());

        let pool = MultiPool::new();
        let task = crate::allocate_test_task_in(&pool);
        let pointer = task.as_ptr();
        current.enqueue(task);
        assert!(ThreadRegistration::<TestContext>::with_owner(old.wake(), |owner| owner.remove_wake(pointer)).is_none());
        assert_eq!(
            ThreadRegistration::<TestContext>::with_owner(current.wake(), ExecutorShared::has_wakes),
            Some(true)
        );
        let mut drained = VecDeque::new();
        old.append_wakes(&mut drained);
        old.clear_wakes();
        assert!(drained.is_empty());
        assert!(current.has_wakes());
        current.append_wakes(&mut drained);
        assert_eq!(drained.pop_front().unwrap().as_ptr(), pointer);
        assert!(pool.is_empty());
        assert!(!current.has_wakes());
        drop(current_guard);
        assert!(!current.is_executing());
    }

    #[test]
    fn a_foreign_wake_cannot_create_or_access_an_owner_slot() {
        let (_registration, owner) = ThreadRegistration::<TestContext>::new(Waker::noop().clone(), PanicPolicy::default(), None);
        let wake = owner.wake().clone();
        std::thread::spawn(move || {
            assert!(ThreadRegistration::<TestContext>::with_owner(&wake, ExecutorShared::has_wakes).is_none());
            TestContext::key().with(|context| assert!(context.executor_slot().state.get().is_none()));
        })
        .join()
        .unwrap();
    }

    #[test]
    fn executor_slot_debug_is_opaque() {
        let executor = crate::Executor::<TestContext>::builder().build();
        let rendered = TestContext::key().with(|context| format!("{:?}", context.executor_slot()));
        assert_eq!(rendered, "ExecutorSlot { .. }");
        drop(executor);
    }
}
