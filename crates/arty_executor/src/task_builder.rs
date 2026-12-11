// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use crate::{ExecutorShared, TaskCompletion, TaskIdentity, TaskObserver};

/// Configures a task before registering it with an executor.
///
/// Create this builder with [`TaskSet::task`](crate::TaskSet::task). Configuration
/// does not register the future. Dropping the builder drops its inputs
/// without registering a task.
#[derive(derive_more::Debug)]
#[must_use = "call register to submit the task"]
pub struct TaskBuilder<'a, F, I = ()> {
    shared: &'a ExecutorShared,
    identity: TaskIdentity,
    #[debug(skip)]
    future: F,
    #[debug(skip)]
    observer: I,
    monitoring: Option<seismograph_runtime::asynchronous::Task>,
}

impl<'a, F> TaskBuilder<'a, F> {
    pub(crate) fn new(shared: &'a ExecutorShared, identity: TaskIdentity, future: F) -> Self {
        Self {
            shared,
            identity,
            future,
            observer: (),
            monitoring: None,
        }
    }
}

impl<'a, F, I> TaskBuilder<'a, F, I> {
    /// Sets the runtime-owned observer attached to this task.
    pub fn observe<Q>(self, observer: Q) -> TaskBuilder<'a, F, Q>
    where
        Q: TaskObserver,
    {
        TaskBuilder {
            shared: self.shared,
            identity: self.identity,
            future: self.future,
            observer,
            monitoring: self.monitoring,
        }
    }

    /// Attaches native Seismograph lifecycle state.
    pub fn monitor(mut self, task: seismograph_runtime::asynchronous::Task) -> Self {
        self.monitoring = Some(task);
        self
    }
}

impl<F, I> TaskBuilder<'_, F, I>
where
    F: Future + 'static,
    F::Output: 'static,
    I: TaskObserver,
{
    /// Registers the task and its completion target.
    ///
    /// The executor polls the future until it completes. Shutdown can cancel and
    /// drop the future before completion. If shutdown already started, registration
    /// reports cancellation without registering the future.
    ///
    /// Registration does not wake the executor owner. The caller must arrange an
    /// [`execute_cycle`](crate::Executor::execute_cycle) after registration.
    ///
    /// # Panics
    ///
    /// If shutdown rejects the task, a panic while dropping the future propagates to the caller.
    pub fn register(self, completion: impl TaskCompletion<F::Output>) {
        self.shared
            .add_task(self.identity, self.future, self.observer, self.monitoring, completion);
    }
}
