// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use seismograph::recorder::event::EventTimestamp;
use seismograph_runtime::asynchronous::Task;
use seismograph_runtime::{TaskIdentity, TaskOutcome};

use crate::ExecutorShared;

// Keep monitoring as a thin adapter. The monitored state stores only the
// Seismograph task handle. The unmonitored state must remain zero-sized.
// Do not reconstruct task state here. seismograph_model owns lifecycle
// reconstruction.

#[cfg(test)]
pub(crate) static RECORDER_TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

pub(crate) trait MonitoringState: 'static {
    fn poll_recorded_started(&mut self, identity: TaskIdentity, shared: &ExecutorShared, ready_at: Option<EventTimestamp>);

    fn poll_recorded_finished(&mut self, identity: TaskIdentity, shared: &ExecutorShared, body_size: usize, outcome: Option<TaskOutcome>);

    fn poll_silent_finished(&mut self, outcome: Option<TaskOutcome>);

    fn cancelled(&mut self, identity: TaskIdentity, shared: &ExecutorShared, recorded_poll: bool);
}

#[derive(Debug, Default)]
pub(crate) struct Unmonitored;

impl MonitoringState for Unmonitored {
    fn poll_recorded_started(&mut self, identity: TaskIdentity, shared: &ExecutorShared, ready_at: Option<EventTimestamp>) {
        if let Some(mut task) = task(identity, shared) {
            if let Some(ready_at) = ready_at {
                task.ready(ready_at);
            }
            task.poll_started(false);
        }
    }

    fn poll_recorded_finished(&mut self, identity: TaskIdentity, shared: &ExecutorShared, body_size: usize, outcome: Option<TaskOutcome>) {
        if let Some(mut task) = task(identity, shared) {
            task.set_body_size(body_size);
            task.poll_finished();
            if let Some(outcome) = outcome {
                task.complete(outcome);
            }
        }
    }

    fn poll_silent_finished(&mut self, _outcome: Option<TaskOutcome>) {}

    fn cancelled(&mut self, identity: TaskIdentity, shared: &ExecutorShared, recorded_poll: bool) {
        if recorded_poll && let Some(mut task) = task(identity, shared) {
            task.complete(TaskOutcome::Cancelled);
        }
    }
}

fn task(identity: TaskIdentity, shared: &ExecutorShared) -> Option<Task> {
    shared
        .monitoring()
        .expect("recorded executor polls require a monitoring runtime")
        .async_task(identity)
}

#[derive(Debug)]
pub(crate) struct Monitored {
    task: Task,
    initial_poll: bool,
}

impl Monitored {
    pub(crate) const fn new(task: Task) -> Self {
        Self { task, initial_poll: true }
    }
}

impl MonitoringState for Monitored {
    fn poll_recorded_started(&mut self, _identity: TaskIdentity, _shared: &ExecutorShared, ready_at: Option<EventTimestamp>) {
        let initial = self.initial_poll;
        self.initial_poll = false;
        if let Some(ready_at) = ready_at {
            self.task.ready(ready_at);
        }
        self.task.poll_started(initial);
    }

    fn poll_recorded_finished(
        &mut self,
        _identity: TaskIdentity,
        _shared: &ExecutorShared,
        _body_size: usize,
        outcome: Option<TaskOutcome>,
    ) {
        self.task.poll_finished();
        if let Some(outcome) = outcome {
            self.task.complete(outcome);
        }
    }

    fn poll_silent_finished(&mut self, outcome: Option<TaskOutcome>) {
        self.initial_poll = false;
        if let Some(outcome) = outcome {
            self.task.complete(outcome);
        }
    }

    fn cancelled(&mut self, _: TaskIdentity, _: &ExecutorShared, _: bool) {
        self.task.complete(TaskOutcome::Cancelled);
    }
}

#[cfg(test)]
mod tests {
    use super::{MonitoringState as _, Unmonitored};

    #[test]
    fn unmonitored_poll_hooks_ignore_disabled_runtimes() {
        let mut state = Unmonitored;
        let shared = crate::ExecutorShared::new_with_monitoring(
            std::task::Waker::noop().clone(),
            std::thread::current().id(),
            crate::PanicPolicy::IGNORE,
            Some(seismograph_runtime::Runtime::disabled("disabled")),
        );
        let identity = seismograph_runtime::TaskIdentity::from_location(std::panic::Location::caller());

        state.poll_recorded_started(identity, &shared, None);
        state.poll_recorded_finished(identity, &shared, 0, Some(seismograph_runtime::TaskOutcome::Completed));
    }
}
