// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! The [`Runtime`] async-runtime adapter.

use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};

use anyspawn::{JoinHandle, Spawner};
use azure_core::async_runtime::{AbortableTask, AsyncRuntime, SpawnedTask, TaskFuture};
use azure_core::time::Duration;
use futures::future::{AbortHandle, Abortable};
use tick::Clock;

/// An [`AsyncRuntime`] that spawns work on an [`anyspawn::Spawner`] and sleeps
/// on a [`tick::Clock`].
///
/// Construct one from an existing [`Spawner`] and [`Clock`] with
/// [`Runtime::new`], then convert it into an `Arc<dyn AsyncRuntime>` via
/// [`From`] / [`Into`] and install it with
/// [`azure_core::async_runtime::set_async_runtime`].
///
/// A spawned task reports runtime failures as an [`anyspawn::JoinError`] in
/// the returned task's boxed error. Joining does not restart a task panic.
#[derive(Debug, Clone)]
pub struct Runtime {
    spawner: Spawner,
    clock: Clock,
}

impl Runtime {
    /// Creates a new runtime that spawns work on `spawner` and sleeps on `clock`.
    #[must_use]
    pub const fn new(spawner: Spawner, clock: Clock) -> Self {
        Self { spawner, clock }
    }

    /// Returns a reference to the wrapped [`Spawner`].
    pub const fn spawner(&self) -> &Spawner {
        &self.spawner
    }

    /// Returns a reference to the wrapped [`Clock`].
    #[must_use]
    pub const fn clock(&self) -> &Clock {
        &self.clock
    }
}

impl From<Runtime> for Arc<dyn AsyncRuntime> {
    fn from(runtime: Runtime) -> Self {
        Arc::new(runtime)
    }
}

#[cfg(any(test, feature = "azure-identity"))]
impl From<Runtime> for Arc<dyn azure_identity::Executor> {
    fn from(runtime: Runtime) -> Self {
        Arc::new(runtime)
    }
}

impl AsyncRuntime for Runtime {
    fn spawn(&self, f: TaskFuture) -> SpawnedTask {
        // Wrap the task so that `abort` cancels it through `futures`: aborting
        // wakes the spawned task, which resolves, which in turn wakes anyone
        // awaiting the returned `SpawnedTask`.
        let (abort_handle, abort_registration) = AbortHandle::new_pair();
        let task = Abortable::new(f, abort_registration);
        let handle = self.spawner.spawn(async move {
            // The `Aborted` result is expected when cancelled and carries no value.
            let _ = task.await;
        });
        Box::pin(RuntimeTask { handle, abort_handle })
    }

    fn sleep(&self, duration: Duration) -> TaskFuture {
        let clock = self.clock.clone();
        Box::pin(async move {
            // `time::Duration` can be negative; clamp such values to zero.
            let duration = std::time::Duration::try_from(duration).unwrap_or_default();
            clock.delay(duration).await;
        })
    }

    fn yield_now(&self) -> TaskFuture {
        Box::pin(YieldNow { yielded: false })
    }
}

/// A future that yields to the async scheduler exactly once before completing.
///
/// Unlike an immediately-ready future, this returns [`Poll::Pending`] on its
/// first poll (waking itself), so the awaiting task actually yields control to
/// the executor before resuming.
struct YieldNow {
    yielded: bool,
}

impl Future for YieldNow {
    type Output = ();

    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<()> {
        if self.yielded {
            Poll::Ready(())
        } else {
            self.yielded = true;
            cx.waker().wake_by_ref();
            Poll::Pending
        }
    }
}

/// Adapts an [`anyspawn::JoinHandle`] into an [`AbortableTask`].
///
/// Holds the [`AbortHandle`] of the spawned [`Abortable`] task so [`abort`]
/// can cancel work that is still pending and wake anyone awaiting it.
///
/// [`abort`]: AbortableTask::abort
struct RuntimeTask {
    handle: JoinHandle<()>,
    abort_handle: AbortHandle,
}

impl Future for RuntimeTask {
    type Output = Result<(), Box<dyn std::error::Error + Send>>;

    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        Pin::new(&mut self.get_mut().handle)
            .poll(cx)
            .map(|result| result.map_err(|error| -> Box<dyn std::error::Error + Send> { Box::new(error) }))
    }
}

impl AbortableTask for RuntimeTask {
    fn abort(&self) {
        // Cancels the `Abortable` task, which wakes its executor, completes the
        // join handle, and unblocks any pending waiter on this task.
        self.abort_handle.abort();
    }
}

/// Runs developer-credential commands (e.g. the Azure CLI) on the blocking
/// pool of the [`Spawner`], so credentials like `DeveloperToolsCredential`
/// work on the same runtime as the rest of the SDK.
///
/// Each command runs in its own process tree container. The processes still in
/// the container stop when the command exits, or when the future of `run` is
/// dropped first. A process that left the container, for example with `setsid`
/// on Unix, keeps running.
///
/// Unlike [`std::process::Command`], the output of a command is bounded: if
/// stdout or stderr is longer than 16 MiB, or a process that left the
/// container keeps it open, `run` returns an error instead of the output.
///
/// On Windows, like [`std::process::Command`], a program name is looked up in
/// the system directories before `PATH`, so `cmd` starts the system shell.
/// Unlike [`std::process::Command`], the system directories come from
/// `SystemRoot` and are not searched if it is not set, the directory of the
/// application is not searched, and a program file next to a file with `.exe`
/// added gives an [`std::io::ErrorKind::Unsupported`] error. A program whose
/// file name has no extension, or whose only dot is its first character, is
/// not started as given: a path gives an [`std::io::ErrorKind::NotFound`]
/// error unless the file with `.exe` added exists.
///
/// On Unix, unlike [`std::process::Command`], a program name is looked up
/// only in the nonempty entries of `PATH`: not in the current directory for an
/// empty entry, and not in default directories if `PATH` is not set. The first
/// executable file found starts; if it cannot start, for example because its
/// interpreter is missing, later entries are not tried. When a signal
/// terminates a command, the returned status never reports a core dump.
///
/// Error messages show the arguments as `***`.
#[cfg(any(test, feature = "azure-identity"))]
#[async_trait::async_trait]
impl azure_identity::Executor for Runtime {
    async fn run(&self, program: &std::ffi::OsStr, args: &[&std::ffi::OsStr]) -> std::io::Result<std::process::Output> {
        let lookup = crate::executor::Lookup::from_env();
        crate::executor::run(&self.spawner, offspring::Launcher::new(), lookup, program, args).await
    }
}
