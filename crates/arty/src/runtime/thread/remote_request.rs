// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use std::task::Waker;

use thread_aware::Thread;

/// A worker request for its next remote task.
///
/// Passed to a [`Pool`](crate::runtime::thread::Pool) in
/// [`request_remote`](crate::runtime::thread::Pool::request_remote) on the requesting worker's
/// thread.
#[derive(Debug)]
pub struct RemoteRequest<'a> {
    thread: &'a Thread,
    waker: &'a Waker,
}

impl<'a> RemoteRequest<'a> {
    pub(crate) const fn new(thread: &'a Thread, waker: &'a Waker) -> Self {
        Self { thread, waker }
    }

    /// Returns the requesting worker.
    #[must_use]
    pub const fn thread(&self) -> &Thread {
        self.thread
    }

    /// Returns the waker of the requesting worker.
    ///
    /// Clone this waker to wake the worker after
    /// [`submit_remote`](crate::runtime::thread::Pool::submit_remote) queues a task for it.
    #[must_use]
    pub const fn waker(&self) -> &Waker {
        self.waker
    }
}
