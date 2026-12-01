// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use std::marker::PhantomData;
use std::task::Waker;

use crate::{Executor, ExecutorContext, PanicPolicy};

/// Builds an instance of [`Executor`].
#[derive(derive_more::Debug)]
#[must_use]
pub struct ExecutorBuilder<C: ExecutorContext> {
    owner_waker: Waker,
    panic_policy: PanicPolicy,
    monitoring: Option<seismograph_runtime::Runtime>,
    #[debug(ignore)]
    context: PhantomData<fn() -> C>,
}

impl<C: ExecutorContext> ExecutorBuilder<C> {
    /// Creates an [`ExecutorBuilder`] with default configuration.
    pub fn new() -> Self {
        Self {
            owner_waker: Waker::noop().clone(),
            panic_policy: PanicPolicy::default(),
            monitoring: None,
            context: PhantomData,
        }
    }

    /// Sets the waker that notifies the executor owner.
    ///
    /// The executor calls `owner_waker` for task wake notifications and
    /// shutdown requests. Registering a task does not call this waker. The
    /// caller must arrange an [`execute_cycle()`][Executor::execute_cycle]
    /// after it registers a task.
    ///
    /// By default, the executor does not notify the owner.
    pub fn owner_waker(mut self, owner_waker: Waker) -> Self {
        self.owner_waker = owner_waker;
        self
    }

    /// Sets how the executor responds to a contained task panic.
    pub fn panic_policy(mut self, policy: PanicPolicy) -> Self {
        self.panic_policy = policy;
        self
    }

    /// Attaches the Seismograph runtime that owns the executor task lifecycle.
    pub fn monitoring(mut self, runtime: seismograph_runtime::Runtime) -> Self {
        self.monitoring = Some(runtime);
        self
    }

    /// Builds the executor with this configuration.
    ///
    /// # Panics
    ///
    /// Panics if another executor is alive on this thread, if this thread
    /// previously used a different context type, or if the context does not
    /// return its previously initialized [`ExecutorSlot`](crate::ExecutorSlot).
    ///
    /// It can also panic if the context's thread-local value was already
    /// destroyed, such as construction from a thread-local destructor.
    #[must_use]
    pub fn build(self) -> Executor<C> {
        Executor::new(self.owner_waker, self.panic_policy, self.monitoring)
    }
}

impl<C: ExecutorContext> Default for ExecutorBuilder<C> {
    fn default() -> Self {
        Self::new()
    }
}
