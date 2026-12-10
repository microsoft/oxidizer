// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use arty_executor::{TaskCompletion, TaskObserver, TaskSet};
use seismograph_runtime::asynchronous::Task;
use seismograph_runtime::{TaskIdentity, TaskProperties};

use super::deferred_task::DeferredTask;
use crate::core::Thread;
use crate::runtime::hook::TaskObservers;
use crate::task::Context;
/// Captures submission metadata before a task crosses threads.
pub(crate) struct SpawnOptions {
    identity: TaskIdentity,
    task: Option<Task>,
    observers: Option<TaskObservers>,
}

impl SpawnOptions {
    pub(crate) fn context(future_size: usize, parent: Option<TaskIdentity>) -> TaskProperties {
        let mut context = TaskProperties::new().body_size(future_size);
        if let Some(parent) = parent {
            context = context.parent(parent.id());
        }
        context
    }

    pub(crate) fn future_context<FF, F>(_: &FF, parent: Option<TaskIdentity>) -> TaskProperties
    where
        FF: FnOnce(Context) -> F,
        F: Future,
    {
        Self::context(size_of::<DeferredTask<FF, F>>(), parent)
    }

    pub(crate) fn new(runtime: &seismograph_runtime::Runtime, identity: TaskIdentity, context: impl FnOnce() -> TaskProperties) -> Self {
        let mut task = runtime.async_task(identity);
        if let Some(task) = &mut task {
            task.spawned(context);
        }
        Self {
            identity,
            task,
            observers: None,
        }
    }

    pub(crate) const fn identity(&self) -> TaskIdentity {
        self.identity
    }

    pub(crate) fn observed_by(mut self, observers: Option<TaskObservers>) -> Self {
        self.observers = observers;
        self
    }

    pub(crate) fn register<F, T>(self, destination: &Thread, tasks: &TaskSet, future: F, completion: T)
    where
        F: IntoFuture + 'static,
        F::Output: 'static,
        T: TaskCompletion<F::Output>,
    {
        let mut options = self;
        let Some(observers) = options.observers.take() else {
            options.register_with(tasks, future, completion, ());
            return;
        };
        let observers = observers.relocate_to(destination);
        match observers.into_single() {
            Ok(observer) => options.register_with(tasks, future, completion, observer),
            Err(observers) => options.register_with(tasks, future, completion, observers),
        }
    }

    fn register_with<F, T, I>(self, tasks: &TaskSet, future: F, completion: T, instrumentation: I)
    where
        F: IntoFuture + 'static,
        F::Output: 'static,
        T: TaskCompletion<F::Output>,
        I: TaskObserver,
    {
        let task = tasks.task(self.identity, future).observe(instrumentation);
        if let Some(monitoring) = self.task {
            task.monitor(monitoring).register(completion);
        } else {
            task.register(completion);
        }
    }
}
