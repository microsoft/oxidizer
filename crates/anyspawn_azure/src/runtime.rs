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
/// Each command runs in its own process tree container. The whole tree stops
/// when the command exits, or when the future of `run` is dropped first.
///
/// Like [`std::process::Command`], a program name is looked up on Windows in
/// the system directories before `PATH`, so `cmd` starts the system shell.
#[cfg(any(test, feature = "azure-identity"))]
#[async_trait::async_trait]
impl azure_identity::Executor for Runtime {
    async fn run(&self, program: &std::ffi::OsStr, args: &[&std::ffi::OsStr]) -> std::io::Result<std::process::Output> {
        use std::env;
        use std::path::{Path, PathBuf};

        let path_dirs: Vec<PathBuf> = env::var_os("PATH")
            .map(|path| env::split_paths(&path).collect())
            .unwrap_or_default();

        #[cfg(windows)]
        {
            let system_root = env::var_os("SystemRoot");
            let Some(program) = crate::executor::windows_program(program, system_root.as_deref(), path_dirs, Path::exists) else {
                return Err(std::io::Error::new(std::io::ErrorKind::NotFound, "program not found"));
            };
            crate::executor::run(&self.spawner, offspring::Launcher::new(), program.as_os_str(), args, |program| {
                Path::new(program).exists()
            })
            .await
        }

        #[cfg(not(windows))]
        crate::executor::run(&self.spawner, offspring::Launcher::new(), program, args, |program| {
            crate::executor::program_exists(program, path_dirs, Path::exists)
        })
        .await
    }
}
