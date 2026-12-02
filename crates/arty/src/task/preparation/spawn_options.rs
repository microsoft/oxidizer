// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use arty_executor::{TaskCompletion, TaskObserver, TaskSet};
use seismograph_runtime::asynchronous::{QueuedTask, TaskHandle};
use seismograph_runtime::{TaskIdentity, TaskProperties};

use crate::core::Thread;
use crate::runtime::hook::TaskObservers;
/// Captures submission metadata before a task crosses threads.
pub(crate) struct SpawnOptions {
    identity: TaskIdentity,
    task: Option<MonitoringTask>,
    observers: Option<TaskObservers>,
}

enum MonitoringTask {
    Created(TaskHandle),
    Queued(QueuedTask),
}

impl SpawnOptions {
    pub(crate) fn context(future_size: usize, parent: Option<TaskIdentity>) -> TaskProperties {
        let mut context = TaskProperties::new().body_size(future_size);
        if let Some(origin) = crate::runtime::monitoring::current_origin() {
            context = context.origin(origin);
        }
        if let Some(parent) = parent {
            context = context.parent(parent.id());
        }
        context
    }

    pub(crate) fn new(runtime: &seismograph_runtime::Runtime, identity: TaskIdentity, context: impl FnOnce() -> TaskProperties) -> Self {
        Self {
            identity,
            task: runtime.async_task(identity, context).map(MonitoringTask::Created),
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

    pub(crate) fn enqueued(mut self, queue_depth: usize) -> Self {
        self.task = self.task.map(|task| match task {
            MonitoringTask::Created(task) => MonitoringTask::Queued(task.enqueued(Self::queue_depth_value(queue_depth))),
            MonitoringTask::Queued(task) => MonitoringTask::Queued(task),
        });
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
        let task = tasks.task(self.identity, future);
        let queued = self.task.map(|task| match task {
            MonitoringTask::Created(task) => task.enqueued(Self::queue_depth_value(tasks.queue_len())),
            MonitoringTask::Queued(task) => task,
        });
        let task = task.observe(instrumentation);
        if let Some(queued) = queued {
            task.monitor(queued).register(completion);
        } else {
            task.register(completion);
        }
    }

    fn queue_depth_value(queue_depth: usize) -> u64 {
        u64::try_from(queue_depth).expect("task queue length fits the platform address space")
    }
}

#[cfg(test)]
mod tests {
    use seismograph::recorder::{Configuration, Policy};
    use seismograph_runtime::Runtime;

    use super::*;

    #[test]
    fn repeated_enqueue_keeps_the_original_monitoring_token() {
        let _monitoring = crate::runtime::monitoring::TEST_LOCK.lock().unwrap();
        seismograph::recorder(Configuration {
            runtime_tasks: Policy::all(false),
            ..Configuration::default()
        });
        let runtime = Runtime::builder("repeated-enqueue").build();
        let options = SpawnOptions::new(&runtime, TaskIdentity::from_location(std::panic::Location::caller()), || {
            SpawnOptions::context(0, None)
        });

        let options = options.enqueued(1).enqueued(2);

        assert!(matches!(options.task, Some(MonitoringTask::Queued(_))));
        seismograph::recorder(Configuration::default());
    }
}
