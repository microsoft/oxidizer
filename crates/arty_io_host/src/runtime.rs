// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use std::any::{Any, TypeId};
use std::error::Error;
use std::fmt;
use std::mem::forget;
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::task::Waker;

use arty_io_core::{DriverError, DriverRole, IoContext};
use foldhash::HashMap;
use observed::Sink;
use thread_aware_core::{Thread, ThreadAware};

use crate::{ContextError, DriverHost};

/// Shares thread-neutral I/O contexts across one Arty runtime.
///
/// This type supports the unstable Arty runtime. For applications and
/// libraries, use `arty` instead of depending on this crate directly.
///
/// The first context type whose shared context is published as ready gets the
/// primary role. Each later published type gets the secondary role. Starting
/// initialization does not reserve the primary role. A context type can
/// initialize only once. If its options provider returns an error, that context
/// type stays unavailable for the runtime's lifetime. That context type does
/// not claim the primary role, and the runtime continues serving other context
/// types and tasks.
///
/// Once options are available, the runtime commits to providing that I/O
/// service. Failure to create a worker's driver or operate an existing driver
/// is therefore fatal to the runtime.
///
/// A worker-local [`DriverHost`](crate::DriverHost) creates a driver when it
/// first requests a context type. Driver creation failure marks this shared
/// runtime failed. [`execute_cycle`](crate::DriverHost::execute_cycle) returns
/// operation errors to its caller, which owns the shutdown policy.
#[derive(Clone)]
pub struct IoRuntime {
    registry: Arc<Mutex<Registry>>,
    sink: Sink,
    #[cfg(test)]
    resolution_hook: Option<Arc<dyn Fn(TypeId) + Send + Sync>>,
    /// Runs in a condition-variable predicate after a resolver starts waiting.
    ///
    /// The hook runs under the slot-state mutex, may run multiple times, and
    /// must return promptly without re-entering the slot locks.
    #[cfg(test)]
    waiter_hook: Option<Arc<dyn Fn(TypeId) + Send + Sync>>,
    /// Runs after initialization starts and the slot lock is released.
    ///
    /// The hook runs before the fatal-failure check and options provider. It
    /// may pause the initializer to coordinate tests.
    #[cfg(test)]
    initializing_hook: Option<Arc<dyn Fn(TypeId) + Send + Sync>>,
}

impl fmt::Debug for IoRuntime {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("IoRuntime").finish_non_exhaustive()
    }
}

impl PartialEq for IoRuntime {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.registry, &other.registry)
    }
}

impl Eq for IoRuntime {}

impl IoRuntime {
    /// Creates an empty shared I/O context registry with a telemetry sink.
    #[must_use]
    pub fn new(sink: Sink) -> Self {
        Self {
            registry: Arc::new(Mutex::new(Registry::default())),
            sink,
            #[cfg(test)]
            resolution_hook: None,
            #[cfg(test)]
            waiter_hook: None,
            #[cfg(test)]
            initializing_hook: None,
        }
    }

    /// Creates a driver host for the current Arty worker.
    ///
    /// `thread` must identify the worker that calls this method. Before it
    /// creates the host, the runtime relocates its worker-local telemetry state
    /// to that thread.
    ///
    /// # Errors
    ///
    /// Returns an error if `thread` does not identify the current thread.
    pub fn driver_host(mut self, thread: Thread, owner_waker: Waker) -> Result<DriverHost, DriverError> {
        if thread.id() != std::thread::current().id() {
            return Err(DriverError::from_message(
                "I/O driver host must be created on the worker identified by its thread coordinate",
            ));
        }
        // #[gamma::skip(stmt.delete_call, reason = "Sink's only field has thread_aware(skip), so its derived relocation is a no-op.")]
        self.sink.relocate(None, &thread);
        Ok(DriverHost::new(self, thread, owner_waker))
    }

    /// Resolves a context without running the options provider for a ready type.
    pub(crate) fn resolve_context<C, E>(
        &self,
        options_provider: impl FnOnce() -> Result<C::ContextOptions, E>,
    ) -> Result<Resolution<C>, ContextError<E>>
    where
        C: IoContext,
    {
        let context_type = TypeId::of::<C>();
        let slot = {
            let mut registry = self.registry();
            registry.check().map_err(ContextError::Driver)?;
            Arc::clone(
                registry
                    .contexts
                    .entry(context_type)
                    .or_insert_with(|| Arc::new(ContextSlot::new())),
            )
        };
        #[cfg(test)]
        if let Some(hook) = &self.resolution_hook {
            hook(context_type);
        }
        let initialization = slot.begin_initialization().map_err(ContextError::Driver)?;

        // This mutex protects the one initialization attempt and the published
        // context. The predicate also exits for a fatal runtime failure,
        // which notifies waiters without changing the slot phase. The
        // ContextSlot protocol comment explains this lock and wakeup order.
        let state = slot
            .state
            .lock()
            .expect("slot state remains valid because user code never runs under its lock");
        let mut state = slot
            .state_changed
            .wait_while(state, |state| {
                let initializing = matches!(state.phase, SlotPhase::Initializing);
                #[cfg(test)]
                if initializing
                    && state.failed.is_none()
                    && let Some(hook) = &self.waiter_hook
                {
                    hook(context_type);
                }
                // #[gamma::skip(logical.and_remove_left, tag = "timeout", reason = "Deleting the left operand leaves `state.failed.is_none()` and blocks the first healthy initializer.")]
                // #[gamma::skip(logical.and_remove_right, tag = "timeout", reason = "Deleting the right operand leaves `initializing` and keeps a waiter asleep after a fatal failure.")]
                // #[gamma::skip(logical.and_to_or, tag = "timeout", reason = "Replacing `&&` with `||` blocks the first healthy initializer.")]
                initializing && state.failed.is_none()
            })
            .expect("slot state remains valid after a condition-variable wait");
        if let Some(error) = &state.failed {
            return Err(ContextError::Driver(shared_driver_error(error)));
        }
        match &state.phase {
            SlotPhase::Ready { context, role } => {
                let context = Arc::clone(context)
                    .downcast::<RegisteredContext<C>>()
                    .expect("I/O contexts are stored under their own TypeId");
                let role = *role;
                drop(state);
                return Ok(Resolution {
                    context: context.clone_context(),
                    role,
                    initialization,
                });
            }
            SlotPhase::Uninitialized => state.phase = SlotPhase::Initializing,
            // `wait_while` exits while initializing only after `state.failed`
            // becomes set, which returned above. Only unavailable can reach here.
            SlotPhase::Initializing | SlotPhase::Unavailable => return Err(ContextError::Unavailable),
        }
        drop(state);

        // This guard permanently closes the slot if initialization returns or
        // unwinds. It is disarmed after Ready becomes visible.
        let attempt = InitAttemptGuard(&slot);
        #[cfg(test)]
        if let Some(hook) = &self.initializing_hook {
            hook(context_type);
        }
        self.check_failed().map_err(ContextError::Driver)?;
        let options = options_provider().map_err(ContextError::Options)?;
        let context = C::new(options);
        let registered = Arc::new(RegisteredContext::<C> {
            // #[gamma::skip(option.some_to_none, tag = "timeout", reason = "Publishing no context makes the initializer and concurrent waiters wait forever for a value that cannot be returned.")]
            context: Mutex::new(Some(context)),
            context_available: Condvar::new(),
            #[cfg(test)]
            wait_hook: None,
        });
        let role = attempt
            .publish(self, Arc::<RegisteredContext<C>>::clone(&registered))
            .map_err(ContextError::Driver)?;

        Ok(Resolution {
            context: registered.clone_context(),
            role,
            initialization,
        })
    }

    pub(crate) fn check_failed(&self) -> Result<(), DriverError> {
        self.registry().check()
    }

    /// Reports whether `C` is unavailable for this runtime.
    pub(crate) fn is_unavailable<C>(&self) -> Result<bool, DriverError>
    where
        C: IoContext,
    {
        let registry = self.registry();
        registry.check()?;
        let Some(slot) = registry.contexts.get(&TypeId::of::<C>()) else {
            return Ok(false);
        };
        let state = slot
            .state
            .lock()
            .expect("slot state remains valid because user code never runs under its lock");
        // `registry.check()` above and this slot read share the registry lock.
        // `fail()` records every slot failure while holding that same lock, so
        // a checked registry cannot contain a failed slot.
        Ok(matches!(state.phase, SlotPhase::Unavailable))
    }

    pub(crate) fn fail(&self, error: DriverError) -> DriverError {
        let mut registry = self.registry();
        if registry.failure.is_some() {
            drop(registry);
            return error;
        }
        let stored = Arc::new(error);
        registry.failure = Some(Arc::clone(&stored));

        // Lock each slot while still holding the registry so no resolver can
        // check registry.failure and then publish Ready between the check and
        // this failure update. User code never runs under the lock pair.
        for slot in registry.contexts.values() {
            let mut state = slot
                .state
                .lock()
                .expect("slot state remains valid because user code never runs under its lock");
            // #[gamma::skip(stmt.delete_call, tag = "timeout", reason = "Waiters cannot observe a fatal failure if the slot never records the registry failure message.")]
            state.failed.get_or_insert_with(|| Arc::clone(&stored));
            // #[gamma::skip(stmt.delete_call, tag = "timeout", reason = "Resolvers wait forever if a fatal runtime failure does not wake them.")]
            slot.state_changed.notify_all();
            drop(state);
        }
        drop(registry);
        shared_driver_error(&stored)
    }

    pub(crate) const fn sink(&self) -> &Sink {
        &self.sink
    }

    #[cfg(test)]
    fn set_resolution_hook(&mut self, hook: Arc<dyn Fn(TypeId) + Send + Sync>) {
        self.resolution_hook = Some(hook);
    }

    #[cfg(test)]
    fn set_waiter_hook(&mut self, hook: Arc<dyn Fn(TypeId) + Send + Sync>) {
        self.waiter_hook = Some(hook);
    }

    #[cfg(test)]
    fn set_initializing_hook(&mut self, hook: Arc<dyn Fn(TypeId) + Send + Sync>) {
        self.initializing_hook = Some(hook);
    }

    fn registry(&self) -> MutexGuard<'_, Registry> {
        self.registry
            .lock()
            .expect("a poisoned I/O context registry indicates a runtime invariant failure")
    }
}

pub(crate) struct Resolution<C>
where
    C: IoContext,
{
    pub(crate) context: C,
    pub(crate) role: DriverRole,
    pub(crate) initialization: DriverInitializationGuard,
}

/// Owns the thread-neutral context that worker-local contexts clone from.
struct RegisteredContext<C>
where
    C: IoContext,
{
    /// The value is absent while one caller performs a potentially panicking clone.
    context: Mutex<Option<C>>,
    /// Wakes a caller after a borrowed context becomes available again.
    context_available: Condvar,
    /// Runs in the condition-variable predicate after a caller starts waiting.
    ///
    /// The hook runs under `context`, may run multiple times, and must return
    /// promptly without requesting the registered context again.
    #[cfg(test)]
    wait_hook: Option<Arc<dyn Fn() + Send + Sync>>,
}

impl<C> RegisteredContext<C>
where
    C: IoContext,
{
    fn clone_context(&self) -> C {
        // The mutex and condition variable temporarily lend the thread-neutral
        // context to one caller. The caller clones it without holding the lock,
        // so user cloning code cannot poison this synchronization state.
        let context = {
            let context = self
                .context
                .lock()
                .expect("registered contexts are never borrowed while holding their lock");
            let mut context = self
                .context_available
                .wait_while(context, |context| {
                    #[cfg(test)]
                    if context.is_none()
                        && let Some(hook) = &self.wait_hook
                    {
                        hook();
                    }
                    // #[gamma::skip(option.is_none_to_is_some, tag = "timeout", reason = "Waiting while the registered context is present blocks the first clone forever, and no caller can later return it.")]
                    context.is_none()
                })
                .expect("registered contexts remain available after condition-variable waits");
            context
                .take()
                .expect("wait_while returns only after the registered context is available")
        };
        let access = RegisteredContextAccess::<C> {
            registered: self,
            context: Some(context),
        };
        access
            .context
            .as_ref()
            .expect("the access guard owns its context until it drops")
            .clone()
    }
}

/// Returns a borrowed registered context after cloning, including on unwind.
struct RegisteredContextAccess<'a, C>
where
    C: IoContext,
{
    registered: &'a RegisteredContext<C>,
    context: Option<C>,
}

impl<C> Drop for RegisteredContextAccess<'_, C>
where
    C: IoContext,
{
    // #[gamma::skip(fn_value.unit, tag = "timeout", reason = "Omitting context restoration permanently blocks callers waiting to clone the registered context.")]
    fn drop(&mut self) {
        let context = self
            .context
            .take()
            .expect("the access guard returns the borrowed registered context exactly once");
        let displaced = {
            let mut registered = self
                .registered
                .context
                .lock()
                .expect("registered contexts are returned without holding their lock");
            registered.replace(context)
        };
        assert!(
            displaced.is_none(),
            "an active access guard is the only owner of a borrowed registered context"
        );
        // #[gamma::skip(stmt.delete_call, tag = "timeout", reason = "A contending clone waits indefinitely if restoration does not wake it.")]
        self.registered.context_available.notify_one();
    }
}

/// Describes the initialization state of one registered context type.
enum SlotPhase {
    Uninitialized,
    Initializing,
    Unavailable,
    Ready {
        context: Arc<dyn Any + Send + Sync>,
        role: DriverRole,
    },
}

/// Stores the state and failure checked by every context waiter.
struct SlotState {
    phase: SlotPhase,
    /// The slot-local copy of the first fatal registry failure.
    failed: Option<Arc<DriverError>>,
}

/// Serializes construction and publication of one runtime context type.
///
/// One attempt moves a slot from `Uninitialized` through `Initializing`.
/// Options construction and user callbacks run outside the locks. Publication
/// runs under the registry lock and then the slot state lock. Successful
/// publication moves the slot to `Ready` and claims the first published role as
/// primary. An abandoned attempt closes the slot as `Unavailable` and wakes
/// its waiters.
///
/// Registry and slot state can be locked together only in registry-then-slot
/// order. Publication and fatal failure therefore observe one consistent
/// registration order. Fatal failure records an error in the registry and each
/// existing slot, then wakes slot waiters without changing the phase. A waiter
/// checks that error before interpreting the phase.
///
/// Ready contexts use a separate borrow protocol. One caller owns the original
/// thread-neutral context while cloning; user clone code and the context's
/// destructor run outside the synchronization lock. Unwind restores the
/// original and wakes the next clone borrower. No registry or slot lock is held
/// across user code.
struct ContextSlot {
    state: Mutex<SlotState>,
    state_changed: Condvar,
    initializing_threads: Mutex<Vec<std::thread::ThreadId>>,
}

impl ContextSlot {
    fn new() -> Self {
        Self {
            state: Mutex::new(SlotState {
                phase: SlotPhase::Uninitialized,
                failed: None,
            }),
            state_changed: Condvar::new(),
            initializing_threads: Mutex::new(Vec::new()),
        }
    }

    fn begin_initialization(self: &Arc<Self>) -> Result<DriverInitializationGuard, DriverError> {
        let thread = std::thread::current().id();
        let mut initializing_threads = self
            .initializing_threads
            .lock()
            .expect("a poisoned I/O context initializer indicates a runtime invariant failure");
        if
        // #[gamma::skip(cond.always_false, tag = "timeout", reason = "November 4 campaign: this mutation exceeded the test timeout")]
        initializing_threads.contains(&thread) {
            return Err(DriverError::from_message(
                "I/O context retrieval cannot reenter initialization of the same context type on one thread",
            ));
        }
        initializing_threads.push(thread);
        drop(initializing_threads);
        Ok(DriverInitializationGuard {
            slot: Arc::clone(self),
            thread,
        })
    }
}

/// Prevents another initialization when the current one returns or unwinds.
struct InitAttemptGuard<'a>(&'a ContextSlot);

impl Drop for InitAttemptGuard<'_> {
    // #[gamma::skip(fn_value.unit, tag = "timeout", reason = "Omitting the failure transition leaves concurrent context waiters blocked in initialization.")]
    fn drop(&mut self) {
        let mut state = self
            .0
            .state
            .lock()
            .expect("slot state remains valid because this guard records the terminal state");
        debug_assert!(
            matches!(state.phase, SlotPhase::Initializing),
            "successful publication consumes the initialization guard"
        );
        // #[gamma::skip(stmt.delete_assign, tag = "timeout", reason = "Leaving the slot in initialization blocks concurrent waiters forever.")]
        state.phase = SlotPhase::Unavailable;
        drop(state);
        // #[gamma::skip(stmt.delete_call, tag = "timeout", reason = "Waiters cannot observe the unavailable state unless initialization notifies them.")]
        self.0.state_changed.notify_all();
    }
}

impl InitAttemptGuard<'_> {
    /// Publishes a ready context and consumes the initialization guard.
    ///
    /// The registry-to-slot lock order serializes this transaction with
    /// runtime failure. No callback runs while either lock is held.
    fn publish(self, runtime: &IoRuntime, registered: Arc<dyn Any + Send + Sync>) -> Result<DriverRole, DriverError> {
        let mut registry = runtime.registry();
        if let Err(error) = registry.check() {
            drop(registry);
            return Err(error);
        }
        let mut state = self
            .0
            .state
            .lock()
            .expect("slot state remains valid because user code never runs under its lock");
        let role = if registry.has_primary {
            DriverRole::Secondary
        } else {
            registry.has_primary = true;
            DriverRole::Primary
        };
        // #[gamma::skip(stmt.delete_assign, tag = "timeout", reason = "Concurrent waiters remain blocked if the slot stays in initialization.")]
        state.phase = SlotPhase::Ready { context: registered, role };
        drop(state);
        drop(registry);
        let slot = self.0;
        forget(self);
        // #[gamma::skip(stmt.delete_call, tag = "timeout", reason = "Concurrent waiters remain blocked if Ready publication does not wake them.")]
        slot.state_changed.notify_all();
        Ok(role)
    }
}

/// Rejects same-thread reentry while one context request initializes a driver.
pub(crate) struct DriverInitializationGuard {
    slot: Arc<ContextSlot>,
    thread: std::thread::ThreadId,
}

impl Drop for DriverInitializationGuard {
    fn drop(&mut self) {
        let mut initializing_threads = self
            .slot
            .initializing_threads
            .lock()
            .expect("a poisoned I/O context initializer indicates a runtime invariant failure");
        let index = initializing_threads
            .iter()
            .position(|thread| *thread == self.thread)
            .expect("an I/O initialization guard removes its registered thread");
        initializing_threads.swap_remove(index);
    }
}

#[derive(Default)]
/// Tracks completed registrations, primary ownership, and runtime failure.
///
/// The registry lock is the outer lock for any operation that also locks a
/// [`ContextSlot`]'s state. No registry or slot state lock is held while user
/// options, construction, formatting, or context cloning code runs.
struct Registry {
    contexts: HashMap<TypeId, Arc<ContextSlot>>,
    /// Set when the first successfully published context claims the primary role.
    has_primary: bool,
    /// Stores the first fatal failure for all current and future waiters.
    failure: Option<Arc<DriverError>>,
}

impl Registry {
    fn check(&self) -> Result<(), DriverError> {
        self.failure
            .as_ref()
            .map_or_else(|| Ok(()), |error| Err(shared_driver_error(error)))
    }
}

/// Preserves a fatal driver's source through shared runtime errors.
#[derive(Debug)]
struct SharedDriverError(Arc<DriverError>);

impl fmt::Display for SharedDriverError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(&self.0, f)
    }
}

impl Error for SharedDriverError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        self.0.source()
    }
}

/// Creates an error value that retains the first fatal driver's source.
fn shared_driver_error(error: &Arc<DriverError>) -> DriverError {
    DriverError::from_source(SharedDriverError(Arc::clone(error)))
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    // The public API cannot pause both resolutions between finding a slot and starting initialization.
    #[test]
    fn resolve_context_preserves_prior_registry_failure_without_panicking() {
        let runtime = IoRuntime::new(Sink::noop());
        _ = runtime.fail(DriverError::from_message("prior registry failure"));
        let error = runtime.resolve_context::<TestContext, Infallible>(|| Ok(())).err().unwrap();
        assert_eq!(error.to_string(), "prior registry failure");
    }

    use std::any::TypeId;
    use std::convert::Infallible;
    use std::error::Error as StdError;
    use std::io::Error as StdIoError;
    use std::panic::{AssertUnwindSafe, catch_unwind};
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, Barrier, Condvar, Mutex, mpsc};
    use std::thread::spawn;

    use arty_io_core::{Driver, DriverError, DriverOptions, DriverRole, IoContext};
    use observed::Sink;
    use thread_aware_core::{Thread, ThreadAware};

    use super::RegisteredContext;
    use crate::{ContextError, IoRuntime};

    fn assert_error_chain_contains_io(error: &(dyn StdError + 'static), expected: &str) {
        // Intentional implementation-detail check: verify runtime wrappers do not drop the first I/O cause.
        let mut source = error.source();
        let mut found = false;
        while let Some(error) = source {
            if let Some(error) = error.downcast_ref::<StdIoError>() {
                assert_eq!(error.to_string(), expected);
                found = true;
                break;
            }
            source = error.source();
        }
        assert!(found, "error chain did not retain the expected I/O error");
    }

    #[derive(Clone)]
    struct TestContext;

    #[derive(Clone)]
    struct SecondContext;

    #[derive(Clone)]
    struct ConstructorPanicContext;

    struct CloneTrackingContext {
        is_original: bool,
        was_cloned_from_original: bool,
    }

    impl Clone for CloneTrackingContext {
        fn clone(&self) -> Self {
            Self {
                is_original: false,
                was_cloned_from_original: self.is_original,
            }
        }
    }

    impl ThreadAware for CloneTrackingContext {
        fn relocate(&mut self, _source: Option<&Thread>, _destination: &Thread) {}
    }

    impl IoContext for CloneTrackingContext {
        type ContextOptions = ();
        type Driver = TestDriver;

        fn new((): Self::ContextOptions) -> Self {
            Self {
                is_original: true,
                was_cloned_from_original: false,
            }
        }

        fn driver(&mut self, _options: DriverOptions) -> Result<Self::Driver, DriverError> {
            Ok(TestDriver)
        }
    }

    struct BlockingCloneState {
        started: Mutex<Option<mpsc::Sender<()>>>,
        release: (Mutex<bool>, Condvar),
    }

    struct BlockingCloneContext {
        state: Arc<BlockingCloneState>,
    }

    /// Coordinates one clone panic followed by a successful waiting clone.
    struct BlockingPanicCloneState {
        started: mpsc::Sender<()>,
        released: Mutex<bool>,
        released_changed: Condvar,
        did_panic: std::sync::atomic::AtomicBool,
    }

    /// Exercises restoration when cloning the borrowed original unwinds.
    struct BlockingPanicCloneContext {
        state: Arc<BlockingPanicCloneState>,
    }

    impl Clone for BlockingCloneContext {
        fn clone(&self) -> Self {
            let started = self.state.started.lock().unwrap().take();
            if let Some(started) = started {
                started.send(()).unwrap();
                let (released, changed) = &self.state.release;
                let released = released.lock().unwrap();
                let _released = changed.wait_while(released, |released| !*released).unwrap();
            }
            Self {
                state: Arc::clone(&self.state),
            }
        }
    }

    impl ThreadAware for BlockingCloneContext {
        fn relocate(&mut self, _source: Option<&Thread>, _destination: &Thread) {}
    }

    impl IoContext for BlockingCloneContext {
        type ContextOptions = Arc<BlockingCloneState>;
        type Driver = TestDriver;

        fn new(options: Self::ContextOptions) -> Self {
            Self { state: options }
        }

        fn driver(&mut self, _options: DriverOptions) -> Result<Self::Driver, DriverError> {
            Ok(TestDriver)
        }
    }

    impl Clone for BlockingPanicCloneContext {
        fn clone(&self) -> Self {
            let released = self.state.released.lock().unwrap();
            if !*released {
                self.state.started.send(()).unwrap();
                let released = self.state.released_changed.wait_while(released, |released| !*released).unwrap();
                drop(released);
                assert!(
                    self.state.did_panic.swap(true, Ordering::AcqRel),
                    "first registered-context clone panicked"
                );
            }
            Self {
                state: Arc::clone(&self.state),
            }
        }
    }

    impl ThreadAware for BlockingPanicCloneContext {
        fn relocate(&mut self, _source: Option<&Thread>, _destination: &Thread) {}
    }

    impl IoContext for BlockingPanicCloneContext {
        type ContextOptions = Arc<BlockingPanicCloneState>;
        type Driver = TestDriver;

        fn new(options: Self::ContextOptions) -> Self {
            Self { state: options }
        }

        fn driver(&mut self, _options: DriverOptions) -> Result<Self::Driver, DriverError> {
            Ok(TestDriver)
        }
    }

    impl ThreadAware for TestContext {
        fn relocate(&mut self, _source: Option<&Thread>, _destination: &Thread) {}
    }

    impl IoContext for TestContext {
        type ContextOptions = ();
        type Driver = TestDriver;

        fn new((): Self::ContextOptions) -> Self {
            Self
        }

        fn driver(&mut self, _options: DriverOptions) -> Result<Self::Driver, DriverError> {
            Ok(TestDriver)
        }
    }

    impl ThreadAware for SecondContext {
        fn relocate(&mut self, _source: Option<&Thread>, _destination: &Thread) {}
    }

    impl IoContext for SecondContext {
        type ContextOptions = ();
        type Driver = TestDriver;

        fn new((): Self::ContextOptions) -> Self {
            Self
        }

        fn driver(&mut self, _options: DriverOptions) -> Result<Self::Driver, DriverError> {
            Ok(TestDriver)
        }
    }

    impl ThreadAware for ConstructorPanicContext {
        fn relocate(&mut self, _source: Option<&Thread>, _destination: &Thread) {}
    }

    impl IoContext for ConstructorPanicContext {
        type ContextOptions = ();
        type Driver = TestDriver;

        fn new((): Self::ContextOptions) -> Self {
            panic!("context constructor panicked")
        }

        fn driver(&mut self, _options: DriverOptions) -> Result<Self::Driver, DriverError> {
            unreachable!("a panicking context constructor never creates a driver")
        }
    }

    struct TestDriver;

    impl Driver for TestDriver {
        fn waker(&self) -> std::task::Waker {
            std::task::Waker::noop().clone()
        }

        fn execute_cycle(&mut self, _cycle: &mut arty_io_core::Cycle) -> Result<(), DriverError> {
            Ok(())
        }

        fn shutdown(self) -> Result<(), DriverError> {
            Ok(())
        }
    }

    #[test]
    fn concurrent_first_retrieval_initializes_once() {
        let provider_calls = Arc::new(AtomicUsize::new(0));
        let barrier = Arc::new(Barrier::new(3));
        let hook_barrier = Arc::clone(&barrier);
        let mut runtime = IoRuntime::new(Sink::noop());
        runtime.set_resolution_hook(Arc::new(move |context_type| {
            assert_eq!(context_type, TypeId::of::<TestContext>());
            hook_barrier.wait();
        }));

        let first = spawn({
            let runtime = runtime.clone();
            let provider_calls = Arc::clone(&provider_calls);
            move || {
                runtime
                    .resolve_context::<TestContext, Infallible>(move || {
                        provider_calls.fetch_add(1, Ordering::SeqCst);
                        Ok(())
                    })
                    .unwrap()
            }
        });
        let second = spawn({
            let runtime = runtime.clone();
            let provider_calls = Arc::clone(&provider_calls);
            move || {
                runtime
                    .resolve_context::<TestContext, Infallible>(move || {
                        provider_calls.fetch_add(1, Ordering::SeqCst);
                        Ok(())
                    })
                    .unwrap()
            }
        });
        barrier.wait();

        let _ = first.join().unwrap();
        let _ = second.join().unwrap();

        // Both joins make the options provider call count ready to read.
        assert_eq!(provider_calls.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn context_published_first_claims_primary() {
        let mut runtime = IoRuntime::new(Sink::noop());
        let (first_initializing_tx, first_initializing_rx) = mpsc::channel();
        let (release_first_tx, release_first_rx) = mpsc::channel();
        let release_first_rx = Mutex::new(release_first_rx);
        runtime.set_initializing_hook(Arc::new(move |context_type| {
            if context_type == TypeId::of::<TestContext>() {
                first_initializing_tx.send(()).unwrap();
                release_first_rx.lock().unwrap().recv().unwrap();
            }
        }));

        let first = spawn({
            let runtime = runtime.clone();
            move || runtime.resolve_context::<TestContext, Infallible>(|| Ok(()))
        });
        first_initializing_rx.recv().unwrap();
        let second = runtime.resolve_context::<SecondContext, Infallible>(|| Ok(())).unwrap();
        release_first_tx.send(()).unwrap();
        let first = first.join().unwrap().unwrap();

        assert_eq!(second.role, DriverRole::Primary);
        assert_eq!(first.role, DriverRole::Secondary);
    }

    #[test]
    fn repeated_failure_returns_new_error_without_replacing_original() {
        let runtime = IoRuntime::new(Sink::noop());
        let first = runtime.fail(DriverError::from_source(StdIoError::other("first failure")));
        assert_eq!(first.to_string(), "first failure");
        assert_error_chain_contains_io(&first, "first failure");
        let second = runtime.fail(DriverError::from_message("second failure"));
        assert_eq!(second.to_string(), "second failure");

        let stored = runtime.check_failed().unwrap_err();
        assert_eq!(stored.to_string(), "first failure");
        assert!(format!("{stored:?}").contains("first failure"));
        assert_error_chain_contains_io(&stored, "first failure");
    }

    #[test]
    fn options_failure_marks_context_unavailable_without_claiming_primary() {
        let runtime = IoRuntime::new(Sink::noop());
        let provider_calls = Arc::new(AtomicUsize::new(0));
        let Err(failure) = runtime.resolve_context::<TestContext, StdIoError>(|| Err(StdIoError::other("options failed"))) else {
            panic!("the options provider must fail");
        };
        assert!(matches!(failure, ContextError::Options(_)));
        assert_eq!(failure.to_string(), "options failed");

        let second = runtime.resolve_context::<SecondContext, Infallible>(|| Ok(())).unwrap();
        assert_eq!(second.role, DriverRole::Primary);

        let retry = runtime
            .resolve_context::<TestContext, Infallible>({
                let provider_calls = Arc::clone(&provider_calls);
                move || {
                    provider_calls.fetch_add(1, Ordering::SeqCst);
                    Ok(())
                }
            })
            .err()
            .unwrap();
        assert!(matches!(retry, ContextError::Unavailable));
        assert_eq!(provider_calls.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn fatal_failure_precedes_unavailability_after_initial_registry_check() {
        let mut runtime = IoRuntime::new(Sink::noop());
        let failure = runtime
            .resolve_context::<TestContext, StdIoError>(|| Err(StdIoError::other("options failed")))
            .err()
            .unwrap();
        assert!(matches!(failure, ContextError::Options(_)));

        let provider_calls = Arc::new(AtomicUsize::new(0));
        let (paused_tx, paused_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel();
        let release_rx = Mutex::new(release_rx);
        runtime.set_resolution_hook(Arc::new(move |context_type| {
            assert_eq!(context_type, TypeId::of::<TestContext>());
            paused_tx.send(()).unwrap();
            release_rx.lock().unwrap().recv().unwrap();
        }));

        let lookup = spawn({
            let runtime = runtime.clone();
            let provider_calls = Arc::clone(&provider_calls);
            move || {
                runtime.resolve_context::<TestContext, Infallible>(move || {
                    provider_calls.fetch_add(1, Ordering::SeqCst);
                    Ok(())
                })
            }
        });
        paused_rx.recv().unwrap();
        _ = runtime.fail(DriverError::from_message("fatal failure after registry check"));
        release_tx.send(()).unwrap();

        let error = lookup.join().unwrap().err().unwrap();
        assert!(matches!(error, ContextError::Driver(_)));
        assert_eq!(error.to_string(), "fatal failure after registry check");
        assert_eq!(provider_calls.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn failure_after_initializing_transition_prevents_options_provider() {
        let mut runtime = IoRuntime::new(Sink::noop());
        let (initializing_tx, initializing_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel();
        let release_rx = Mutex::new(release_rx);
        runtime.set_initializing_hook(Arc::new(move |context_type| {
            assert_eq!(context_type, TypeId::of::<TestContext>());
            initializing_tx.send(()).unwrap();
            release_rx.lock().unwrap().recv().unwrap();
        }));
        let provider_calls = Arc::new(AtomicUsize::new(0));

        let lookup = spawn({
            let runtime = runtime.clone();
            let provider_calls = Arc::clone(&provider_calls);
            move || {
                runtime.resolve_context::<TestContext, Infallible>(move || {
                    provider_calls.fetch_add(1, Ordering::SeqCst);
                    Ok(())
                })
            }
        });
        initializing_rx.recv().unwrap();
        _ = runtime.fail(DriverError::from_message("failed during initialization"));
        release_tx.send(()).unwrap();

        let error = lookup.join().unwrap().err().unwrap();
        assert!(matches!(error, ContextError::Driver(_)));
        assert_eq!(error.to_string(), "failed during initialization");
        assert_eq!(provider_calls.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn is_unavailable_returns_fatal_runtime_error() {
        let runtime = IoRuntime::new(Sink::noop());
        _ = runtime.fail(DriverError::from_message("fatal availability failure"));

        let error = runtime.is_unavailable::<TestContext>().err().unwrap();

        assert_eq!(error.to_string(), "fatal availability failure");
    }

    #[test]
    fn waiter_receives_unavailable_after_options_failure() {
        let mut runtime = IoRuntime::new(Sink::noop());
        let (started_tx, started_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel();
        let (waiting_tx, waiting_rx) = mpsc::channel();
        runtime.set_waiter_hook(Arc::new(move |context_type| {
            assert_eq!(context_type, TypeId::of::<TestContext>());
            waiting_tx.send(()).unwrap();
        }));

        let first = spawn({
            let runtime = runtime.clone();
            move || match runtime.resolve_context::<TestContext, StdIoError>(move || {
                started_tx.send(()).unwrap();
                release_rx.recv().unwrap();
                Err(StdIoError::other("options failed"))
            }) {
                Ok(_) => panic!("the options provider must fail"),
                Err(error) => error,
            }
        });
        started_rx.recv().unwrap();

        let provider_calls = Arc::new(AtomicUsize::new(0));
        let second = spawn({
            let runtime = runtime.clone();
            let provider_calls = Arc::clone(&provider_calls);
            move || {
                runtime.resolve_context::<TestContext, Infallible>(move || {
                    provider_calls.fetch_add(1, Ordering::SeqCst);
                    Ok(())
                })
            }
        });
        waiting_rx.recv().unwrap();
        release_tx.send(()).unwrap();

        assert!(matches!(first.join().unwrap(), ContextError::Options(_)));
        assert!(matches!(second.join().unwrap(), Err(ContextError::Unavailable)));
        assert_eq!(provider_calls.load(Ordering::SeqCst), 0);

        let second_context = runtime.resolve_context::<SecondContext, Infallible>(|| Ok(())).unwrap();
        assert_eq!(second_context.role, DriverRole::Primary);
    }

    #[test]
    fn waiter_unblocks_after_provider_panic() {
        let mut runtime = IoRuntime::new(Sink::noop());
        let (started_tx, started_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel();
        let (waiting_tx, waiting_rx) = mpsc::channel();
        runtime.set_waiter_hook(Arc::new(move |context_type| {
            assert_eq!(context_type, TypeId::of::<TestContext>());
            waiting_tx.send(()).unwrap();
        }));

        let first = spawn({
            let runtime = runtime.clone();
            move || {
                catch_unwind(AssertUnwindSafe(move || {
                    let _ = runtime.resolve_context::<TestContext, Infallible>(move || {
                        started_tx.send(()).unwrap();
                        release_rx.recv().unwrap();
                        panic!("options provider panicked")
                    });
                }))
            }
        });
        started_rx.recv().unwrap();

        let provider_calls = Arc::new(AtomicUsize::new(0));
        let second = spawn({
            let runtime = runtime.clone();
            let provider_calls = Arc::clone(&provider_calls);
            move || {
                runtime.resolve_context::<TestContext, Infallible>(move || {
                    provider_calls.fetch_add(1, Ordering::SeqCst);
                    Ok(())
                })
            }
        });
        waiting_rx.recv().unwrap();
        release_tx.send(()).unwrap();

        assert!(first.join().unwrap().is_err());
        assert!(matches!(second.join().unwrap(), Err(ContextError::Unavailable)));
        assert_eq!(provider_calls.load(Ordering::SeqCst), 0);
        assert!(matches!(
            runtime.resolve_context::<TestContext, Infallible>(|| Ok(())),
            Err(ContextError::Unavailable)
        ));

        let second_context = runtime.resolve_context::<SecondContext, Infallible>(|| Ok(())).unwrap();
        assert_eq!(second_context.role, DriverRole::Primary);
    }

    #[test]
    fn constructor_panic_marks_context_unavailable_without_claiming_primary() {
        let mut runtime = IoRuntime::new(Sink::noop());
        let (waiting_tx, waiting_rx) = mpsc::channel();
        runtime.set_waiter_hook(Arc::new(move |context_type| {
            assert_eq!(context_type, TypeId::of::<ConstructorPanicContext>());
            waiting_tx.send(()).unwrap();
        }));
        let (release_tx, release_rx) = mpsc::channel();
        let (started_tx, started_rx) = mpsc::channel();

        let first = spawn({
            let runtime = runtime.clone();
            move || {
                catch_unwind(AssertUnwindSafe(move || {
                    let _ = runtime.resolve_context::<ConstructorPanicContext, Infallible>(move || {
                        started_tx.send(()).unwrap();
                        release_rx.recv().unwrap();
                        Ok(())
                    });
                }))
            }
        });
        started_rx.recv().unwrap();

        let provider_calls = Arc::new(AtomicUsize::new(0));
        let second = spawn({
            let runtime = runtime.clone();
            let provider_calls = Arc::clone(&provider_calls);
            move || {
                runtime.resolve_context::<ConstructorPanicContext, Infallible>(move || {
                    provider_calls.fetch_add(1, Ordering::SeqCst);
                    Ok(())
                })
            }
        });
        waiting_rx.recv().unwrap();
        release_tx.send(()).unwrap();

        assert!(first.join().unwrap().is_err());
        assert!(matches!(second.join().unwrap(), Err(ContextError::Unavailable)));
        assert_eq!(provider_calls.load(Ordering::SeqCst), 0);
        assert!(matches!(
            runtime.resolve_context::<ConstructorPanicContext, Infallible>(|| Ok(())),
            Err(ContextError::Unavailable)
        ));

        let second_context = runtime.resolve_context::<SecondContext, Infallible>(|| Ok(())).unwrap();
        assert_eq!(second_context.role, DriverRole::Primary);
    }

    #[test]
    fn fatal_failure_unblocks_waiter_before_provider_returns() {
        let mut runtime = IoRuntime::new(Sink::noop());
        let (started_tx, started_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel();
        let (waiting_tx, waiting_rx) = mpsc::channel();
        runtime.set_waiter_hook(Arc::new(move |context_type| {
            assert_eq!(context_type, TypeId::of::<TestContext>());
            waiting_tx.send(()).unwrap();
        }));

        let first = spawn({
            let runtime = runtime.clone();
            move || {
                runtime.resolve_context::<TestContext, Infallible>(move || {
                    started_tx.send(()).unwrap();
                    release_rx.recv().unwrap();
                    Ok(())
                })
            }
        });
        started_rx.recv().unwrap();

        let second = spawn({
            let runtime = runtime.clone();
            move || runtime.resolve_context::<TestContext, Infallible>(|| Ok(()))
        });
        waiting_rx.recv().unwrap();

        _ = runtime.fail(DriverError::from_source(StdIoError::other("fatal runtime failure")));
        let stored_error = runtime.check_failed().unwrap_err();
        assert_error_chain_contains_io(&stored_error, "fatal runtime failure");
        let waiter_error = second.join().unwrap().err().unwrap();
        assert_eq!(waiter_error.to_string(), "fatal runtime failure");
        assert_error_chain_contains_io(&waiter_error, "fatal runtime failure");
        release_tx.send(()).unwrap();
        let initializer_error = first.join().unwrap().err().unwrap();
        assert_eq!(initializer_error.to_string(), "fatal runtime failure");
        assert_error_chain_contains_io(&initializer_error, "fatal runtime failure");
    }

    #[test]
    fn registered_context_keeps_original_and_workers_receive_clones() {
        let runtime = IoRuntime::new(Sink::noop());

        let first = runtime.resolve_context::<CloneTrackingContext, Infallible>(|| Ok(())).unwrap();
        assert!(!first.context.is_original);
        assert!(first.context.was_cloned_from_original);
        drop(first);

        let second = runtime.resolve_context::<CloneTrackingContext, Infallible>(|| Ok(())).unwrap();
        assert!(!second.context.is_original);
        assert!(second.context.was_cloned_from_original);
    }

    #[test]
    fn registered_context_waiter_receives_clone_after_borrow_returns() {
        let (clone_started_tx, clone_started_rx) = mpsc::channel();
        let (wait_started_tx, wait_started_rx) = mpsc::channel();
        let state = Arc::new(BlockingCloneState {
            started: Mutex::new(Some(clone_started_tx)),
            release: (Mutex::new(false), Condvar::new()),
        });
        let registered = Arc::new(RegisteredContext {
            context: Mutex::new(Some(BlockingCloneContext { state: Arc::clone(&state) })),
            context_available: Condvar::new(),
            wait_hook: Some(Arc::new(move || wait_started_tx.send(()).unwrap())),
        });

        let first = spawn({
            let registered = Arc::clone(&registered);
            move || registered.clone_context()
        });
        clone_started_rx.recv().unwrap();
        let second = spawn({
            let registered = Arc::clone(&registered);
            move || registered.clone_context()
        });
        wait_started_rx.recv().unwrap();
        *state.release.0.lock().unwrap() = true;
        state.release.1.notify_all();

        first.join().unwrap();
        second.join().unwrap();
    }

    #[test]
    fn registered_context_waiter_receives_clone_after_borrowing_clone_panics() {
        let (clone_started_tx, clone_started_rx) = mpsc::channel();
        let (wait_started_tx, wait_started_rx) = mpsc::channel();
        let state = Arc::new(BlockingPanicCloneState {
            started: clone_started_tx,
            released: Mutex::new(false),
            released_changed: Condvar::new(),
            did_panic: std::sync::atomic::AtomicBool::new(false),
        });
        let registered = Arc::new(RegisteredContext {
            context: Mutex::new(Some(BlockingPanicCloneContext { state: Arc::clone(&state) })),
            context_available: Condvar::new(),
            wait_hook: Some(Arc::new(move || wait_started_tx.send(()).unwrap())),
        });

        let first = spawn({
            let registered = Arc::clone(&registered);
            move || registered.clone_context()
        });
        clone_started_rx.recv().unwrap();
        let second = spawn({
            let registered = Arc::clone(&registered);
            move || registered.clone_context()
        });
        wait_started_rx.recv().unwrap();
        *state.released.lock().unwrap() = true;
        state.released_changed.notify_all();

        assert!(first.join().is_err());
        _ = second.join().unwrap();
    }
}
