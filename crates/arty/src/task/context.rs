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

/// Worker services supplied to an async task.
///
/// Cloning or moving a `Context` does not change its worker or keep the runtime running.
/// Relocating a `Context` rebinds it to the destination worker when that worker belongs to the
/// same runtime.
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
    /// Returns a scheduler for this context's worker.
    ///
    /// Clones target the same worker from any thread.
    #[must_use]
    #[inline]
    pub fn scheduler(&self) -> &Scheduler {
        &self.inner.scheduler
    }

    /// Returns the [`RuntimeControl`] for this runtime.
    #[must_use]
    #[inline]
    pub fn control(&self) -> &RuntimeControl {
        &self.inner.control
    }

    /// Returns this context's worker [`Thread`].
    #[must_use]
    #[inline]
    pub fn thread(&self) -> &Thread {
        &self.inner.thread
    }

    /// Returns this context's worker [`Clock`].
    ///
    /// Keeping the clock does not keep the runtime alive. See [`time`](crate::time) for details.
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
