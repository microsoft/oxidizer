// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Demonstrates asynchronous and blocking task lifecycle instrumentation.

use seismograph::recorder::{Configuration, Policy};
use seismograph_runtime::{Runtime, TaskIdentity, TaskOutcome, TaskProperties};

fn main() {
    seismograph::recorder(Configuration::default().runtime_tasks(Policy::enabled()));

    let runtime = Runtime::builder("task-flow").build();

    let async_identity = TaskIdentity::from_location(std::panic::Location::caller());
    let mut task = runtime.async_task(async_identity).expect("runtime task recording is enabled");
    task.spawned(|| TaskProperties::new().body_size(size_of::<u64>()));
    task.poll_started(true);
    task.poll_finished();
    task.poll_started(false);
    task.poll_finished();
    task.complete(TaskOutcome::Completed);

    let blocking_identity = TaskIdentity::from_location(std::panic::Location::caller());
    let mut task = runtime.blocking_task(blocking_identity).expect("runtime task recording is enabled");
    task.spawned(|| TaskProperties::new().body_size(size_of::<u64>()));
    task.started();
    task.complete(TaskOutcome::Completed);
}
