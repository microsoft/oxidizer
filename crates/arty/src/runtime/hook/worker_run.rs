// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use std::marker::PhantomData;

use thread_aware::Thread;

/// A hook event that wraps the run loop of an async worker.
///
/// Arty calls the callback on the worker thread when
/// [`Worker::run`](crate::runtime::threads::Worker::run) starts. Call
/// [`run`](Self::run) in the callback to drive the worker, which runs its tasks,
/// timers, and I/O drivers inside that call. So state on the stack of the callback,
/// for example the context guard of another runtime, lasts while the worker runs.
/// In a function signature, write the hook type as `WorkerRun<'static>`.
///
/// The callbacks of several hooks nest in registration order. The first one is the
/// outermost. A hook runs on every current worker and on each worker that starts
/// later. If you register a hook while a worker runs, the worker leaves all its
/// callbacks at its next cycle and calls them again. A callback must not request
/// runtime shutdown.
///
/// If the setup fails, return an error instead of calling `run`. The worker then
/// does not run, and the runtime stops with that error. An error after `run` also
/// stops the runtime.
///
/// # Examples
///
/// ```
/// # use arty::runtime::Runtime;
/// # use arty::runtime::hook::{HookFn, WorkerRun};
/// let hook = HookFn::<WorkerRun, _>::new((), |event, ()| {
///     // Set up per-thread state here, and return an error if that fails.
///     event.run();
///     // Undo the setup here.
///     Ok(())
/// });
/// # let runtime = Runtime::builder().on(hook).build()?;
/// # runtime.stop()?;
/// # Ok::<(), Box<dyn std::error::Error>>(())
/// ```
#[derive(derive_more::Debug)]
pub struct WorkerRun<'a> {
    thread: &'a Thread,
    #[debug(ignore)]
    next: Option<&'a mut dyn FnMut()>,
    #[debug(ignore)]
    _not_send_sync: PhantomData<*const ()>,
}

impl<'a> WorkerRun<'a> {
    pub(crate) fn new(thread: &'a Thread, next: &'a mut dyn FnMut()) -> Self {
        Self {
            thread,
            next: Some(next),
            _not_send_sync: PhantomData,
        }
    }

    /// Returns the coordinate of the worker thread.
    #[must_use]
    pub const fn thread(&self) -> &Thread {
        self.thread
    }

    /// Drives the worker inside the callbacks of the hooks that come after this one.
    ///
    /// Returns when runtime shutdown reaches the worker, or when a new hook makes
    /// the worker leave its callbacks. Later calls do nothing. If the callback returns
    /// `Ok` without a call to this method, Arty drives the worker after the callback
    /// returns.
    pub fn run(&mut self) {
        if let Some(next) = self.next.take() {
            next();
        }
    }
}

// A hook type must be `'static`. The callback receives the event with the lifetime of the run.
impl super::Hook for WorkerRun<'static> {
    type Event<'a> = WorkerRun<'a>;
}

impl super::private::Sealed for WorkerRun<'static> {}
