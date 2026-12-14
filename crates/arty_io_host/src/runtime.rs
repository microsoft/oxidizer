// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use std::any::{Any, TypeId};
use std::fmt;
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::task::Waker;

use arty_io_core::{DriverError, DriverRole, IoContext};
use foldhash::HashMap;
use observed::Sink;
use thread_aware_core::{Thread, ThreadAware};

use crate::{ContextError, DriverHost};

pub(crate) struct Resolution<C>
where
    C: IoContext,
{
    pub(crate) context: C,
    pub(crate) role: DriverRole,
    pub(crate) initialization: DriverInitializationGuard,
}

trait ErasedContext: Send {
    fn clone_context(&self) -> Box<dyn Any>;

    #[cfg(test)]
    fn as_any(&self) -> &dyn Any;
}

/// Erases the concrete context stored in a registration slot.
struct NeutralContext<C>(C);

impl<C> ErasedContext for NeutralContext<C>
where
    C: IoContext,
{
    fn clone_context(&self) -> Box<dyn Any> {
        Box::new(self.0.clone())
    }

    #[cfg(test)]
    fn as_any(&self) -> &dyn Any {
        &self.0
    }
}

/// Owns the thread-neutral context that worker-local contexts clone from.
struct RegisteredContext {
    /// The value is absent while one caller performs a potentially panicking clone.
    context: Mutex<Option<Box<dyn ErasedContext>>>,
    /// Wakes a caller after a borrowed context becomes available again.
    context_available: Condvar,
    /// Signals tests after a caller starts waiting to borrow the context.
    #[cfg(test)]
    wait_hook: Option<Arc<dyn Fn() + Send + Sync>>,
}

impl RegisteredContext {
    fn clone_context<C>(&self) -> C
    where
        C: IoContext,
    {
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
        let access = RegisteredContextAccess {
            registered: self,
            context: Some(context),
        };
        *access
            .context
            .as_ref()
            .expect("the access guard owns its context until it drops")
            .clone_context()
            .downcast::<C>()
            .expect("I/O contexts are stored under their own TypeId")
    }
}

/// Returns a borrowed registered context after cloning, including on unwind.
struct RegisteredContextAccess<'a> {
    registered: &'a RegisteredContext,
    context: Option<Box<dyn ErasedContext>>,
}

impl Drop for RegisteredContextAccess<'_> {
    // #[gamma::skip(fn_value.unit, tag = "timeout", reason = "Omitting context restoration permanently blocks callers waiting to clone the registered context.")]
    fn drop(&mut self) {
        let context = self
            .context
            .take()
            .expect("the access guard returns the borrowed registered context exactly once");
        let mut registered = self
            .registered
            .context
            .lock()
            .expect("registered contexts are returned without holding their lock");
        assert!(
            registered.replace(context).is_none(),
            "an active access guard is the only owner of a borrowed registered context"
        );
        drop(registered);
        // #[gamma::skip(stmt.delete_call, tag = "timeout", reason = "A contending clone waits indefinitely if restoration does not wake it.")]
        self.registered.context_available.notify_one();
    }
}

/// Describes the initialization state of one registered context type.
enum SlotPhase {
    Uninitialized,
    Initializing,
    Unavailable,
    Ready { context: Arc<RegisteredContext>, role: DriverRole },
}

/// Stores the state and failure checked by every context waiter.
struct SlotState {
    phase: SlotPhase,
    failed: Option<Arc<str>>,
}

/// Serializes construction and publication of one runtime context type.
///
/// Registry and slot state can be locked together only in registry-then-slot
/// order. This order makes runtime failure and context publication observe one
/// consistent registration order without holding either lock across user code.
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
            "a successful publication disarms its initialization guard after releasing the state lock"
        );
        // #[gamma::skip(stmt.delete_assign, tag = "timeout", reason = "Leaving the slot in initialization blocks concurrent waiters forever.")]
        state.phase = SlotPhase::Unavailable;
        drop(state);
        // #[gamma::skip(stmt.delete_call, tag = "timeout", reason = "Waiters cannot observe the unavailable state unless initialization notifies them.")]
        self.0.state_changed.notify_all();
    }
}

impl InitAttemptGuard<'_> {
    // This guard drops after its caller releases the state and registry locks.
    fn disarm(self) {
        std::mem::forget(self);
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
    /// Set when the first successful context construction claims the primary role.
    has_primary: bool,
    failure: Option<Arc<str>>,
}

impl Registry {
    fn check(&self) -> Result<(), DriverError> {
        match &self.failure {
            Some(message) => Err(DriverError::from_message(message.as_ref())),
            None => Ok(()),
        }
    }
}

/// Shares thread-neutral I/O contexts across one Arty runtime.
///
/// This type supports the unstable Arty runtime. For applications and
/// libraries, use `arty` instead of depending on this crate directly.
///
/// The first context type the runtime successfully registers gets the primary
/// role. Each later type gets the secondary role. A context type can initialize
/// only once. If its options provider returns an error, that context type stays
/// unavailable for the runtime's lifetime. That context type does not claim the
/// primary role, and the runtime continues serving other context types and
/// tasks.
///
/// Once options are available, the runtime commits to providing that I/O
/// service. Failure to create a worker's driver or operate an existing driver
/// is therefore fatal to the runtime.
///
/// A worker-local [`DriverHost`](crate::DriverHost) creates a driver when it
/// first requests a context type.
#[derive(Clone)]
pub struct IoRuntime {
    registry: Arc<Mutex<Registry>>,
    sink: Sink,
    #[cfg(test)]
    resolution_hook: Option<Arc<dyn Fn(TypeId) + Send + Sync>>,
    #[cfg(test)]
    waiter_hook: Option<Arc<dyn Fn(TypeId) + Send + Sync>>,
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

        // This mutex protects the one initialization attempt and the
        // published context. Its condition variable wakes waiters only
        // when initialization publishes or closes that state.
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
        if let Some(message) = &state.failed {
            return Err(ContextError::Driver(DriverError::from_message(message.as_ref())));
        }
        match &state.phase {
            SlotPhase::Ready { context, role } => {
                let context = Arc::clone(context);
                let role = *role;
                drop(state);
                return Ok(Resolution {
                    context: context.clone_context::<C>(),
                    role,
                    initialization,
                });
            }
            SlotPhase::Uninitialized => state.phase = SlotPhase::Initializing,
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
        let registered = Arc::new(RegisteredContext {
            // #[gamma::skip(option.some_to_none, tag = "timeout", reason = "Publishing no context makes the initializer and concurrent waiters wait forever for a value that cannot be returned.")]
            context: Mutex::new(Some(Box::new(NeutralContext(context)))),
            context_available: Condvar::new(),
            #[cfg(test)]
            wait_hook: None,
        });

        // Holding the registry through the slot update prevents failure from
        // being recorded between its check and context publication. The
        // registry-then-slot order matches fail(); neither lock is held across
        // user code.
        let mut registry = self.registry();
        if let Err(error) = registry.check() {
            // Release the registry before the initialization guard acquires
            // slot.state and records that Arty will not retry.
            drop(registry);
            return Err(ContextError::Driver(error));
        }
        let mut state = slot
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
        state.phase = SlotPhase::Ready {
            context: Arc::clone(&registered),
            role,
        };
        // The state and registry locks must be released before `Drop` can run.
        // A failed disarm then records unavailability without re-locking either
        // mutex on this thread.
        drop(state);
        drop(registry);
        attempt.disarm();
        // #[gamma::skip(stmt.delete_call, tag = "timeout", reason = "Concurrent waiters remain blocked if Ready publication does not wake them.")]
        slot.state_changed.notify_all();

        Ok(Resolution {
            context: registered.clone_context::<C>(),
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

    pub(crate) fn fail(&self, error: &DriverError) {
        // DriverError formatting can run user-defined code, so complete it
        // before acquiring synchronization state.
        let formatted: Arc<str> = Arc::from(error.to_string());
        let mut registry = self.registry();
        let message = Arc::clone(registry.failure.get_or_insert_with(|| Arc::clone(&formatted)));

        // Lock each slot while still holding the registry so no resolver can
        // check registry.failure and then publish Ready between the check and
        // this failure update. User code never runs under the lock pair.
        for slot in registry.contexts.values() {
            let mut state = slot
                .state
                .lock()
                .expect("slot state remains valid because user code never runs under its lock");
            // #[gamma::skip(stmt.delete_call, tag = "timeout", reason = "Waiters cannot observe a fatal failure if the slot never records the registry failure message.")]
            state.failed.get_or_insert_with(|| Arc::clone(&message));
            // #[gamma::skip(stmt.delete_call, tag = "timeout", reason = "Resolvers wait forever if a fatal runtime failure does not wake them.")]
            slot.state_changed.notify_all();
            drop(state);
        }
        drop(registry);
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

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    // The public API cannot pause both resolutions between finding a slot and starting initialization.
    #[test]
    fn resolve_context_preserves_prior_registry_failure_without_panicking() {
        let runtime = IoRuntime::new(Sink::noop());
        runtime.fail(&DriverError::from_message("prior registry failure"));
        let error = runtime
            .resolve_context::<TestContext, std::convert::Infallible>(|| Ok(()))
            .err()
            .unwrap();
        assert_eq!(error.to_string(), "prior registry failure");
    }

    use std::any::TypeId;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, Barrier, Condvar, Mutex, mpsc};

    use arty_io_core::{Driver, DriverError, DriverOptions, DriverRole, IoContext};
    use observed::Sink;
    use thread_aware_core::{Thread, ThreadAware};

    use super::{ContextError, IoRuntime, NeutralContext, RegisteredContext, SlotPhase};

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

    struct BlockingCloneState {
        started: Mutex<Option<mpsc::Sender<()>>>,
        release: (Mutex<bool>, Condvar),
    }

    struct BlockingCloneContext {
        state: Arc<BlockingCloneState>,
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

    impl Clone for CloneTrackingContext {
        fn clone(&self) -> Self {
            Self {
                is_original: false,
                was_cloned_from_original: self.is_original,
            }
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

        let first_runtime = runtime.clone();
        let first = std::thread::spawn({
            let provider_calls = Arc::clone(&provider_calls);
            move || {
                first_runtime
                    .resolve_context::<TestContext, std::convert::Infallible>(move || {
                        provider_calls.fetch_add(1, Ordering::SeqCst);
                        Ok(())
                    })
                    .unwrap()
            }
        });
        let second = std::thread::spawn({
            let provider_calls = Arc::clone(&provider_calls);
            move || {
                runtime
                    .resolve_context::<TestContext, std::convert::Infallible>(move || {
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
    fn options_failure_marks_context_unavailable_without_claiming_primary() {
        let runtime = IoRuntime::new(Sink::noop());
        let provider_calls = Arc::new(AtomicUsize::new(0));
        let retry_provider_calls = Arc::clone(&provider_calls);

        let Err(failure) = runtime.resolve_context::<TestContext, std::io::Error>(|| Err(std::io::Error::other("options failed"))) else {
            panic!("the options provider must fail");
        };
        assert!(matches!(failure, ContextError::Options(_)));
        assert_eq!(failure.to_string(), "options failed");

        let second = runtime
            .resolve_context::<SecondContext, std::convert::Infallible>(|| Ok(()))
            .unwrap();
        assert_eq!(second.role, DriverRole::Primary);

        let retry = runtime
            .resolve_context::<TestContext, std::convert::Infallible>(move || {
                retry_provider_calls.fetch_add(1, Ordering::SeqCst);
                Ok(())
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
            .resolve_context::<TestContext, std::io::Error>(|| Err(std::io::Error::other("options failed")))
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

        let lookup = std::thread::spawn({
            let runtime = runtime.clone();
            let provider_calls = Arc::clone(&provider_calls);
            move || {
                runtime.resolve_context::<TestContext, std::convert::Infallible>(move || {
                    provider_calls.fetch_add(1, Ordering::SeqCst);
                    Ok(())
                })
            }
        });
        paused_rx.recv().unwrap();
        runtime.fail(&DriverError::from_message("fatal failure after registry check"));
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

        let lookup = std::thread::spawn({
            let runtime = runtime.clone();
            let provider_calls = Arc::clone(&provider_calls);
            move || {
                runtime.resolve_context::<TestContext, std::convert::Infallible>(move || {
                    provider_calls.fetch_add(1, Ordering::SeqCst);
                    Ok(())
                })
            }
        });
        initializing_rx.recv().unwrap();
        runtime.fail(&DriverError::from_message("failed during initialization"));
        release_tx.send(()).unwrap();

        let error = lookup.join().unwrap().err().unwrap();
        assert!(matches!(error, ContextError::Driver(_)));
        assert_eq!(error.to_string(), "failed during initialization");
        assert_eq!(provider_calls.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn is_unavailable_returns_fatal_runtime_error() {
        let runtime = IoRuntime::new(Sink::noop());
        runtime.fail(&DriverError::from_message("fatal availability failure"));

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

        let first = std::thread::spawn({
            let runtime = runtime.clone();
            move || match runtime.resolve_context::<TestContext, std::io::Error>(move || {
                started_tx.send(()).unwrap();
                release_rx.recv().unwrap();
                Err(std::io::Error::other("options failed"))
            }) {
                Ok(_) => panic!("the options provider must fail"),
                Err(error) => error,
            }
        });
        started_rx.recv().unwrap();

        let provider_calls = Arc::new(AtomicUsize::new(0));
        let waiter_provider_calls = Arc::clone(&provider_calls);
        let second_runtime = runtime.clone();
        let second = std::thread::spawn(move || {
            second_runtime.resolve_context::<TestContext, std::convert::Infallible>(move || {
                waiter_provider_calls.fetch_add(1, Ordering::SeqCst);
                Ok(())
            })
        });
        waiting_rx.recv().unwrap();
        release_tx.send(()).unwrap();

        assert!(matches!(first.join().unwrap(), ContextError::Options(_)));
        assert!(matches!(second.join().unwrap(), Err(ContextError::Unavailable)));
        assert_eq!(provider_calls.load(Ordering::SeqCst), 0);

        let second_context = runtime
            .resolve_context::<SecondContext, std::convert::Infallible>(|| Ok(()))
            .unwrap();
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

        let first = std::thread::spawn({
            let runtime = runtime.clone();
            move || {
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || {
                    let _ = runtime.resolve_context::<TestContext, std::convert::Infallible>(move || {
                        started_tx.send(()).unwrap();
                        release_rx.recv().unwrap();
                        panic!("options provider panicked")
                    });
                }))
            }
        });
        started_rx.recv().unwrap();

        let provider_calls = Arc::new(AtomicUsize::new(0));
        let waiter_provider_calls = Arc::clone(&provider_calls);
        let second_runtime = runtime.clone();
        let second = std::thread::spawn(move || {
            second_runtime.resolve_context::<TestContext, std::convert::Infallible>(move || {
                waiter_provider_calls.fetch_add(1, Ordering::SeqCst);
                Ok(())
            })
        });
        waiting_rx.recv().unwrap();
        release_tx.send(()).unwrap();

        assert!(first.join().unwrap().is_err());
        assert!(matches!(second.join().unwrap(), Err(ContextError::Unavailable)));
        assert_eq!(provider_calls.load(Ordering::SeqCst), 0);
        assert!(matches!(
            runtime.resolve_context::<TestContext, std::convert::Infallible>(|| Ok(())),
            Err(ContextError::Unavailable)
        ));

        let second_context = runtime
            .resolve_context::<SecondContext, std::convert::Infallible>(|| Ok(()))
            .unwrap();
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

        let first = std::thread::spawn({
            let runtime = runtime.clone();
            move || {
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || {
                    let _ = runtime.resolve_context::<ConstructorPanicContext, std::convert::Infallible>(move || {
                        started_tx.send(()).unwrap();
                        release_rx.recv().unwrap();
                        Ok(())
                    });
                }))
            }
        });
        started_rx.recv().unwrap();

        let provider_calls = Arc::new(AtomicUsize::new(0));
        let second = std::thread::spawn({
            let runtime = runtime.clone();
            let provider_calls = Arc::clone(&provider_calls);
            move || {
                runtime.resolve_context::<ConstructorPanicContext, std::convert::Infallible>(move || {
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
            runtime.resolve_context::<ConstructorPanicContext, std::convert::Infallible>(|| Ok(())),
            Err(ContextError::Unavailable)
        ));

        let second_context = runtime
            .resolve_context::<SecondContext, std::convert::Infallible>(|| Ok(()))
            .unwrap();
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

        let first = std::thread::spawn({
            let runtime = runtime.clone();
            move || {
                runtime.resolve_context::<TestContext, std::convert::Infallible>(move || {
                    started_tx.send(()).unwrap();
                    release_rx.recv().unwrap();
                    Ok(())
                })
            }
        });
        started_rx.recv().unwrap();

        let second = std::thread::spawn({
            let runtime = runtime.clone();
            move || runtime.resolve_context::<TestContext, std::convert::Infallible>(|| Ok(()))
        });
        waiting_rx.recv().unwrap();

        runtime.fail(&DriverError::from_message("fatal runtime failure"));
        let waiter_error = second.join().unwrap().err().unwrap();
        assert_eq!(waiter_error.to_string(), "fatal runtime failure");

        release_tx.send(()).unwrap();
        let initializer_error = first.join().unwrap().err().unwrap();
        assert_eq!(initializer_error.to_string(), "fatal runtime failure");
    }

    #[test]
    fn registered_context_keeps_original_and_workers_receive_clones() {
        let runtime = IoRuntime::new(Sink::noop());

        let first = runtime
            .resolve_context::<CloneTrackingContext, std::convert::Infallible>(|| Ok(()))
            .unwrap();
        assert!(!first.context.is_original);
        assert!(first.context.was_cloned_from_original);
        drop(first);

        let second = runtime
            .resolve_context::<CloneTrackingContext, std::convert::Infallible>(|| Ok(()))
            .unwrap();
        assert!(!second.context.is_original);
        assert!(second.context.was_cloned_from_original);

        let slot = {
            let registry = runtime.registry();
            Arc::clone(registry.contexts.get(&TypeId::of::<CloneTrackingContext>()).unwrap())
        };
        let registered = {
            let state = slot.state.lock().unwrap();
            let SlotPhase::Ready { context, .. } = &state.phase else {
                panic!("the constructed context must be ready");
            };
            Arc::clone(context)
        };
        let stored_context = registered.context.lock().unwrap();
        let original = stored_context
            .as_ref()
            .unwrap()
            .as_any()
            .downcast_ref::<CloneTrackingContext>()
            .unwrap();
        assert!(original.is_original);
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
            context: Mutex::new(Some(Box::new(NeutralContext(BlockingCloneContext { state: Arc::clone(&state) })))),
            context_available: Condvar::new(),
            wait_hook: Some(Arc::new(move || wait_started_tx.send(()).unwrap())),
        });

        let first = std::thread::spawn({
            let registered = Arc::clone(&registered);
            move || registered.clone_context::<BlockingCloneContext>()
        });
        clone_started_rx.recv().unwrap();
        let second = std::thread::spawn({
            let registered = Arc::clone(&registered);
            move || registered.clone_context::<BlockingCloneContext>()
        });
        wait_started_rx.recv().unwrap();
        *state.release.0.lock().unwrap() = true;
        state.release.1.notify_all();

        first.join().unwrap();
        second.join().unwrap();
    }
}
