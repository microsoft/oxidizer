// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Access to a worker's scheduler, clock, and I/O.

use performables::arc::Arc;
use thread_aware::{Thread, ThreadAware};
use tick::Clock;

use crate::io::Io;
use crate::runtime::RuntimeControl;
use crate::runtime::dispatch::DispatcherClient;
use crate::task::scheduler::Scheduler;

/// Services supplied to an async task on its worker.
///
/// Arty passes a new `Context` to the function that creates the future of a task. It is not
/// `std::task::Context`, which Rust passes to the `poll` method of a future. Cloning or moving a
/// `Context` does not change its worker or keep its runtime running.
///
/// The functions of [`Scheduler::spawn_anywhere`] and [`Scheduler::spawn_at`] receive only their
/// data. A `Context` in that data relocates to the worker of the task if that worker is ready and
/// belongs to the same runtime. Otherwise the context stays unchanged.
#[derive(Debug, Clone)]
pub struct Context {
    inner: Arc<ContextInner>,
}

#[derive(Debug, Clone)]
struct ContextInner {
    scheduler: Scheduler,
    control: RuntimeControl,
    thread: Thread,
    clock: Clock,
    io: Io,
}

impl Context {
    /// Returns a scheduler that creates tasks on this context's worker.
    ///
    /// A clone targets the same worker, even on another thread. To let the thread
    /// pool choose a worker, use [`Scheduler::spawn_anywhere`].
    ///
    /// # Examples
    ///
    /// ```
    /// # #[cfg(all(feature = "macros", feature = "rt"))]
    /// # #[arty::main]
    /// # async fn main(cx: arty::task::Context) -> Result<(), arty::task::JoinError> {
    /// let task = cx.scheduler().spawn(async |child| child.thread().id());
    /// assert_eq!(task.await?, cx.thread().id());
    /// # Ok(())
    /// # }
    /// # #[cfg(not(all(feature = "macros", feature = "rt")))] fn main() {}
    /// ```
    #[must_use]
    #[inline]
    pub fn scheduler(&self) -> &Scheduler {
        &self.inner.scheduler
    }

    /// Returns runtime-wide control available to this task.
    ///
    /// Use [`RuntimeControl::workers`] to list the runtime's workers.
    /// Use [`RuntimeControl::shutdown`] to request shutdown without waiting.
    #[must_use]
    #[inline]
    pub fn control(&self) -> &RuntimeControl {
        &self.inner.control
    }

    /// Returns this context's worker details, including its thread and NUMA node.
    ///
    /// # Examples
    ///
    /// ```
    /// # #[cfg(all(feature = "macros", feature = "rt"))]
    /// # #[arty::main]
    /// # async fn main(cx: arty::task::Context) {
    /// assert_eq!(cx.thread().id(), std::thread::current().id());
    /// # }
    /// # #[cfg(not(all(feature = "macros", feature = "rt")))] fn main() {}
    /// ```
    #[must_use]
    #[inline]
    pub fn thread(&self) -> &Thread {
        &self.inner.thread
    }

    /// Returns this context's worker clock.
    ///
    /// Use it for time queries, delays, stopwatches, and timeouts. The runtime
    /// wakes tasks when their timers expire while the worker runs. With controlled
    /// time, use `ClockControl` to advance time. Keeping the clock does not keep
    /// that worker alive. See [`time`](crate::time) for examples.
    #[must_use]
    #[inline]
    pub fn clock(&self) -> &Clock {
        &self.inner.clock
    }

    /// Returns access to this runtime's I/O contexts.
    #[must_use]
    #[inline]
    pub fn io(&self) -> &Io {
        &self.inner.io
    }
}

impl ThreadAware for Context {
    // #[gamma::skip(parameter.default_shadow, reason = "The source argument is unused; the stored coordinate supplies the actual source.")]
    fn relocate(&mut self, _source: Option<&Thread>, destination: &Thread) {
        if self.inner.thread == *destination {
            return;
        }

        // The scheduler validates runtime ownership before resolving a worker.
        let Some(worker) = self.inner.scheduler.resolve_worker(destination) else {
            return;
        };
        let inner = Arc::make_mut(&mut self.inner);
        let source = inner.thread.clone();

        inner.scheduler.relocate_to_worker(destination, worker);
        inner.thread = destination.clone();
        inner.clock.relocate(Some(&source), destination);
        // #[gamma::skip(option.some_to_none, reason = "Io::relocate ignores its source argument and resolves only destination ownership.")]
        inner.io.relocate(Some(&source), destination);
    }
}

impl Context {
    pub(crate) fn new(dispatcher: DispatcherClient, clock: Clock, io: Io, thread: Thread) -> Self {
        Self {
            inner: Arc::new(ContextInner {
                scheduler: Scheduler::new(dispatcher.clone(), thread.clone()),
                control: RuntimeControl::new(dispatcher),
                thread,
                clock,
                io,
            }),
        }
    }

    pub(crate) fn dispatcher(&self) -> &DispatcherClient {
        &self.inner.scheduler.dispatcher
    }
}

impl AsRef<Scheduler> for Context {
    #[inline]
    fn as_ref(&self) -> &Scheduler {
        self.scheduler()
    }
}

impl AsRef<Clock> for Context {
    #[inline]
    fn as_ref(&self) -> &Clock {
        self.clock()
    }
}
