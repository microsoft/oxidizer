// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use seismograph::recorder::event::{BacktraceCapture, EventClass, EventKind, EventTimestamp, Record};
use seismograph::recorder::is_enabled;
use seismograph::recorder::runtime::{RuntimeEvent, RuntimeId, TaskId};

use crate::{TaskIdentity, TaskOutcome, TaskProperties};

/// Lifecycle instrumentation for one asynchronous task.
#[derive(Debug)]
#[must_use = "call complete when the task reaches a terminal outcome"]
pub struct Task {
    identity: TaskIdentity,
    runtime: RuntimeId,
    body_size: u64,
    enqueued_at: Option<EventTimestamp>,
    ready_at: Option<EventTimestamp>,
    last_poll_finished_at: Option<EventTimestamp>,
    cancel_on_drop: bool,
}

// Intentional flat storage: these fields retain only values needed by later
// event payloads. They do not represent or validate a task state machine.
// Methods emit only their named event and accept missing or repeated earlier
// observations.

impl Task {
    pub(crate) const fn new(runtime: RuntimeId, identity: TaskIdentity) -> Self {
        Self {
            identity,
            runtime,
            body_size: 0,
            enqueued_at: None,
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
        self.cancel_on_drop = true;
        if !is_enabled(EventClass::RuntimeTask) {
            return;
        }
        let properties = properties();
        self.body_size = encode_body_size(properties.body_size);
        self.record_observation(
            EventTimestamp::now(),
            EventKind::TaskSpawned,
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

    /// Records the task entering a queue.
    #[inline]
    pub fn enqueued(&mut self, queue_len: u64) {
        self.cancel_on_drop = true;
        // #[gamma::skip(cond.always_false, tag = "equivalent", reason = "record_observation independently skips recording when RuntimeTask is disabled, so this guard only avoids reading EventTimestamp::now().")]
        if !is_enabled(EventClass::RuntimeTask) {
            return;
        }
        let at = EventTimestamp::now();
        self.enqueued_at = Some(at);
        self.record_observation(at, EventKind::TaskEnqueued, 0, queue_len, BacktraceCapture::Configured);
    }

    /// Records that an executor materialized this task future for registration.
    #[inline]
    #[expect(
        clippy::needless_pass_by_ref_mut,
        reason = "public lifecycle mutation methods intentionally use a consistent mutable receiver"
    )]
    pub fn materialized(&mut self) {
        seismograph::record(EventClass::RuntimeTask, || {
            let at = EventTimestamp::now();
            let queue_duration = self
                .enqueued_at
                .map_or(0, |enqueued_at| crate::runtime::duration_nanos(at, enqueued_at));
            Some(runtime_record(
                at,
                EventKind::TaskMaterialized,
                self,
                0,
                queue_duration,
                self.body_size,
                BacktraceCapture::Never,
            ))
        });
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
    #[inline]
    #[expect(
        clippy::needless_pass_by_ref_mut,
        reason = "public lifecycle mutation methods intentionally use a consistent mutable receiver"
    )]
    pub fn poll_started(&mut self) {
        seismograph::record(EventClass::RuntimeTask, || {
            let at = EventTimestamp::now();
            let scheduling_delay = self.ready_at.zip(self.last_poll_finished_at).map_or(0, |(ready_at, finished_at)| {
                crate::runtime::duration_nanos(at, ready_at.max(finished_at))
            });
            Some(runtime_record(
                at,
                EventKind::TaskPollStarted,
                self,
                0,
                scheduling_delay,
                0,
                BacktraceCapture::Never,
            ))
        });
    }

    /// Records the end of one poll.
    #[inline]
    pub fn poll_finished(&mut self) {
        // #[gamma::skip(stmt.delete_assign, tag = "equivalent", reason = "ready timestamps precede poll completion, so a stale value cannot exceed last_poll_finished_at in the next max() calculation")]
        self.ready_at = None;
        // #[gamma::skip(cond.always_false, tag = "equivalent", reason = "record_observation independently skips recording when RuntimeTask is disabled, so this guard only avoids reading EventTimestamp::now().")]
        if !is_enabled(EventClass::RuntimeTask) {
            return;
        }
        let finished_at = EventTimestamp::now();
        self.record_observation(finished_at, EventKind::TaskPollFinished, 0, 0, BacktraceCapture::Never);
        self.last_poll_finished_at = Some(finished_at);
    }

    /// Records the terminal task outcome.
    ///
    /// Completed and panicked outcomes use the most recent poll-finish
    /// timestamp. Call [`Self::poll_finished`] before this method when a poll
    /// returns or panics, so snapshot models associate the outcome with that
    /// poll.
    #[inline]
    pub fn complete(mut self, outcome: TaskOutcome) {
        self.record_terminal(outcome);
        self.cancel_on_drop = false;
    }

    fn record_terminal(&self, outcome: TaskOutcome) {
        // #[gamma::skip(cond.always_false, tag = "equivalent", reason = "record_observation independently skips recording when RuntimeTask is disabled, so this guard only avoids reading EventTimestamp::now().")]
        if !is_enabled(EventClass::RuntimeTask) {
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
        let at = match outcome {
            TaskOutcome::Completed | TaskOutcome::Panicked => self.last_poll_finished_at.unwrap_or_else(EventTimestamp::now),
            TaskOutcome::Cancelled => EventTimestamp::now(),
        };
        self.record_observation(at, kind, 0, 0, backtrace);
    }

    fn record_observation(&self, at: EventTimestamp, kind: EventKind, related_id: u64, value_0: u64, backtrace: BacktraceCapture) {
        seismograph::record(EventClass::RuntimeTask, || {
            Some(runtime_record(at, kind, self, related_id, value_0, 0, backtrace))
        });
    }
}

impl Drop for Task {
    fn drop(&mut self) {
        if self.cancel_on_drop {
            self.record_terminal(TaskOutcome::Cancelled);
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
            .type_id(task.identity.descriptor())
            .subject_id(task.identity.id().get())
            .related_id(related_id)
            .value_0(value_0)
            .value_1(value_1),
        backtrace,
    )
}
