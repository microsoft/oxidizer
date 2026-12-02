// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use std::fmt::Debug;

use seismograph::recorder::event::EventTimestamp;
use seismograph_runtime::asynchronous::{Poll, QueuedTask, Task};
use seismograph_runtime::{TaskIdentity, TaskOutcome};

use crate::ExecutorShared;

#[cfg(test)]
pub(crate) static RECORDER_TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

pub(crate) trait MonitoringState: Debug + 'static {
    type SilentPoll;
    type RecordedPoll;

    fn poll_silent_started(&mut self, identity: TaskIdentity, shared: &ExecutorShared) -> Self::SilentPoll;

    fn poll_silent_finished(&mut self, poll: Self::SilentPoll, outcome: Option<TaskOutcome>);

    fn poll_recorded_started(
        &mut self,
        identity: TaskIdentity,
        shared: &ExecutorShared,
        ready_at: Option<EventTimestamp>,
    ) -> Self::RecordedPoll;

    fn poll_recorded_finished(&mut self, poll: Self::RecordedPoll, outcome: Option<TaskOutcome>);

    fn cancelled(&mut self, identity: TaskIdentity, shared: &ExecutorShared, recorded_poll: bool);
}

#[derive(Debug, Default)]
/// Zero-sized monitoring state for a task created while recording was off.
///
/// A recorded cycle creates one temporary poll token. It does not retain that
/// token after a pending poll. This keeps unmonitored task storage empty and
/// prevents the executor from inventing missing spawn or queue events.
pub(crate) struct Unmonitored;

impl MonitoringState for Unmonitored {
    type SilentPoll = ();
    type RecordedPoll = Poll;

    fn poll_silent_started(&mut self, _identity: TaskIdentity, _shared: &ExecutorShared) -> Self::SilentPoll {}

    fn poll_silent_finished(&mut self, (): Self::SilentPoll, _outcome: Option<TaskOutcome>) {}

    fn poll_recorded_started(
        &mut self,
        identity: TaskIdentity,
        shared: &ExecutorShared,
        ready_at: Option<EventTimestamp>,
    ) -> Self::RecordedPoll {
        let worker = shared.monitoring().expect("recorded executor polls require a monitoring worker");
        let task = Task::unrecorded(identity, worker, false);
        let task = if let Some(ready_at) = ready_at {
            task.ready(ready_at)
        } else {
            task
        };
        task.poll_started(worker)
    }

    fn poll_recorded_finished(&mut self, poll: Self::RecordedPoll, outcome: Option<TaskOutcome>) {
        let retained = poll.finished(outcome);
        debug_assert!(retained.is_none(), "an unrecorded task poll must not retain lifecycle state");
    }

    fn cancelled(&mut self, identity: TaskIdentity, shared: &ExecutorShared, recorded_poll: bool) {
        cancel_unmonitored(identity, shared, recorded_poll);
    }
}

#[derive(Debug)]
pub(crate) enum Monitored {
    Dormant,
    Queued(QueuedTask),
    Active(Task),
    Polling(Poll),
}

impl Monitored {
    pub(crate) const fn new(queued: QueuedTask) -> Self {
        Self::Queued(queued)
    }

    fn discard(&mut self) {
        let state = std::mem::replace(self, Self::Dormant);
        // This cycle is silent. Do not let a concurrent policy change turn
        // token cleanup into a cancellation event.
        let _state = std::mem::ManuallyDrop::new(state);
    }
}

impl MonitoringState for Monitored {
    type SilentPoll = ();
    type RecordedPoll = ();

    fn poll_silent_started(&mut self, _identity: TaskIdentity, _shared: &ExecutorShared) -> Self::SilentPoll {
        // #[gamma::skip(cond.always_true, tag = "equivalent", reason = "Dormant remains Dormant; Polling is reachable only after an unsupported observer panic.")]
        if matches!(self, Self::Queued(_) | Self::Active(_)) {
            self.discard();
        }
    }

    // #[gamma::skip(fn_value.unit, parameter.default_shadow, cond.always_false, cond.always_true, cond.negate, option.is_some_to_is_none, stmt.delete_call, tag = "equivalent", reason = "poll_silent_started leaves every supported state Dormant, so finishing a silent poll preserves that state for every outcome.")]
    fn poll_silent_finished(&mut self, (): Self::SilentPoll, outcome: Option<TaskOutcome>) {
        if outcome.is_some() {
            self.discard();
        }
    }

    fn poll_recorded_started(
        &mut self,
        identity: TaskIdentity,
        shared: &ExecutorShared,
        ready_at: Option<EventTimestamp>,
    ) -> Self::RecordedPoll {
        let worker = shared.monitoring().expect("recorded executor polls require a monitoring worker");
        let task = match std::mem::replace(self, Self::Dormant) {
            Self::Dormant => Task::unrecorded(identity, worker, true),
            Self::Queued(queued) => queued.activated(worker),
            Self::Active(task) => task,
            Self::Polling(_) => unreachable!("a task cannot start another poll before finishing its current poll"),
        };
        let task = if let Some(ready_at) = ready_at {
            task.ready(ready_at)
        } else {
            task
        };
        *self = Self::Polling(task.poll_started(worker));
    }

    fn poll_recorded_finished(&mut self, (): Self::RecordedPoll, outcome: Option<TaskOutcome>) {
        let Self::Polling(poll) = std::mem::replace(self, Self::Dormant) else {
            unreachable!("only a polling task can finish a poll");
        };
        if let Some(task) = poll.finished(outcome) {
            *self = Self::Active(task);
        }
    }

    fn cancelled(&mut self, identity: TaskIdentity, shared: &ExecutorShared, recorded_poll: bool) {
        // Polling can escape only when an observer violates its non-panicking
        // contract. Do not add recovery state for unsupported observer panics.
        if matches!(self, Self::Dormant) {
            cancel_unmonitored(identity, shared, recorded_poll);
        }
    }
}

fn cancel_unmonitored(identity: TaskIdentity, shared: &ExecutorShared, recorded_poll: bool) {
    if recorded_poll {
        // A prior recorded poll established a partial lifecycle. Complete that
        // lifecycle without storing a token in the zero-sized state.
        let worker = shared.monitoring().expect("recorded executor polls require a monitoring worker");
        drop(Task::unrecorded(identity, worker, true));
    }
}

#[cfg(test)]
mod tests {
    use std::panic::{AssertUnwindSafe, catch_unwind};
    use std::task::Waker;

    use seismograph::recorder::{Configuration, Policy};
    use seismograph_runtime::{Runtime, WorkerMetadata, WorkerRole};

    use super::*;
    use crate::PanicPolicy;

    fn identity() -> TaskIdentity {
        TaskIdentity::from_location(std::panic::Location::caller())
    }

    #[test]
    fn monitoring_states_cover_silent_recorded_and_cancelled_transitions() {
        let _recording = RECORDER_TEST_LOCK.lock().unwrap();
        seismograph::recorder(Configuration {
            runtime_tasks: Policy::all(false),
            ..Configuration::default()
        });
        let runtime = Runtime::builder("executor-monitoring-states").build();
        let worker = runtime.async_worker(WorkerMetadata::new(WorkerRole::Core));
        let shared = ExecutorShared::new_with_monitoring(
            Waker::noop().clone(),
            std::thread::current().id(),
            PanicPolicy::IGNORE,
            Some(worker),
        );

        let mut unmonitored = Unmonitored;
        let poll = unmonitored.poll_recorded_started(identity(), &shared, None);
        unmonitored.poll_recorded_finished(poll, None);
        let poll = unmonitored.poll_recorded_started(identity(), &shared, Some(EventTimestamp::from_ticks(1)));
        unmonitored.poll_recorded_finished(poll, Some(TaskOutcome::Completed));
        unmonitored.cancelled(identity(), &shared, true);

        let queued = runtime
            .async_task(identity(), seismograph_runtime::TaskProperties::default)
            .unwrap()
            .enqueued(0);
        let mut monitored = Monitored::new(queued);
        monitored.poll_recorded_started(identity(), &shared, None);
        monitored.poll_recorded_finished((), None);
        monitored.poll_recorded_started(identity(), &shared, Some(EventTimestamp::from_ticks(1)));
        monitored.poll_recorded_finished((), Some(TaskOutcome::Completed));
        assert!(matches!(monitored, Monitored::Dormant));
        monitored.poll_recorded_started(identity(), &shared, None);
        monitored.poll_recorded_finished((), Some(TaskOutcome::Cancelled));
        assert!(matches!(monitored, Monitored::Dormant));
        monitored.cancelled(identity(), &shared, true);

        let queued = runtime
            .async_task(identity(), seismograph_runtime::TaskProperties::default)
            .unwrap()
            .enqueued(0);
        let mut queued_silent = Monitored::new(queued);
        queued_silent.poll_silent_started(identity(), &shared);
        assert!(matches!(queued_silent, Monitored::Dormant));
        queued_silent.poll_silent_started(identity(), &shared);
        assert!(matches!(queued_silent, Monitored::Dormant));

        let queued = runtime
            .async_task(identity(), seismograph_runtime::TaskProperties::default)
            .unwrap()
            .enqueued(0);
        let mut silent = Monitored::new(queued);
        silent.poll_recorded_started(identity(), &shared, None);
        silent.poll_recorded_finished((), None);
        silent.poll_silent_started(identity(), &shared);
        silent.poll_silent_finished((), None);
        silent.poll_recorded_started(identity(), &shared, None);
        silent.poll_recorded_finished((), None);
        assert!(matches!(silent, Monitored::Active(_)));
        silent.poll_silent_started(identity(), &shared);
        silent.poll_silent_finished((), Some(TaskOutcome::Completed));

        assert_eq!(
            seismograph::recorder::current_thread_events()
                .unwrap()
                .into_iter()
                .filter(|event| event.kind == seismograph::recorder::event::EventKind::TaskReady)
                .count(),
            2
        );

        let queued = runtime
            .async_task(identity(), seismograph_runtime::TaskProperties::default)
            .unwrap()
            .enqueued(0);
        let mut invalid = Monitored::new(queued);
        invalid.poll_recorded_started(identity(), &shared, None);
        assert!(
            catch_unwind(AssertUnwindSafe(|| {
                invalid.poll_recorded_started(identity(), &shared, None);
            }))
            .is_err()
        );
        assert!(
            catch_unwind(AssertUnwindSafe(|| {
                invalid.poll_recorded_finished((), None);
            }))
            .is_err()
        );

        seismograph::recorder(Configuration::default());
    }

    #[test]
    fn monitored_cancellation_synthesizes_only_for_discarded_lifecycle() {
        let _recording = RECORDER_TEST_LOCK.lock().unwrap();
        seismograph::recorder(Configuration {
            runtime_tasks: Policy::all(false),
            ..Configuration::default()
        });
        let runtime = Runtime::builder("executor-monitored-cancellation").build();
        let worker = runtime.async_worker(WorkerMetadata::new(WorkerRole::Core));
        let shared = ExecutorShared::new_with_monitoring(
            Waker::noop().clone(),
            std::thread::current().id(),
            PanicPolicy::IGNORE,
            Some(worker),
        );

        let queued = runtime
            .async_task(identity(), seismograph_runtime::TaskProperties::default)
            .unwrap()
            .enqueued(0);
        let mut active = Monitored::new(queued);
        active.poll_recorded_started(identity(), &shared, None);
        active.poll_recorded_finished((), None);
        let cancellations = seismograph::recorder::current_thread_events()
            .unwrap()
            .into_iter()
            .filter(|event| event.kind == seismograph::recorder::event::EventKind::TaskCanceled)
            .count();
        active.cancelled(identity(), &shared, true);
        assert_eq!(
            seismograph::recorder::current_thread_events()
                .unwrap()
                .into_iter()
                .filter(|event| event.kind == seismograph::recorder::event::EventKind::TaskCanceled)
                .count(),
            cancellations
        );

        let queued = runtime
            .async_task(identity(), seismograph_runtime::TaskProperties::default)
            .unwrap()
            .enqueued(0);
        let mut discarded = Monitored::new(queued);
        discarded.poll_recorded_started(identity(), &shared, None);
        discarded.poll_recorded_finished((), None);
        discarded.poll_silent_started(identity(), &shared);
        discarded.cancelled(identity(), &shared, true);
        assert_eq!(
            seismograph::recorder::current_thread_events()
                .unwrap()
                .into_iter()
                .filter(|event| event.kind == seismograph::recorder::event::EventKind::TaskCanceled)
                .count(),
            cancellations + 1
        );

        seismograph::recorder(Configuration::default());
    }
}
