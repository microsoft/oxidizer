// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use std::cell::Cell;
use std::fmt;

use arty_executor::discard_task_panic_payload;
use thread_aware::Thread;

use crate::runtime::shutdown::{Shutdown, ShutdownState};
use crate::task::preparation::BlockingJob as QueuedBody;

thread_local! {
    /// Number of blocking tasks that run on this thread now. Inline runs can nest.
    static RUNNING_TASKS: Cell<usize> = const { Cell::new(0) };
}

/// One function from `spawn_blocking`, with the channel to its `JoinHandle`.
///
/// A [`Pool`](crate::runtime::threads::Pool) receives the task, and calls [`run`](Self::run) on the
/// thread that must run the function. The task is `Send`. Dropping it without running it cancels it.
/// If the function owns the last [`Runtime`](crate::runtime::Runtime), the drop stops the runtime as
/// a running function would.
pub struct BlockingTask {
    /// The function, until `run` takes it.
    body: Option<QueuedBody>,
    shutdown: Shutdown,
    /// The async worker whose scheduler submitted the task.
    worker: Option<Thread>,
}

impl BlockingTask {
    pub(crate) fn new(body: QueuedBody, shutdown: Shutdown, worker: Option<Thread>) -> Self {
        Self {
            body: Some(body),
            shutdown,
            worker,
        }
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
    /// With monitoring on, Arty records the function's spawn and execution lifecycle.
    pub fn run(mut self) {
        if matches!(self.shutdown.state(), ShutdownState::Started) {
            // Dropping the task cancels the function.
            return;
        }
        let body = self.take_body();
        let _running = RunningTask::enter();
        if let Err(panic) = std::panic::catch_unwind(std::panic::AssertUnwindSafe(body)) {
            // The `JoinHandle` already received a panic of the function itself.
            discard_task_panic_payload(panic);
        }
    }

    /// Returns whether the calling thread runs a blocking task now.
    pub(crate) fn is_running_here() -> bool {
        RUNNING_TASKS.try_with(Cell::get).is_ok_and(|running| running > 0)
    }

    fn take_body(&mut self) -> QueuedBody {
        self.body
            .take()
            .expect("only run and drop take the function, and each of them consumes the task")
    }
}

impl Drop for BlockingTask {
    // #[gamma::skip(fn_value.unit, tag = "timeout", reason = "Without the cancellation, a runtime that the dropped function owns waits for the execute call that drops it, so the regression test hangs.")]
    fn drop(&mut self) {
        if let Some(body) = self.body.take() {
            // #[gamma::skip(call_result.default, reason = "cancel returns unit; default_after preserves its side effects and unit result.")]
            // #[gamma::skip(call.replace_with_default, stmt.delete_call, tag = "timeout", reason = "Without the cancellation, a runtime that the dropped function owns waits for the execute call that drops it, so the regression test hangs.")]
            cancel(body);
        }
    }
}

/// Drops a function that does not run, as if it ran on the calling thread.
///
/// The function can own the last `Runtime`. Its drop then releases the pool on
/// another thread, instead of waiting for the pool's `execute_blocking` call that drops the
/// function. The drop of the function contains the panic that such a `Runtime`
/// drop raises, as it contains any panic from dropping a function.
// #[gamma::skip(fn_value.unit, tag = "timeout", reason = "Without the marker, a runtime that the dropped function owns waits for the execute call that drops it, so the regression test hangs.")]
fn cancel(body: QueuedBody) {
    let _running = RunningTask::enter();
    drop(body);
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

/// Marks the calling thread while it runs a blocking task.
struct RunningTask;

impl RunningTask {
    fn enter() -> Self {
        RUNNING_TASKS.set(RUNNING_TASKS.get().saturating_add(1));
        Self
    }
}

impl Drop for RunningTask {
    fn drop(&mut self) {
        _ = RUNNING_TASKS.try_with(|running| running.set(running.get().saturating_sub(1)));
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::*;

    /// A panic payload that panics again when it drops.
    struct Payload(Arc<AtomicUsize>);

    impl Drop for Payload {
        fn drop(&mut self) {
            self.0.fetch_add(1, Ordering::Relaxed);
            panic!("the panic payload panics when it drops");
        }
    }

    #[test]
    fn run_contains_a_panic_that_escapes_the_function() {
        // A function from `spawn_blocking` sends its own panic to its `JoinHandle`. This raw body panics outside that.
        let drops = Arc::new(AtomicUsize::new(0));
        let payload = Payload(Arc::clone(&drops));
        let body: QueuedBody = Box::new(move || std::panic::panic_any(payload));

        BlockingTask::new(body, Shutdown::default(), None).run();

        assert_eq!(drops.load(Ordering::Relaxed), 1);
    }
}
