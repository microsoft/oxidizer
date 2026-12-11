// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Task preparation and execution wrappers.
//!
//! Submission code owns admission decisions. These helpers construct executable
//! payloads and register futures into an executor task set.

mod blocking;
mod cleanup;
mod remote;

use arty_executor::{PanicAction, ShutdownCause, TaskCompletion, TaskPanicPayload, TaskSet};
pub(crate) use blocking::{BlockingJob, prepare_blocking};
pub(crate) use cleanup::discard_panicking_drop;
pub(crate) use remote::RemoteFutureFactory;
use seismograph_runtime::asynchronous::Task as MonitoringTask;
use seismograph_runtime::{TaskIdentity, TaskOutcome, TaskProperties};

use crate::runtime::hook::TaskObservers;
use crate::runtime::worker::asynchronous::LocalWorker;
use crate::task::Context;

pub(crate) fn task_properties(body_size: usize, parent: Option<TaskIdentity>) -> TaskProperties {
    let mut properties = TaskProperties::new().body_size(body_size);
    if let Some(parent) = parent {
        properties = properties.parent(parent.id());
    }
    properties
}

pub(crate) fn start_async_monitoring<F: Future>(
    runtime: &seismograph_runtime::Runtime,
    identity: TaskIdentity,
    parent: impl FnOnce() -> Option<TaskIdentity>,
) -> Option<MonitoringTask> {
    let mut task = runtime.async_task(identity)?;
    task.spawned(|| task_properties(size_of::<F>(), parent()));
    Some(task)
}

/// Builds a task future on the current worker and registers it with `tasks`.
///
/// A factory panic completes the task as panicked and applies the runtime panic policy.
pub(crate) fn register_factory<FF, F, T>(
    tasks: &TaskSet,
    context: &Context,
    identity: TaskIdentity,
    monitoring: Option<MonitoringTask>,
    observers: Option<TaskObservers>,
    (future_factory, completion): (FF, T),
) where
    FF: FnOnce(&Context) -> F,
    F: Future + 'static,
    F::Output: 'static,
    T: TaskCompletion<F::Output>,
{
    let observers = observers.map(|observers| observers.relocate_to(context.thread()));
    // Hooks and pool callbacks can start shutdown after the task was accepted.
    if let Some(cause) = context.dispatcher().shutdown().cause() {
        drop(future_factory);
        drop(observers);
        drop(monitoring);
        completion.cancelled(cause);
        return;
    }

    let future = match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| future_factory(context))) {
        Ok(future) => future,
        Err(panic) => {
            drop(observers);
            let (panic, cause) = resolve_factory_panic(panic, monitoring, context);
            completion.panicked(panic, cause);
            return;
        }
    };

    let mut task = tasks.task(identity, future);
    if let Some(monitoring) = monitoring {
        task = task.monitor(monitoring);
    }
    let Some(observers) = observers else {
        task.register(completion);
        return;
    };
    match observers.into_single() {
        Ok(observer) => task.observe(observer).register(completion),
        Err(observers) => task.observe(observers).register(completion),
    }
}

#[cold]
fn resolve_factory_panic(
    panic: TaskPanicPayload,
    monitoring: Option<MonitoringTask>,
    context: &Context,
) -> (TaskPanicPayload, Option<ShutdownCause>) {
    if let Some(mut task) = monitoring {
        task.complete(TaskOutcome::Panicked);
    }
    let (action, panic) = LocalWorker::on_panic(panic);
    let dispatcher = context.dispatcher();
    let cause = if action == PanicAction::Shutdown {
        Some(dispatcher.stop(ShutdownCause::panic(panic.as_ref())))
    } else {
        dispatcher.shutdown().cause()
    };
    if let Some(cause) = &cause {
        LocalWorker::begin_executor_shutdown(dispatcher, cause.clone());
    }
    (panic, cause)
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))] // Test scaffolding is not runtime behavior.
// Public spawning cannot isolate preparation from registration and executor polling.
mod tests;
