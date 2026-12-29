// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use std::collections::HashSet;
use std::error::Error;
use std::fmt::{self, Display};
use std::io;
use std::pin::Pin;
use std::sync::{Arc, Mutex as StdMutex, Weak};
use std::task::{Context, Poll, Waker};
use std::thread::ThreadId;

use arty::runtime::hook::{self, HookFn, WorkerRun};
use arty::runtime::{RuntimeBuilder, RuntimeControl};
use performables::sync::mutex::Mutex;
use thread_aware::ThreadAware;
use tokio::runtime::{Handle, Runtime};

use crate::TokioHandle;

/// Tokio could not create the default runtime.
#[derive(Debug)]
struct RuntimeCreationError(io::Error);

impl Display for RuntimeCreationError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("failed to create the default Tokio runtime")
    }
}

impl Error for RuntimeCreationError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        Some(&self.0)
    }
}

enum RuntimeState {
    Uninitialized,
    Running(Runtime),
    ShutDown,
}

#[derive(Debug, Default)]
struct InstallationBarrier {
    installed: Mutex<HashSet<ThreadId>>,
    waiter: Mutex<Option<Waker>>,
}

impl InstallationBarrier {
    fn record(&self, worker: ThreadId) {
        if self.installed.lock().insert(worker) {
            self.wake();
        }
    }

    // #[gamma::skip(fn_value.bool_false, tag = "timeout", reason = "If no worker is ever acknowledged, TokioCompat waits forever.")]
    fn includes(&self, worker: ThreadId) -> bool {
        self.installed.lock().contains(&worker)
    }

    fn register(&self, waker: &Waker) {
        let replacement = waker.clone();
        let previous = self.waiter.lock().replace(replacement);
        drop(previous);
    }

    fn wake(&self) {
        let waiter = self.waiter.lock().take();
        if let Some(waiter) = waiter {
            waiter.wake();
        }
    }
}

#[derive(ThreadAware)]
struct TokioSupport {
    #[thread_aware(skip)]
    handle: Option<Handle>,
    #[thread_aware(skip)]
    owned_runtime: Option<Arc<StdMutex<RuntimeState>>>,
    #[thread_aware(skip)]
    runtime: Weak<StdMutex<RuntimeState>>,
    #[thread_aware(skip)]
    installation: Option<Weak<InstallationBarrier>>,
}

impl Clone for TokioSupport {
    fn clone(&self) -> Self {
        Self {
            handle: self.handle.clone(),
            owned_runtime: None,
            runtime: Weak::clone(&self.runtime),
            installation: self.installation.clone(),
        }
    }
}

impl Drop for TokioSupport {
    fn drop(&mut self) {
        if let Some(installation) = self.installation.as_ref().and_then(Weak::upgrade) {
            installation.wake();
        }
        let Some(owned_runtime) = self.owned_runtime.take() else {
            return;
        };
        shutdown_owned_runtime_with(&owned_runtime, Runtime::shutdown_background);
    }
}

fn shutdown_owned_runtime_with(state: &StdMutex<RuntimeState>, shutdown: impl FnOnce(Runtime)) {
    let runtime = {
        let mut state = state.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        // Publishing shutdown and taking the runtime under this mutex prevents late handles from creating a runtime.
        match std::mem::replace(&mut *state, RuntimeState::ShutDown) {
            RuntimeState::Running(runtime) => Some(runtime),
            RuntimeState::Uninitialized | RuntimeState::ShutDown => None,
        }
    };
    // Teardown callbacks may inspect state, so release the mutex before invoking them.
    if let Some(runtime) = runtime {
        shutdown(runtime);
    }
}

impl TokioSupport {
    fn new() -> Self {
        let owned_runtime = Arc::new(StdMutex::new(RuntimeState::Uninitialized));
        Self {
            handle: None,
            runtime: Arc::downgrade(&owned_runtime),
            owned_runtime: Some(owned_runtime),
            installation: None,
        }
    }

    fn from_handle(tokio: TokioHandle) -> Self {
        let state = tokio.owned_runtime.map_or(RuntimeState::Uninitialized, RuntimeState::Running);
        let owned_runtime = Arc::new(StdMutex::new(state));
        Self {
            handle: Some(tokio.handle),
            runtime: Arc::downgrade(&owned_runtime),
            owned_runtime: Some(owned_runtime),
            installation: None,
        }
    }

    fn with_installation(mut self, installation: Weak<InstallationBarrier>) -> Self {
        // #[gamma::skip(stmt.delete_assign, option.some_to_none, tag = "timeout", reason = "Without the barrier reference, workers cannot acknowledge installation and TokioCompat waits forever.")]
        self.installation = Some(installation);
        self
    }

    // #[gamma::skip(fn_value.unit, tag = "timeout", reason = "Without recording installation, TokioCompat waits forever for this live worker.")]
    fn record_installation(&self, worker: ThreadId) {
        let Some(installation) = self.installation.as_ref().and_then(Weak::upgrade) else {
            return;
        };
        // #[gamma::skip(stmt.delete_call, tag = "timeout", reason = "Without recording installation, TokioCompat waits forever for this live worker.")]
        installation.record(worker);
    }

    /// Returns the handle that workers enter. Creates the default runtime on the first call.
    fn handle(&self) -> Result<Option<Handle>, RuntimeCreationError> {
        if let Some(handle) = &self.handle {
            return Ok(Some(handle.clone()));
        }
        let Some(owned_runtime) = self.runtime.upgrade() else {
            return Ok(None);
        };
        let mut state = owned_runtime.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        match &mut *state {
            RuntimeState::Uninitialized => {
                // #[gamma::skip(try.propagate_to_unwrap, reason = "Only a failure to create the Tokio runtime reaches this error, and no test can make that fail.")]
                let runtime = Runtime::new().map_err(RuntimeCreationError)?;
                let handle = runtime.handle().clone();
                *state = RuntimeState::Running(runtime);
                Ok(Some(handle))
            }
            // #[gamma::skip(option.some_to_none, tag = "timeout", reason = "Without the handle, a worker that finds the runtime running never enters the Tokio context, so TokioCompat waits forever and the test run hangs.")]
            RuntimeState::Running(runtime) => Ok(Some(runtime.handle().clone())),
            RuntimeState::ShutDown => Ok(None),
        }
    }

    /// Returns the handle that a worker enters, or `None` if the thread is already in a Tokio context.
    fn context_handle(&self) -> Result<Option<Handle>, RuntimeCreationError> {
        if Handle::try_current().is_ok() {
            return Ok(None);
        }
        self.handle()
    }
}

/// Adds Tokio support to an Arty runtime.
///
/// An async worker enters the Tokio context each time its thread starts to drive the worker, and
/// leaves it when the thread stops. So a thread that detaches from Arty keeps no Tokio context.
///
/// On a [`RuntimeBuilder`], the methods configure the workers before startup. On a
/// [`RuntimeControl`] reference, they configure the live workers and the workers that start
/// later, and return a [`TokioCompat`] future. The future captures the workers that are attached
/// after registration. It completes after each captured worker that remains attached enters its
/// first Tokio-backed run. A worker that attaches later installs the retained hook before it
/// becomes ready, but it is not part of that wait.
pub trait TokioCompatExt: private::Sealed {
    /// The result of adding Tokio support.
    type Output;

    /// Runs each async worker inside the context of a new default Tokio runtime.
    ///
    /// If a Tokio context already exists, this method does not create another runtime. Arty drops
    /// the new runtime after [`Runtime::stop`](arty::runtime::Runtime::stop) or runtime destruction
    /// finishes waiting for the workers.
    ///
    /// The first worker that enters the Tokio context creates the runtime. If Tokio cannot create
    /// it, that worker does not run, the Arty runtime stops, and
    /// [`Runtime::stop`](arty::runtime::Runtime::stop) returns the error. To handle this failure
    /// before startup, create the runtime with [`tokio::runtime::Builder::build`] and pass it to
    /// [`tokio_compat_with`](Self::tokio_compat_with).
    fn tokio_compat(self) -> Self::Output;

    /// Runs each async worker inside the context of the given Tokio runtime.
    ///
    /// The first initialization wins on each worker. Later calls do nothing on that worker, even
    /// with a different Tokio runtime, because Arty never replaces an existing Tokio context.
    /// Builder registrations run in registration order.
    ///
    /// If you pass a [`Handle`], each Arty worker stores a clone of it, and the application must
    /// keep the runtime alive while Arty tasks use Tokio. If you pass an owned runtime, Arty drops
    /// it after [`Runtime::stop`](arty::runtime::Runtime::stop) or runtime destruction finishes
    /// waiting for the workers.
    ///
    /// This crate does not support current-thread Tokio runtimes. If you pass one, you are
    /// responsible for full interoperability with Arty.
    ///
    /// ```
    /// # use arty::runtime::Runtime;
    /// # use arty_tokio::TokioCompatExt as _;
    /// # use tokio::runtime::Builder;
    /// let tokio = Builder::new_multi_thread().enable_all().build()?;
    /// let runtime = Runtime::builder().tokio_compat_with(tokio).build()?;
    /// # runtime.stop()?;
    /// # Ok::<(), Box<dyn std::error::Error>>(())
    /// ```
    fn tokio_compat_with(self, tokio: impl Into<TokioHandle>) -> Self::Output;
}

impl TokioCompatExt for RuntimeBuilder {
    type Output = Self;

    fn tokio_compat(self) -> Self::Output {
        self.on(worker_run(TokioSupport::new()))
    }

    fn tokio_compat_with(self, tokio: impl Into<TokioHandle>) -> Self::Output {
        self.on(worker_run(TokioSupport::from_handle(tokio.into())))
    }
}

impl TokioCompatExt for &RuntimeControl {
    type Output = TokioCompat;

    fn tokio_compat(self) -> TokioCompat {
        let installation = Arc::new(InstallationBarrier::default());
        // #[gamma::skip(stmt.delete_call, tag = "timeout", reason = "Without the hook, no worker enters the Tokio context, so the awaiting test task never completes and hangs.")]
        self.on(worker_run(TokioSupport::new().with_installation(Arc::downgrade(&installation))));
        TokioCompat::new(self, installation)
    }

    fn tokio_compat_with(self, tokio: impl Into<TokioHandle>) -> TokioCompat {
        let installation = Arc::new(InstallationBarrier::default());
        // #[gamma::skip(stmt.delete_call, tag = "timeout", reason = "Without the hook, no worker enters the Tokio context, so the awaiting test task never completes and hangs.")]
        self.on(worker_run(
            TokioSupport::from_handle(tokio.into()).with_installation(Arc::downgrade(&installation)),
        ));
        TokioCompat::new(self, installation)
    }
}

/// Waits until captured live workers run inside the Tokio context.
///
/// [`TokioCompatExt`] returns this future for a [`RuntimeControl`] reference. The method adds Tokio
/// support when you call it. The future captures the attached workers after that registration. It
/// completes after each captured worker that remains attached enters a Tokio-backed run. Tasks that
/// you schedule after the await can therefore run on any of those workers.
///
/// A captured worker that detaches before it enters the context does not block completion. A worker
/// that attaches after the capture installs the retained hook before it becomes ready, but the
/// future does not wait for it. Call this method while the runtime is running. If runtime shutdown
/// starts while this future is pending, completion is not guaranteed. Creation failures for the
/// default Tokio runtime stop Arty and are returned by
/// [`Runtime::stop`](arty::runtime::Runtime::stop), not by this future.
///
/// Arty identifies workers by their thread. If a captured worker detaches and another worker
/// attaches on the same thread while this future is pending, the future treats the new worker as
/// the captured one. It waits for the new worker to run unless the original worker already entered
/// the Tokio context.
#[derive(Debug)]
#[must_use = "await this future before the calling task uses Tokio"]
pub struct TokioCompat {
    control: RuntimeControl,
    installation: Option<Arc<InstallationBarrier>>,
    workers: Vec<ThreadId>,
    yielded: bool,
}

impl TokioCompat {
    // #[gamma::skip(parameter.default_shadow, tag = "timeout", reason = "Replacing the shared barrier disconnects worker acknowledgements, so the future waits forever.")]
    fn new(control: &RuntimeControl, installation: Arc<InstallationBarrier>) -> Self {
        Self {
            control: control.clone(),
            installation: Some(installation),
            workers: control.workers().map(|worker| worker.id()).collect(),
            // #[gamma::skip(literal.bool_flip, tag = "timeout", reason = "Without the initial yield, the calling worker never re-enters its new WorkerRun hook.")]
            yielded: false,
        }
    }
}

impl Future for TokioCompat {
    type Output = ();

    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<()> {
        let Some(installation) = self.installation.as_ref() else {
            return Poll::Ready(());
        };
        // #[gamma::skip(stmt.delete_call, tag = "timeout", reason = "Without waiter registration, a worker can install Tokio after the initial yield without waking this future, so the awaiting task stalls.")]
        installation.register(cx.waker());
        let live = self.control.workers().map(|worker| worker.id()).collect::<HashSet<_>>();
        let all_live_workers_installed = self
            .workers
            .iter()
            // #[gamma::skip(logical.or_remove_left, logical.or_remove_right, logical.or_to_and, tag = "timeout", reason = "Each mutation either keeps a detached worker pending or accepts a live uninstalled worker, so a focused barrier test waits forever.")]
            .all(|worker| !live.contains(worker) || installation.includes(*worker));

        // #[gamma::skip(cond.always_false, tag = "timeout", reason = "A future that never completes makes the awaiting test task hang.")]
        if all_live_workers_installed {
            self.installation = None;
            return Poll::Ready(());
        }
        if !self.yielded {
            self.yielded = true;
            cx.waker().wake_by_ref();
        }
        Poll::Pending
    }
}

fn worker_run(tokio: TokioSupport) -> HookFn<WorkerRun<'static>, TokioSupport> {
    HookFn::<WorkerRun, _>::new(tokio, run_in_context)
}

fn run_in_context(event: &mut WorkerRun<'_>, tokio: &TokioSupport) -> Result<(), hook::Error> {
    // #[gamma::skip(try.propagate_to_unwrap, reason = "Only a failure to create the Tokio runtime reaches this error, and no test can make that fail.")]
    let handle = tokio.context_handle().map_err(hook::Error::new)?;
    // The worker runs its tasks inside the context, which ends when the worker stops running.
    let _context = handle.as_ref().map(Handle::enter);
    // #[gamma::skip(stmt.delete_call, tag = "timeout", reason = "Without the acknowledgement, TokioCompat waits forever for this live worker.")]
    tokio.record_installation(event.thread().id());
    event.run();
    Ok(())
}

mod private {
    use arty::runtime::{RuntimeBuilder, RuntimeControl};

    pub trait Sealed {}

    impl Sealed for RuntimeBuilder {}
    impl Sealed for &RuntimeControl {}
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex as StdMutex};
    use std::task::{Wake, Waker};

    use tokio::runtime::Runtime;

    use super::{InstallationBarrier, RuntimeCreationError, RuntimeState, TokioSupport, shutdown_owned_runtime_with};

    struct WakeCount(AtomicUsize);

    impl Wake for WakeCount {
        fn wake(self: Arc<Self>) {
            self.0.fetch_add(1, Ordering::Relaxed);
        }
    }

    #[test]
    fn a_runtime_creation_error_names_the_failure_and_keeps_the_tokio_error_as_its_source() {
        let error = RuntimeCreationError(std::io::Error::other("no threads"));

        assert!(!error.to_string().is_empty());
        // Intentional implementation-detail check: verify the Tokio creation error is not silently dropped.
        let source = std::error::Error::source(&error).unwrap();
        assert_eq!(source.downcast_ref::<std::io::Error>().unwrap().to_string(), "no threads");
    }

    #[test]
    fn default_support_does_not_create_another_runtime_inside_tokio() {
        let existing = tokio::runtime::Runtime::new().unwrap();
        let _entered = existing.enter();
        let support = TokioSupport::new();

        assert!(support.context_handle().unwrap().is_none());

        assert!(matches!(
            *support.owned_runtime.as_ref().unwrap().lock().unwrap(),
            RuntimeState::Uninitialized
        ));
    }

    #[test]
    fn worker_clone_does_not_own_the_runtime_state() {
        let support = TokioSupport::new();
        let worker = support.clone();

        assert!(worker.owned_runtime.is_none());
        drop(support);
        assert!(worker.runtime.upgrade().is_none());
        assert!(worker.handle().unwrap().is_none());
    }

    #[test]
    fn retained_support_does_not_keep_a_completed_barrier_alive() {
        let installation = Arc::new(InstallationBarrier::default());
        let retained = TokioSupport::new().with_installation(Arc::downgrade(&installation));
        let weak = Arc::downgrade(&installation);

        drop(installation);

        assert!(weak.upgrade().is_none());
        drop(retained);
    }

    #[test]
    fn only_a_new_worker_installation_wakes_the_waiter() {
        let installation = InstallationBarrier::default();
        let wake_count = Arc::new(WakeCount(AtomicUsize::new(0)));
        let waker = Waker::from(Arc::clone(&wake_count));
        let worker = std::thread::current().id();

        installation.register(&waker);
        installation.record(worker);
        assert_eq!(wake_count.0.load(Ordering::Relaxed), 1);
        assert!(installation.includes(worker));

        installation.register(&waker);
        installation.record(worker);

        assert_eq!(wake_count.0.load(Ordering::Relaxed), 1);
    }

    #[test]
    fn shutdown_prevents_late_default_runtime_creation() {
        let support = TokioSupport::new();
        let worker = support.clone();
        let runtime = worker.runtime.upgrade().unwrap();

        drop(support);

        assert!(worker.context_handle().unwrap().is_none());
        assert!(worker.handle().unwrap().is_none());
        assert!(matches!(*runtime.lock().unwrap(), RuntimeState::ShutDown));
    }

    #[test]
    fn owned_runtime_shutdown_transitions_before_dispatching_nonblocking_shutdown() {
        let runtime = Runtime::new().unwrap();
        let state = StdMutex::new(RuntimeState::Running(runtime));
        let dispatched = std::cell::Cell::new(false);

        shutdown_owned_runtime_with(&state, |runtime| {
            assert!(matches!(*state.lock().unwrap(), RuntimeState::ShutDown));
            dispatched.set(true);
            runtime.shutdown_background();
        });

        assert!(dispatched.get());
    }

    #[test]
    fn dropping_support_does_not_wait_for_live_blocking_task() {
        // Under mutation testing, watchdogs are disabled and mutants that bypass
        // `shutdown_background` deadlock in `Runtime::drop` on the gated blocking task.
        // The deterministic unit tests above kill those mutants without hanging.
        if testing::watchdogs_disabled() {
            return;
        }
        testing::execute_or_terminate_process(|| {
            /// Releases a blocking task during normal cleanup and assertion unwinding.
            struct ReleaseOnDrop(Option<std::sync::mpsc::Sender<()>>);

            impl Drop for ReleaseOnDrop {
                fn drop(&mut self) {
                    if let Some(release) = self.0.take() {
                        _ = release.send(());
                    }
                }
            }

            let support = TokioSupport::new();
            let handle = support.handle().unwrap().unwrap();
            let (started_tx, started_rx) = std::sync::mpsc::channel();
            let (release_tx, release_rx) = std::sync::mpsc::channel();
            let release = ReleaseOnDrop(Some(release_tx));
            let blocking = handle.spawn_blocking(move || {
                started_tx.send(()).unwrap();
                _ = release_rx.recv();
            });

            testing::recv_with_watchdog(&started_rx).unwrap();
            drop(support);

            assert!(!blocking.is_finished());
            drop(release);
        });
    }
}
