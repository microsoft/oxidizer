// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use seismograph::recorder::event::{BacktraceCapture, EventClass, EventKind, EventTimestamp, Record};
use seismograph::recorder::is_enabled;
use seismograph::recorder::runtime::{RuntimeEvent, RuntimeId, TaskId};

use crate::{TaskIdentity, TaskOutcome, TaskProperties};

/// Lifecycle instrumentation for one blocking task.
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
    started_at: Option<EventTimestamp>,
    cancel_on_drop: bool,
}

impl Task {
    pub(crate) const fn new(runtime: RuntimeId, identity: TaskIdentity) -> Self {
        Self {
            identity,
            runtime,
            body_size: 0,
            started_at: None,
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
            EventKind::BlockingTaskSpawned,
            properties.parent.map_or(0, TaskId::get),
            self.body_size,
            BacktraceCapture::Configured,
        );
    }

    /// Returns the caller-assigned task identity.
    #[inline]
    #[must_use]
    pub const fn identity(&self) -> TaskIdentity {
        self.identity
    }

    /// Records the start of blocking execution on the current thread.
    ///
    /// If runtime task recording is disabled, this emits no start event and
    /// clears any previously recorded start timestamp. A later terminal event
    /// then reports zero duration unless another start is recorded.
    #[inline]
    pub fn started(&mut self) {
        self.started_with(is_enabled(EventClass::RuntimeTask), EventTimestamp::now, Self::record_event);
    }

    fn started_with(&mut self, recording_enabled: bool, now: impl FnOnce() -> EventTimestamp, record: impl FnOnce(&dyn Fn() -> Record)) {
        if !recording_enabled {
            // An unrecorded start supersedes an earlier recorded start, so a
            // later terminal event cannot measure from a stale timestamp.
            self.started_at = None;
            return;
        }
        let started_at = now();
        self.started_at = Some(started_at);
        record(&|| {
            runtime_record(
                started_at,
                EventKind::BlockingTaskStarted,
                self,
                0,
                0,
                self.body_size,
                BacktraceCapture::Never,
            )
        });
    }

    /// Records the terminal task outcome.
    #[inline]
    pub fn complete(&mut self, outcome: TaskOutcome) {
        self.record_terminal(outcome, EventTimestamp::now);
        self.cancel_on_drop = false;
    }

    fn record_terminal(&self, outcome: TaskOutcome, now: impl FnOnce() -> EventTimestamp) {
        // #[gamma::skip(cond.always_false, tag = "equivalent", reason = "record_observation independently skips recording when RuntimeTask is disabled, so this guard only avoids reading EventTimestamp::now().")]
        if !is_enabled(EventClass::RuntimeTask) {
            return;
        }
        let (finished_at, duration) = Self::terminal_timestamp_and_duration(self.started_at, now);
        let kind = match outcome {
            TaskOutcome::Completed => EventKind::BlockingTaskCompleted,
            TaskOutcome::Cancelled => EventKind::BlockingTaskCanceled,
            TaskOutcome::Panicked => EventKind::BlockingTaskPanicked,
        };
        let backtrace = if outcome == TaskOutcome::Panicked {
            BacktraceCapture::Configured
        } else {
            BacktraceCapture::Never
        };
        self.record_observation(finished_at, kind, 0, duration, backtrace);
    }

    fn terminal_timestamp_and_duration(started_at: Option<EventTimestamp>, now: impl FnOnce() -> EventTimestamp) -> (EventTimestamp, u64) {
        let finished_at = now();
        let duration = started_at.map_or(0, |started_at| crate::runtime::duration_nanos(finished_at, started_at));
        (finished_at, duration)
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
    fn disable_clears_the_start_timestamp_and_resume_uses_the_new_start() {
        let identity = TaskIdentity::from_location(std::panic::Location::caller());
        let runtime = RuntimeId::from_raw(1).unwrap();
        let mut task = Task::new(runtime, identity);
        let recorded = Cell::new(0);

        task.started_with(
            true,
            || EventTimestamp::from_ticks(17),
            |build| {
                _ = build();
                recorded.set(recorded.get() + 1);
            },
        );
        task.started_with(
            false,
            || panic!("disabled recording must not read the clock"),
            |_| panic!("disabled recording must not build an event"),
        );
        assert_eq!(recorded.get(), 1);
        assert_eq!(
            Task::terminal_timestamp_and_duration(task.started_at, || EventTimestamp::from_ticks(23)),
            (EventTimestamp::from_ticks(23), 0)
        );

        task.started_with(
            true,
            || EventTimestamp::from_ticks(29),
            |build| {
                _ = build();
                recorded.set(recorded.get() + 1);
            },
        );
        assert_eq!(recorded.get(), 2);
        assert_eq!(
            Task::terminal_timestamp_and_duration(task.started_at, || EventTimestamp::from_ticks(37)),
            (EventTimestamp::from_ticks(37), 8)
        );
    }
}
