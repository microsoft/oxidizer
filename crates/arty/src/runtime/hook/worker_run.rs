// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use std::marker::PhantomData;

use thread_aware::Thread;

/// A hook event that wraps the run loop of an async worker.
///
/// Call [`run`](Self::run) inside the callback to drive the worker so stack-scoped state stays
/// active while the worker runs. Multiple hooks nest in registration order. Returning an error
/// before or after `run` stops the runtime. In signatures, write this type as `WorkerRun<'static>`.
///
/// # Examples
///
/// ```
/// # use arty::runtime::Runtime;
/// # use arty::runtime::hook::{HookFn, WorkerRun};
/// let hook = HookFn::<WorkerRun, _>::new((), |event, ()| {
///     // Set up per-thread state here.
///     event.run();
///     // Tear down per-thread state here.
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

    /// Drives the worker inside any inner hooks.
    ///
    /// Returns when runtime shutdown reaches the worker, or when a new hook wraps the run loop
    /// again. If the callback returns `Ok(())` without calling this method, Arty drives the worker
    /// afterward.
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
