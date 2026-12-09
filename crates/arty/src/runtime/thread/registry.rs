// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use crate::runtime::config::RuntimeName;
use crate::runtime::dispatch::DispatcherClient;
use crate::runtime::error::Error;
use crate::runtime::thread::{Worker, attach};

/// Lets threads join a runtime as async workers.
///
/// A [`Pool`](crate::runtime::thread::Pool) receives the registry in
/// [`start`](crate::runtime::thread::Pool::start) and can keep it to attach threads later. The
/// registry works from any thread and does not keep the runtime alive.
#[derive(Clone, Debug)]
pub struct Registry {
    dispatcher: DispatcherClient,
}

impl Registry {
    pub(crate) const fn new(dispatcher: DispatcherClient) -> Self {
        Self { dispatcher }
    }

    /// Attaches the calling thread as an async worker of this runtime.
    ///
    /// Drive the returned [`Worker`] with [`run`](Worker::run). Configure any thread affinity
    /// before attaching.
    ///
    /// # Errors
    ///
    /// Returns an [`Error`] if runtime shutdown started, or if the thread is already attached to a
    /// runtime or running a blocking function.
    pub fn attach_worker(&self) -> Result<Worker, Error> {
        attach(&self.dispatcher)
    }

    pub(crate) fn runtime_name(&self) -> RuntimeName {
        self.dispatcher.core().with_services(|services| services.name.clone())
    }
}
