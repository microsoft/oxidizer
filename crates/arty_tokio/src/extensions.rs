// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use std::error::Error;
use std::fmt::{self, Display};
use std::io;
use std::pin::Pin;
use std::sync::{Arc, Mutex, Weak};
use std::task::{Context, Poll};

use arty::runtime::hook::{HookFn, WorkerRun};
use arty::runtime::threads::ThreadError;
use arty::runtime::{RuntimeBuilder, RuntimeControl};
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

#[derive(ThreadAware)]
struct TokioSupport {
    #[thread_aware(skip)]
    handle: Option<Handle>,
    #[thread_aware(skip)]
    owned_runtime: Option<Arc<Mutex<RuntimeState>>>,
    #[thread_aware(skip)]
    runtime: Weak<Mutex<RuntimeState>>,
}

impl Clone for TokioSupport {
    fn clone(&self) -> Self {
        Self {
            handle: self.handle.clone(),
            owned_runtime: None,
            runtime: Weak::clone(&self.runtime),
        }
    }
}

impl Drop for TokioSupport {
    fn drop(&mut self) {
        let Some(owned_runtime) = self.owned_runtime.take() else {
            return;
        };
        let runtime = {
            let mut state = owned_runtime.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            match std::mem::replace(&mut *state, RuntimeState::ShutDown) {
                RuntimeState::Running(runtime) => Some(runtime),
                RuntimeState::Uninitialized | RuntimeState::ShutDown => None,
            }
        };
        if let Some(runtime) = runtime {
            runtime.shutdown_background();
        }
    }
}

impl TokioSupport {
    fn new() -> Self {
        let owned_runtime = Arc::new(Mutex::new(RuntimeState::Uninitialized));
        Self {
            handle: None,
            runtime: Arc::downgrade(&owned_runtime),
            owned_runtime: Some(owned_runtime),
        }
    }

    fn from_handle(tokio: TokioHandle) -> Self {
        let state = tokio.owned_runtime.map_or(RuntimeState::Uninitialized, RuntimeState::Running);
        let owned_runtime = Arc::new(Mutex::new(state));
        Self {
            handle: Some(tokio.handle),
            runtime: Arc::downgrade(&owned_runtime),
            owned_runtime: Some(owned_runtime),
        }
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
/// later, and return a [`TokioCompat`] future.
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
        // #[gamma::skip(stmt.delete_call, tag = "timeout", reason = "Without the hook, no worker enters the Tokio context, so the awaiting test task never completes and hangs.")]
        self.on(worker_run(TokioSupport::new()));
        TokioCompat { _private: () }
    }

    fn tokio_compat_with(self, tokio: impl Into<TokioHandle>) -> TokioCompat {
        // #[gamma::skip(stmt.delete_call, tag = "timeout", reason = "Without the hook, no worker enters the Tokio context, so the awaiting test task never completes and hangs.")]
        self.on(worker_run(TokioSupport::from_handle(tokio.into())));
        TokioCompat { _private: () }
    }
}

/// Waits until the calling Arty task runs inside the Tokio context.
///
/// [`TokioCompatExt`] returns this future for a [`RuntimeControl`] reference. The method adds Tokio
/// support when you call it, but a live worker enters the Tokio context only from its next cycle.
/// Await this future before the calling task uses Tokio. It completes when the task runs inside a
/// Tokio context, usually after one yield.
#[derive(Debug)]
#[must_use = "await this future before the calling task uses Tokio"]
pub struct TokioCompat {
    _private: (),
}

impl Future for TokioCompat {
    type Output = ();

    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<()> {
        // A parent future can poll this future again before the worker starts its next cycle, so
        // the check reads the Tokio context itself instead of counting polls.
        // #[gamma::skip(cond.always_false, tag = "timeout", reason = "A future that never completes makes the awaiting test task hang.")]
        if Handle::try_current().is_ok() {
            return Poll::Ready(());
        }
        // #[gamma::skip(stmt.delete_call, tag = "timeout", reason = "Without the wake, nothing polls the future again, so the awaiting test task never completes and hangs.")]
        cx.waker().wake_by_ref();
        Poll::Pending
    }
}

fn worker_run(tokio: TokioSupport) -> HookFn<WorkerRun<'static>, TokioSupport> {
    HookFn::<WorkerRun, _>::new(tokio, run_in_context)
}

fn run_in_context(event: &mut WorkerRun<'_>, tokio: &TokioSupport) -> Result<(), ThreadError> {
    // #[gamma::skip(try.propagate_to_unwrap, reason = "Only a failure to create the Tokio runtime reaches this error, and no test can make that fail.")]
    let handle = tokio.context_handle().map_err(ThreadError::new)?;
    // The worker runs its tasks inside the context, which ends when the worker stops running.
    let _context = handle.as_ref().map(Handle::enter);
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
    use std::sync::mpsc;

    use testing_aids::TEST_TIMEOUT;

    use super::{RuntimeCreationError, RuntimeState, TokioSupport};
    use crate::TokioHandle;

    #[test]
    fn a_runtime_creation_error_names_the_failure_and_keeps_the_tokio_error_as_its_source() {
        let error = RuntimeCreationError(std::io::Error::other("no threads"));

        assert_eq!(error.to_string(), "failed to create the default Tokio runtime");
        assert_eq!(std::error::Error::source(&error).unwrap().to_string(), "no threads");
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
    fn owned_runtime_drop_does_not_wait_for_blocking_tasks() {
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let (started, task_started) = mpsc::channel();
        let (release, released) = mpsc::channel();
        runtime.spawn_blocking(move || {
            started.send(()).unwrap();
            released.recv().unwrap();
        });
        task_started.recv_timeout(TEST_TIMEOUT).unwrap();
        let support = TokioSupport::from_handle(TokioHandle::from(runtime));
        let (completed, completion) = mpsc::sync_channel(1);
        let drop_thread = std::thread::spawn(move || {
            drop(support);
            completed.send(()).unwrap();
        });

        let result = completion.recv_timeout(TEST_TIMEOUT);
        release.send(()).unwrap();
        drop_thread.join().unwrap();

        result.unwrap();
    }
}
