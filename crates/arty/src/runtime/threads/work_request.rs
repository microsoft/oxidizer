// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use std::task::Waker;

use thread_aware::Thread;

/// A request from a worker for its next task.
///
/// Arty passes the request to [`Pool::request_remote`](crate::runtime::threads::Pool::request_remote)
/// on the thread of the worker that asks.
#[derive(Debug)]
pub struct WorkRequest<'a> {
    thread: &'a Thread,
    waker: &'a Waker,
}

impl<'a> WorkRequest<'a> {
    pub(crate) const fn new(thread: &'a Thread, waker: &'a Waker) -> Self {
        Self { thread, waker }
    }

    /// Returns the worker that asks.
    #[must_use]
    pub const fn thread(&self) -> &Thread {
        self.thread
    }

    /// Returns the waker of the worker that asks.
    ///
    /// Keep a clone to wake the worker after
    /// [`Pool::submit_remote`](crate::runtime::threads::Pool::submit_remote) received a task for it.
    /// A wake that arrives before the worker sleeps is not lost.
    #[must_use]
    pub const fn waker(&self) -> &Waker {
        self.waker
    }
}
