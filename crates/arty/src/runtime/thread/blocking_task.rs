// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use std::cell::Cell;
use std::fmt;
use std::panic::{AssertUnwindSafe, catch_unwind};

use arty_executor::TaskCompletion;
use plurality::{Box as PoolBox, MultiPool, coerce};
use thread_aware::Thread;

use crate::task::handle::Sender;
use crate::task::preparation::discard_panicking_drop;

thread_local! {
    /// Per-submitting-thread storage pool for blocking task bodies.
    static BLOCKING_BODIES: MultiPool = MultiPool::new();
    /// Whether this thread is a `ThreadPool` blocking thread or runs a blocking task now.
    static RUNNING_BLOCKING: Cell<bool> = const { Cell::new(false) };
}

pub(crate) trait BlockingMonitor: Send + 'static {
    fn started(&mut self) {}
    fn complete(&mut self, _completed: bool) {}
}

impl BlockingMonitor for () {}

impl BlockingMonitor for seismograph_runtime::blocking::Task {
    fn started(&mut self) {
        Self::started(self);
    }

    fn complete(&mut self, completed: bool) {
        let outcome = if completed {
            seismograph_runtime::TaskOutcome::Completed
        } else {
            seismograph_runtime::TaskOutcome::Panicked
        };
        Self::complete(self, outcome);
    }
}

trait BlockingBody: Send + Unpin {
    fn run(&mut self);
}

/// Typed blocking work item that runs once or cancels safely on drop.
pub(crate) struct BlockingJob<F, R: Send + 'static, M: BlockingMonitor> {
    pending: Option<(F, Sender<R>, M)>,
}

// Blocking closures are never pinned; only `PoolBox<dyn BlockingBody>` needs `Unpin` for `&mut self`.
impl<F, R: Send + 'static, M: BlockingMonitor> Unpin for BlockingJob<F, R, M> {}

impl<F, R, M> BlockingJob<F, R, M>
where
    F: FnOnce() -> R + Send + 'static,
    R: Send + 'static,
    M: BlockingMonitor,
{
    pub(crate) const fn new(body: F, result_tx: Sender<R>, monitoring: M) -> Self {
        Self {
            pending: Some((body, result_tx, monitoring)),
        }
    }

    /// Runs the job directly on a thread already marked by [`BlockingTask::enter_blocking_thread`].
    #[inline] // Callgrind showed that without the hint, each blocking task calls this function.
    pub(crate) fn run_on_blocking_thread(mut self) {
        debug_assert!(RUNNING_BLOCKING.get(), "built-in blocking threads mark RUNNING_BLOCKING on startup");
        BlockingBody::run(&mut self);
    }
}

impl<F, R: Send + 'static, M: BlockingMonitor> Drop for BlockingJob<F, R, M> {
    // A job that ran has nothing left to cancel. Only the check inlines, because Callgrind showed
    // that each blocking task otherwise calls this function.
    #[inline]
    // #[gamma::skip(fn_value.unit, tag = "timeout", reason = "Without the cancellation, a runtime that the dropped function owns waits for the execute call that drops it, so the regression test hangs.")]
    fn drop(&mut self) {
        if let Some(pending) = self.pending.take() {
            // #[gamma::skip(call_result.default, tag = "equivalent", reason = "cancel returns unit; default_after preserves its side effects and unit result.")]
            // #[gamma::skip(call.replace_with_default, stmt.delete_call, tag = "timeout", reason = "Without the cancellation, a runtime that the dropped function owns waits for the execute call that drops it, so the regression test hangs.")]
            cancel(pending);
        }
    }
}

/// Drops a job that did not run, as if it ran as a blocking task.
#[cold]
// #[gamma::skip(fn_value.unit, tag = "timeout", reason = "Without the cancellation, a runtime that the dropped function owns waits for the execute call that drops it, so the regression test hangs.")]
fn cancel<F, R: Send + 'static, M: BlockingMonitor>((body, result_tx, monitoring): (F, Sender<R>, M)) {
    // #[gamma::skip(call.replace_with_default, stmt.delete_call, tag = "timeout", reason = "Without the cancellation, a runtime that the dropped function owns waits for the execute call that drops it, so the regression test hangs.")]
    as_blocking_task(|| {
        // Drop monitoring before the result channel so a waiter observing cancellation sees the event.
        drop(monitoring);
        discard_panicking_drop(body);
        drop(result_tx);
    });
}

impl<F, R, M> BlockingBody for BlockingJob<F, R, M>
where
    F: FnOnce() -> R + Send + 'static,
    R: Send + 'static,
    M: BlockingMonitor,
{
    /// Runs the function and sends its result. After shutdown started, dropping the job cancels it.
    fn run(&mut self) {
        let Some((body, result_tx, mut monitoring)) = self.pending.take_if(|(_, result_tx, _)| !result_tx.is_shutdown_started()) else {
            return;
        };
        monitoring.started();
        let result = catch_unwind(AssertUnwindSafe(body));
        monitoring.complete(result.is_ok());
        match result {
            Ok(value) => result_tx.completed(value),
            Err(panic) => result_tx.panicked(panic, None),
        }
    }
}

/// A blocking function submitted through `spawn_blocking`.
///
/// A [`Pool`](crate::runtime::thread::Pool) receives the task and calls [`run`](Self::run) on a
/// thread. Dropping the task without calling `run` cancels it. If the function owns the last
/// [`Runtime`](crate::runtime::Runtime), the drop stops the runtime as a running function does.
pub struct BlockingTask {
    /// The function, monitoring handle, and result channel. Dropping without `run` cancels it.
    body: Option<PoolBox<dyn BlockingBody>>,
    /// The async worker whose scheduler submitted the task.
    worker: Option<Thread>,
}

impl BlockingTask {
    pub(crate) fn from_job<F, R, M>(mut job: BlockingJob<F, R, M>, worker: Option<&Thread>) -> Self
    where
        F: FnOnce() -> R + Send + 'static,
        R: Send + 'static,
        M: BlockingMonitor,
    {
        // Allocating an empty job lets the closure run again on a new pool after thread-local teardown.
        let allocate = |pool: &MultiPool| pool.alloc_box(BlockingJob::<F, R, M> { pending: None });
        let mut body = BLOCKING_BODIES.try_with(allocate).unwrap_or_else(|_| allocate(&MultiPool::new()));
        body.pending = job.pending.take();
        Self {
            body: Some(PoolBox::unsize(body, coerce!(dyn BlockingBody))),
            worker: worker.cloned(),
        }
    }

    /// Returns the async worker associated with the submitting scheduler, if any.
    ///
    /// Returns `Some` when submitted through [`Scheduler`](crate::task::Scheduler), and `None` when
    /// submitted through [`RuntimeScheduler`](crate::task::RuntimeScheduler).
    #[must_use]
    #[inline]
    pub fn worker(&self) -> Option<&Thread> {
        self.worker.as_ref()
    }

    /// Runs the blocking function on the calling thread.
    ///
    /// Arty catches panics from the function and sends the outcome to its `JoinHandle`. If runtime
    /// shutdown started, this method drops the function without running it.
    pub fn run(mut self) {
        let Some(mut body) = self.body.take() else { return };
        as_blocking_task(|| body.run());
    }

    /// Marks the calling dedicated blocking OS thread for its entire lifetime, including
    /// thread-local teardown.
    pub(crate) fn enter_blocking_thread() {
        RUNNING_BLOCKING.set(true);
    }

    /// Returns whether the calling thread is a `ThreadPool` blocking thread or runs a blocking task now.
    // #[gamma::skip(fn_value.bool_false, tag = "timeout", reason = "Without the marker, stopping a runtime from one of its blocking functions waits for that function, so the regression test hangs.")]
    pub(crate) fn is_running_here() -> bool {
        RUNNING_BLOCKING.get()
    }
}

impl Drop for BlockingTask {
    // #[gamma::skip(fn_value.unit, tag = "equivalent", reason = "This Drop impl preserves the public trait contract; Rust still drops self.body immediately afterward.")]
    fn drop(&mut self) {
        drop(self.body.take());
    }
}

/// Runs `f` on the calling thread as if a blocking task ran there.
///
/// `f` can drop the last `Runtime`, for example with a task that a pool drops in `submit_remote`.
/// That drop then releases the pool on another thread instead of waiting for the pool call that
/// runs `f`. It also panics, as a drop inside a blocking task does, so `f` must contain the panic.
pub(crate) fn as_blocking_task<R>(f: impl FnOnce() -> R) -> R {
    // #[gamma::skip(literal.bool_flip, tag = "timeout", reason = "Without the marker, a runtime that the dropped function owns waits for the execute call that drops it, so the regression test hangs.")]
    let _restore = scopeguard::guard(RUNNING_BLOCKING.replace(true), |previous| RUNNING_BLOCKING.set(previous));
    f()
}

impl fmt::Debug for BlockingTask {
    #[cfg_attr(coverage_nightly, coverage(off))] // Opaque diagnostic formatting only.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("BlockingTask").finish_non_exhaustive()
    }
}
