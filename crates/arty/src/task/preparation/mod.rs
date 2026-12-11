// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Task preparation and execution wrappers.
//!
//! Submission code owns admission decisions. These helpers construct executable
//! payloads and register futures into an executor task set.

mod blocking;
mod cleanup;
mod remote;

use arty_executor::{PanicAction, ShutdownCause, TaskCompletion, TaskObserver, TaskPanicPayload, TaskSet};
pub(crate) use blocking::{BlockingJob, prepare_blocking};
pub(crate) use cleanup::discard_panicking_drop;
pub(crate) use remote::RemoteFutureFactory;
use seismograph_runtime::asynchronous::Task as MonitoringTask;
use seismograph_runtime::{TaskIdentity, TaskOutcome, TaskProperties};

use crate::runtime::hook::PollObservers;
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
/// A panic in `future_factory` completes the task as panicked and applies the runtime panic policy.
/// Shutdown that starts after admission needs no check here: a stopping executor rejects the
/// future, and a stopping worker cancels it before its first poll.
pub(crate) fn register_factory<FF, F, T>(
    tasks: &TaskSet,
    context: &Context,
    identity: TaskIdentity,
    monitoring: Option<MonitoringTask>,
    observers: Option<PollObservers>,
    future_factory: FF,
    completion: T,
) where
    FF: FnOnce(Context) -> F,
    F: Future + 'static,
    F::Output: 'static,
    T: TaskCompletion<F::Output>,
{
    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| future_factory(context.clone()))) {
        Ok(future) => register_future(tasks, identity, future, observers, monitoring, completion),
        Err(panic) => {
            drop(observers);
            let (panic, cause) = resolve_factory_panic(panic, monitoring, context);
            completion.panicked(panic, cause);
        }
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
    let cause = if action == PanicAction::Shutdown {
        let cause = context.dispatcher().stop(ShutdownCause::panic(panic.as_ref()));
        LocalWorker::begin_executor_shutdown(context.dispatcher(), cause.clone());
        Some(cause)
    } else if let Some(cause) = context.dispatcher().shutdown().cause() {
        LocalWorker::begin_executor_shutdown(context.dispatcher(), cause.clone());
        Some(cause)
    } else {
        None
    };
    (panic, cause)
}

fn register_future<F, T>(
    tasks: &TaskSet,
    identity: TaskIdentity,
    future: F,
    observers: Option<PollObservers>,
    monitoring: Option<MonitoringTask>,
    completion: T,
) where
    F: Future + 'static,
    F::Output: 'static,
    T: TaskCompletion<F::Output>,
{
    let Some(observers) = observers else {
        register_with_observer(tasks, identity, future, (), monitoring, completion);
        return;
    };
    match observers.into_single() {
        Ok(observer) => register_with_observer(tasks, identity, future, observer, monitoring, completion),
        Err(observers) => register_with_observer(tasks, identity, future, observers, monitoring, completion),
    }
}

fn register_with_observer<F, T, I>(
    tasks: &TaskSet,
    identity: TaskIdentity,
    future: F,
    observer: I,
    monitoring: Option<MonitoringTask>,
    completion: T,
) where
    F: Future + 'static,
    F::Output: 'static,
    T: TaskCompletion<F::Output>,
    I: TaskObserver,
{
    let task = tasks.task(identity, future).observe(observer);
    if let Some(monitoring) = monitoring {
        task.monitor(monitoring).register(completion);
    } else {
        task.register(completion);
    }
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))] // Test scaffolding is not runtime behavior.
// Public spawning cannot isolate preparation from registration and executor polling.
mod tests;
