// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use seismograph::recorder::event::{BacktraceCapture, EventClass, EventKind, EventTimestamp, Record};
use seismograph::recorder::is_enabled;
use seismograph::recorder::runtime::{RuntimeEvent, RuntimeId, TaskId};

use crate::{TaskIdentity, TaskOutcome, TaskProperties};

/// Lifecycle instrumentation for one asynchronous task.
///
/// Each method emits only its named event and accepts missing or repeated
/// earlier observations. Retained fields exist only to populate later event
/// payloads and do not enforce a strict task state machine.
#[derive(Debug)]
#[must_use = "call complete when the task reaches a terminal outcome"]
pub struct Task {
    identity: TaskIdentity,
    runtime: RuntimeId,
    body_size: u64,
    ready_at: Option<EventTimestamp>,
    last_poll_finished_at: Option<EventTimestamp>,
    cancel_on_drop: bool,
}

impl Task {
    pub(crate) const fn new(runtime: RuntimeId, identity: TaskIdentity) -> Self {
        Self {
            identity,
            runtime,
            body_size: 0,
            ready_at: None,
            last_poll_finished_at: None,
            cancel_on_drop: false,
        }
    }

    /// Records that the runtime spawned this task.
    ///
    /// Calls `properties` only when runtime task recording is enabled.
    #[inline]
    pub fn spawned(&mut self, properties: impl FnOnce() -> TaskProperties) {
        self.spawned_with(properties, EventTimestamp::now);
    }

    fn spawned_with(&mut self, properties: impl FnOnce() -> TaskProperties, now: impl FnOnce() -> EventTimestamp) {
        self.cancel_on_drop = true;
        if !is_enabled(EventClass::RuntimeTask) {
            return;
        }
        let properties = properties();
        self.body_size = encode_body_size(properties.body_size);
        self.record_observation(
            now(),
            EventKind::TaskSpawned,
            properties.parent.map_or(0, TaskId::get),
            self.body_size,
            BacktraceCapture::Configured,
        );
    }

    /// Sets the inline task body size in bytes reported on later poll-finish events.
    #[inline]
    pub fn set_body_size(&mut self, body_size: usize) {
        self.body_size = encode_body_size(body_size);
    }

    /// Returns the caller-assigned task identity.
    #[inline]
    #[must_use]
    pub const fn identity(&self) -> TaskIdentity {
        self.identity
    }

    /// Records that the task became ready for another poll.
    ///
    /// Pass the timestamp from the accepted wake. Call this method immediately
    /// before the next poll.
    #[inline]
    pub fn ready(&mut self, ready_at: EventTimestamp) {
        self.ready_at = Some(ready_at);
        self.record_observation(ready_at, EventKind::TaskReady, 0, 0, BacktraceCapture::Never);
    }

    /// Records the start of one poll.
    ///
    /// Pass `true` for `initial` when this is the task's first poll, and
    /// `false` for subsequent polls.
    #[inline]
    #[expect(
        clippy::needless_pass_by_ref_mut,
        reason = "public lifecycle mutation methods intentionally use a consistent mutable receiver"
    )]
    pub fn poll_started(&mut self, initial: bool) {
        self.poll_started_with(initial, EventTimestamp::now);
    }

    fn poll_started_with(&self, initial: bool, now: impl FnOnce() -> EventTimestamp) {
        seismograph::record(EventClass::RuntimeTask, || {
            let at = now();
            let scheduling_delay = self.ready_at.zip(self.last_poll_finished_at).map_or(0, |(ready_at, finished_at)| {
                crate::runtime::duration_nanos(at, ready_at.max(finished_at))
            });
            Some(runtime_record(
                at,
                EventKind::TaskPollStarted,
                self,
                0,
                scheduling_delay,
                u64::from(initial),
                BacktraceCapture::Never,
            ))
        });
    }

    /// Records the end of one poll.
    #[inline]
    pub fn poll_finished(&mut self) {
        self.poll_finished_with(is_enabled(EventClass::RuntimeTask), EventTimestamp::now, Self::record_event);
    }

    /// Runs the poll-finish transition with injected clock and recording callbacks.
    ///
    /// The injection lets unit tests verify timestamp state without using the
    /// process-wide recorder.
    fn poll_finished_with(
        &mut self,
        recording_enabled: bool,
        now: impl FnOnce() -> EventTimestamp,
        record: impl FnOnce(&dyn Fn() -> Record),
    ) {
        // #[gamma::skip(stmt.delete_assign, tag = "equivalent", reason = "ready timestamps precede poll completion, so a stale value cannot exceed last_poll_finished_at in the next max() calculation")]
        self.ready_at = None;
        if !recording_enabled {
            self.last_poll_finished_at = None;
            return;
        }
        let finished_at = now();
        record(&|| {
            runtime_record(
                finished_at,
                EventKind::TaskPollFinished,
                self,
                0,
                self.body_size,
                0,
                BacktraceCapture::Never,
            )
        });
        self.last_poll_finished_at = Some(finished_at);
    }

    /// Records the terminal task outcome.
    ///
    /// Completed and panicked outcomes use the most recent poll-finish
    /// timestamp. Call [`Self::poll_finished`] before this method when a poll
    /// returns or panics, so snapshot models associate the outcome with that
    /// poll.
    #[inline]
    pub fn complete(&mut self, outcome: TaskOutcome) {
        self.record_terminal(outcome, EventTimestamp::now);
        self.cancel_on_drop = false;
    }

    fn record_terminal(&self, outcome: TaskOutcome, now: impl FnOnce() -> EventTimestamp) {
        self.record_terminal_with(is_enabled(EventClass::RuntimeTask), outcome, now, Self::record_event);
    }

    /// Runs the terminal transition with injected clock and recording callbacks.
    fn record_terminal_with(
        &self,
        recording_enabled: bool,
        outcome: TaskOutcome,
        now: impl FnOnce() -> EventTimestamp,
        record: impl FnOnce(&dyn Fn() -> Record),
    ) {
        if !recording_enabled {
            return;
        }
        let kind = match outcome {
            TaskOutcome::Completed => EventKind::TaskCompleted,
            TaskOutcome::Cancelled => EventKind::TaskCanceled,
            TaskOutcome::Panicked => EventKind::TaskPanicked,
        };
        let backtrace = if outcome == TaskOutcome::Panicked {
            BacktraceCapture::Configured
        } else {
            BacktraceCapture::Never
        };
        let at = Self::terminal_timestamp(self.last_poll_finished_at, outcome, now);
        record(&|| runtime_record(at, kind, self, 0, 0, 0, backtrace));
    }

    fn terminal_timestamp(
        last_poll_finished_at: Option<EventTimestamp>,
        outcome: TaskOutcome,
        now: impl FnOnce() -> EventTimestamp,
    ) -> EventTimestamp {
        match outcome {
            TaskOutcome::Completed | TaskOutcome::Panicked => last_poll_finished_at.unwrap_or_else(now),
            TaskOutcome::Cancelled => now(),
        }
    }

    fn record_observation(&self, at: EventTimestamp, kind: EventKind, related_id: u64, value_0: u64, backtrace: BacktraceCapture) {
        Self::record_event(&|| runtime_record(at, kind, self, related_id, value_0, 0, backtrace));
    }

    /// Sends an event through the runtime recorder after lazily building it.
    fn record_event(build: &dyn Fn() -> Record) {
        seismograph::record(EventClass::RuntimeTask, || Some(build()));
    }
}

impl Drop for Task {
    fn drop(&mut self) {
        if self.cancel_on_drop {
            self.record_terminal(TaskOutcome::Cancelled, EventTimestamp::now);
        }
    }
}

fn encode_body_size(body_size: usize) -> u64 {
    // #[gamma::skip(expr.decrement, reason = "usize always fits u64 on supported targets, so the u64::MAX fallback is unreachable")]
    u64::try_from(body_size).unwrap_or(u64::MAX)
}

fn runtime_record(
    timestamp: EventTimestamp,
    kind: EventKind,
    task: &Task,
    related_id: u64,
    value_0: u64,
    value_1: u64,
    backtrace: BacktraceCapture,
) -> Record {
    Record::runtime(
        timestamp,
        kind,
        RuntimeEvent::new(task.runtime)
            .subject_id(task.identity.id().get())
            .related_id(related_id)
            .value_0(value_0)
            .value_1(value_1),
        backtrace,
    )
    .location(task.identity.location())
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;

    use super::*;

    #[test]
    fn terminal_timestamp_reuses_the_latest_poll_and_distinguishes_cancellation() {
        let finished = EventTimestamp::from_ticks(17);
        assert_eq!(
            Task::terminal_timestamp(Some(finished), TaskOutcome::Completed, || panic!(
                "a completed task reuses its poll timestamp"
            )),
            finished
        );
        assert_eq!(
            Task::terminal_timestamp(Some(finished), TaskOutcome::Panicked, || panic!(
                "a panicked task reuses its poll timestamp"
            )),
            finished
        );
        assert_eq!(
            Task::terminal_timestamp(Some(finished), TaskOutcome::Cancelled, || EventTimestamp::from_ticks(23)),
            EventTimestamp::from_ticks(23)
        );
        assert_eq!(
            Task::terminal_timestamp(None, TaskOutcome::Panicked, || EventTimestamp::from_ticks(29)),
            EventTimestamp::from_ticks(29)
        );
    }

    #[test]
    fn disabled_terminal_recording_does_not_sample_time_or_emit_a_record() {
        let identity = TaskIdentity::from_location(std::panic::Location::caller());
        let runtime = RuntimeId::from_raw(1).unwrap();
        let task = Task::new(runtime, identity);

        task.record_terminal_with(
            false,
            TaskOutcome::Completed,
            || panic!("clock must not be sampled when recording is disabled"),
            |_| panic!("record must not be emitted when recording is disabled"),
        );
    }

    #[test]
    fn disabled_poll_finish_clears_timestamps_and_resume_stores_the_new_timestamp() {
        let identity = TaskIdentity::from_location(std::panic::Location::caller());
        let runtime = RuntimeId::from_raw(1).unwrap();
        let mut task = Task::new(runtime, identity);
        task.ready_at = Some(EventTimestamp::from_ticks(5));
        task.last_poll_finished_at = Some(EventTimestamp::from_ticks(11));
        let recorded = Cell::new(0);

        task.poll_finished_with(
            false,
            || panic!("disabled recording must not read the clock"),
            |_| panic!("disabled recording must not build an event"),
        );

        assert_eq!((task.ready_at, task.last_poll_finished_at), (None, None));
        assert_eq!(recorded.get(), 0);

        task.ready_at = Some(EventTimestamp::from_ticks(17));
        task.poll_finished_with(
            true,
            || EventTimestamp::from_ticks(23),
            |build| {
                _ = build();
                recorded.set(recorded.get() + 1);
            },
        );

        assert_eq!(task.ready_at, None);
        assert_eq!(task.last_poll_finished_at, Some(EventTimestamp::from_ticks(23)));
        assert_eq!(recorded.get(), 1);
    }

    #[test]
    fn terminal_record_reuses_saved_poll_timestamp_except_for_cancellation() {
        let identity = TaskIdentity::from_location(std::panic::Location::caller());
        let runtime = RuntimeId::from_raw(1).unwrap();
        let task = Task {
            last_poll_finished_at: Some(EventTimestamp::from_ticks(17)),
            ..Task::new(runtime, identity)
        };

        for (outcome, kind, backtrace, expected) in [
            (
                TaskOutcome::Completed,
                EventKind::TaskCompleted,
                BacktraceCapture::Never,
                EventTimestamp::from_ticks(17),
            ),
            (
                TaskOutcome::Panicked,
                EventKind::TaskPanicked,
                BacktraceCapture::Configured,
                EventTimestamp::from_ticks(17),
            ),
            (
                TaskOutcome::Cancelled,
                EventKind::TaskCanceled,
                BacktraceCapture::Never,
                EventTimestamp::from_ticks(23),
            ),
        ] {
            let mut recorded = None;
            task.record_terminal_with(
                true,
                outcome,
                || EventTimestamp::from_ticks(23),
                |build| {
                    recorded = Some(build());
                },
            );
            assert_eq!(recorded, Some(runtime_record(expected, kind, &task, 0, 0, 0, backtrace)));
        }

        let task = Task {
            last_poll_finished_at: None,
            ..Task::new(runtime, identity)
        };
        let mut recorded = None;
        task.record_terminal_with(
            true,
            TaskOutcome::Completed,
            || EventTimestamp::from_ticks(29),
            |build| {
                recorded = Some(build());
            },
        );
        assert_eq!(
            recorded,
            Some(runtime_record(
                EventTimestamp::from_ticks(29),
                EventKind::TaskCompleted,
                &task,
                0,
                0,
                0,
                BacktraceCapture::Never,
            ))
        );
    }
}
