// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use std::cell::Cell;
use std::fmt;
use std::panic::{AssertUnwindSafe, catch_unwind};

use arty_executor::TaskCompletion;
use thread_aware::Thread;

use crate::task::handle::{JoinHandle, JoinHandlePool, Sender};
use crate::task::preparation::discard_panicking_drop;

thread_local! {
    /// Whether a blocking task runs on this thread now. Inline runs can nest.
    static RUNNING_BLOCKING: Cell<bool> = const { Cell::new(false) };
}

trait BlockingBody: Send {
    fn run(self: Box<Self>);
    fn cancel(self: Box<Self>);
}

struct BlockingFunction<F, R: Send + 'static> {
    // Dropped before `result_tx` so a waiter observing cancellation sees the monitoring event.
    monitoring: Option<seismograph_runtime::blocking::Task>,
    body: F,
    result_tx: Sender<R>,
}

impl<F, R> BlockingBody for BlockingFunction<F, R>
where
    F: FnOnce() -> R + Send + 'static,
    R: Send + 'static,
{
    fn run(self: Box<Self>) {
        if self.result_tx.is_shutdown_started() {
            self.cancel();
            return;
        }
        let Self {
            mut monitoring,
            body,
            result_tx,
        } = *self;
        if let Some(monitoring) = &mut monitoring {
            monitoring.started();
        }
        match catch_unwind(AssertUnwindSafe(body)) {
            Ok(result) => {
                if let Some(monitoring) = &mut monitoring {
                    monitoring.complete(seismograph_runtime::TaskOutcome::Completed);
                }
                result_tx.completed(result);
            }
            Err(panic) => {
                if let Some(monitoring) = &mut monitoring {
                    monitoring.complete(seismograph_runtime::TaskOutcome::Panicked);
                }
                result_tx.panicked(panic, None);
            }
        }
    }

    fn cancel(self: Box<Self>) {
        let Self {
            monitoring,
            body,
            result_tx,
        } = *self;
        drop(monitoring);
        discard_panicking_drop(body);
        drop(result_tx);
    }
}

/// One function from `spawn_blocking`, with the channel to its `JoinHandle`.
///
/// A [`Pool`](crate::runtime::threads::Pool) receives the task, and calls [`run`](Self::run) on the
/// thread that must run the function. The task is `Send`. Dropping it without running it cancels it.
/// If the function owns the last [`Runtime`](crate::runtime::Runtime), the drop stops the runtime as
/// a running function does.
pub struct BlockingTask {
    /// The function, monitoring handle, and result channel, until `run` or `drop` takes them.
    body: Option<Box<dyn BlockingBody>>,
    /// The async worker whose scheduler submitted the task.
    worker: Option<Thread>,
}

impl BlockingTask {
    pub(crate) fn prepare<F, R>(
        result_pool: &JoinHandlePool,
        body: F,
        monitoring: Option<seismograph_runtime::blocking::Task>,
        worker: Option<Thread>,
    ) -> (Self, JoinHandle<R>)
    where
        F: FnOnce() -> R + Send + 'static,
        R: Send + 'static,
    {
        let (handle, result_tx) = result_pool.handle();
        let task = Self {
            body: Some(Box::new(BlockingFunction {
                monitoring,
                body,
                result_tx,
            })),
            worker,
        };
        (task, handle)
    }

    /// Returns the async worker that submitted this task.
    ///
    /// A task from [`Scheduler::spawn_blocking`](crate::task::Scheduler::spawn_blocking) names the
    /// worker of that scheduler, also when another thread calls the scheduler. A task from
    /// [`RuntimeScheduler::spawn_blocking`](crate::task::RuntimeScheduler::spawn_blocking) has no
    /// worker. A pool can use the worker to select a queue, for example one queue for each worker or
    /// for each [NUMA node](Thread::numa_node).
    ///
    /// # Examples
    ///
    /// ```
    /// # use std::collections::HashMap;
    /// # use arty::core::Thread;
    /// # use arty::runtime::threads::BlockingTask;
    /// fn enqueue(queues: &mut HashMap<Option<Thread>, Vec<BlockingTask>>, task: BlockingTask) {
    ///     queues.entry(task.worker().cloned()).or_default().push(task);
    /// }
    /// ```
    #[must_use]
    #[inline]
    pub fn worker(&self) -> Option<&Thread> {
        self.worker.as_ref()
    }

    /// Runs the function on the calling thread and sends its result to the `JoinHandle`.
    ///
    /// Arty catches a panic of the function, and the `JoinHandle` returns it. After runtime shutdown
    /// started, `run` drops the function without calling it, and the `JoinHandle` reports shutdown.
    /// While the function runs, [`RuntimeScheduler::block_on`](crate::task::RuntimeScheduler::block_on)
    /// rejects calls on this thread.
    ///
    /// When monitoring and runtime-task recording are on at submission, Arty records the spawn,
    /// start, and end events of the function.
    pub fn run(mut self) {
        let Some(body) = self.body.take() else {
            return;
        };
        let _running = RunningTask::enter();
        body.run();
    }

    /// Returns whether the calling thread runs a blocking task now.
    pub(crate) fn is_running_here() -> bool {
        RUNNING_BLOCKING.get()
    }
}

impl Drop for BlockingTask {
    // #[gamma::skip(fn_value.unit, tag = "timeout", reason = "Without the cancellation, a runtime that the dropped function owns waits for the execute call that drops it, so the regression test hangs.")]
    fn drop(&mut self) {
        if let Some(body) = self.body.take() {
            // #[gamma::skip(call_result.default, reason = "as_blocking_task returns unit; default_after preserves its side effects and unit result.")]
            // #[gamma::skip(call.replace_with_default, stmt.delete_call, tag = "timeout", reason = "Without the cancellation, a runtime that the dropped function owns waits for the execute call that drops it, so the regression test hangs.")]
            as_blocking_task(|| body.cancel());
        }
    }
}

/// Runs `f` on the calling thread as if a blocking task ran there.
///
/// `f` can drop the last `Runtime`, for example with a task that a pool drops in `submit_remote`.
/// That drop then releases the pool on another thread instead of waiting for the pool call that
/// runs `f`. It also panics, as a drop inside a blocking task does, so `f` must contain the panic.
pub(crate) fn as_blocking_task<R>(f: impl FnOnce() -> R) -> R {
    let _running = RunningTask::enter();
    f()
}

impl fmt::Debug for BlockingTask {
    #[cfg_attr(coverage_nightly, coverage(off))] // Opaque diagnostic formatting only.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("BlockingTask").finish_non_exhaustive()
    }
}

/// Marks the calling thread while it runs a blocking task, restoring the prior state on drop.
struct RunningTask(bool);

impl RunningTask {
    fn enter() -> Self {
        Self(RUNNING_BLOCKING.replace(true))
    }
}

impl Drop for RunningTask {
    fn drop(&mut self) {
        RUNNING_BLOCKING.set(self.0);
    }
}
