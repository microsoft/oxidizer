// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use crate::runtime::config::RuntimeName;
use crate::runtime::dispatch::DispatcherClient;
use crate::runtime::error::Error;
use crate::runtime::threads::{Worker, attach};

/// Lets threads join a runtime as async workers.
///
/// A [`Pool`](crate::runtime::threads::Pool) receives the registry in
/// [`start`](crate::runtime::threads::Pool::start), and can keep it to attach threads later. The
/// registry works from any thread, and does not keep the runtime alive. A task receives it only if
/// your code passes it to the task.
#[derive(Clone, Debug)]
pub struct ThreadRegistry {
    dispatcher: DispatcherClient,
}

impl ThreadRegistry {
    pub(crate) const fn new(dispatcher: DispatcherClient) -> Self {
        Self { dispatcher }
    }

    /// Makes the calling thread an async worker of this runtime.
    ///
    /// The thread runs tasks while it calls [`Worker::run`]. The worker runs the tasks that start on
    /// it, the tasks that name it in [`Scheduler::spawn_at`](crate::task::Scheduler::spawn_at), and
    /// the tasks that its pool returns from
    /// [`Pool::request_remote`](crate::runtime::threads::Pool::request_remote).
    /// [`RuntimeControl::workers`](crate::runtime::RuntimeControl::workers) lists the worker.
    ///
    /// The [`Thread`](crate::core::Thread) of the worker records the ID of this thread. If `many_cpus`
    /// pinned the thread to the processors of one memory region, it also records that region as the
    /// NUMA node. Otherwise the NUMA node is 0. Pin the thread before it attaches.
    ///
    /// # Errors
    ///
    /// Returns an [`Error`] if runtime shutdown started, if the thread is already an async worker of
    /// any runtime, or if it runs a blocking function.
    pub fn attach_worker(&self) -> Result<Worker, Error> {
        attach(&self.dispatcher)
    }

    pub(crate) fn runtime_name(&self) -> RuntimeName {
        self.dispatcher.core().with_services(|services| services.name.clone())
    }
}
