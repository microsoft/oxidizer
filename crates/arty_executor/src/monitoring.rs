// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use seismograph::recorder::event::EventTimestamp;
use seismograph_runtime::asynchronous::Task;
use seismograph_runtime::{TaskIdentity, TaskOutcome};

use crate::ExecutorShared;

// Keep monitoring as a thin adapter. The monitored state stores only the
// Seismograph task handle. The unmonitored state must remain zero-sized.
// Do not reconstruct task state here. Do not synthesize shutdown events for an
// unmonitored task. seismograph_model owns lifecycle reconstruction.

#[cfg(test)]
pub(crate) static RECORDER_TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

pub(crate) trait MonitoringState: 'static {
    fn poll_recorded_started(&mut self, identity: TaskIdentity, shared: &ExecutorShared, ready_at: Option<EventTimestamp>);

    fn poll_recorded_finished(&mut self, identity: TaskIdentity, shared: &ExecutorShared, outcome: Option<TaskOutcome>);

    fn cancelled(&mut self);
}

#[derive(Debug, Default)]
pub(crate) struct Unmonitored;

impl MonitoringState for Unmonitored {
    fn poll_recorded_started(&mut self, identity: TaskIdentity, shared: &ExecutorShared, ready_at: Option<EventTimestamp>) {
        if let Some(mut task) = task(identity, shared) {
            if let Some(ready_at) = ready_at {
                task.ready(ready_at);
            }
            task.poll_started();
        }
    }

    fn poll_recorded_finished(&mut self, identity: TaskIdentity, shared: &ExecutorShared, outcome: Option<TaskOutcome>) {
        if let Some(mut task) = task(identity, shared) {
            task.poll_finished();
            if let Some(outcome) = outcome {
                task.complete(outcome);
            }
        }
    }

    fn cancelled(&mut self) {}
}

fn task(identity: TaskIdentity, shared: &ExecutorShared) -> Option<Task> {
    shared
        .monitoring()
        .expect("recorded executor polls require a monitoring runtime")
        .async_task(identity)
}

#[derive(Debug)]
pub(crate) struct Monitored {
    task: Option<Task>,
}

impl Monitored {
    pub(crate) const fn new(task: Task) -> Self {
        Self { task: Some(task) }
    }
}

impl MonitoringState for Monitored {
    fn poll_recorded_started(&mut self, _identity: TaskIdentity, _shared: &ExecutorShared, ready_at: Option<EventTimestamp>) {
        let task = self.task.as_mut().expect("a live monitored task retains its lifecycle handle");
        task.materialized();
        if let Some(ready_at) = ready_at {
            task.ready(ready_at);
        }
        task.poll_started();
    }

    fn poll_recorded_finished(&mut self, _identity: TaskIdentity, _shared: &ExecutorShared, outcome: Option<TaskOutcome>) {
        if let Some(outcome) = outcome {
            let mut task = self.task.take().expect("a terminal monitored poll retains its lifecycle handle");
            task.poll_finished();
            task.complete(outcome);
        } else {
            self.task
                .as_mut()
                .expect("a pending monitored poll retains its lifecycle handle")
                .poll_finished();
        }
    }

    fn cancelled(&mut self) {
        if let Some(task) = self.task.take() {
            task.complete(TaskOutcome::Cancelled);
        }
    }
}
