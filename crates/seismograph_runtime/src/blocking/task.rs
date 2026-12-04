// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use seismograph::recorder::event::{BacktraceCapture, EventClass, EventKind, EventTimestamp, Record};
use seismograph::recorder::is_enabled;
use seismograph::recorder::runtime::{RuntimeEvent, RuntimeId, TaskId};

use crate::{TaskIdentity, TaskOutcome, TaskProperties};

/// Lifecycle instrumentation for one blocking task.
#[derive(Debug)]
#[must_use = "call complete when the task reaches a terminal outcome"]
pub struct Task {
    identity: TaskIdentity,
    runtime: RuntimeId,
    body_size: u64,
    enqueued_at: Option<EventTimestamp>,
    started_at: Option<EventTimestamp>,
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
            started_at: None,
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
            EventKind::BlockingTaskSpawned,
            properties.parent.map_or(0, TaskId::get),
            self.body_size,
            0,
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
        self.record_observation(at, EventKind::BlockingTaskEnqueued, 0, queue_len, 0, BacktraceCapture::Configured);
    }

    /// Records the start of blocking execution on the current thread.
    #[inline]
    pub fn started(&mut self) {
        // #[gamma::skip(cond.always_false, tag = "equivalent", reason = "record_observation independently skips recording when RuntimeTask is disabled, so this guard only avoids reading EventTimestamp::now().")]
        if !is_enabled(EventClass::RuntimeTask) {
            return;
        }
        let started_at = EventTimestamp::now();
        let queue_duration = self
            .enqueued_at
            .map_or(0, |enqueued_at| crate::runtime::duration_nanos(started_at, enqueued_at));
        self.started_at = Some(started_at);
        self.record_observation(
            started_at,
            EventKind::BlockingTaskStarted,
            0,
            queue_duration,
            self.body_size,
            BacktraceCapture::Never,
        );
    }

    /// Records the terminal task outcome.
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
        let finished_at = EventTimestamp::now();
        let duration = self
            .started_at
            .map_or(0, |started_at| crate::runtime::duration_nanos(finished_at, started_at));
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
        self.record_observation(finished_at, kind, 0, duration, 0, backtrace);
    }

    fn record_observation(
        &self,
        at: EventTimestamp,
        kind: EventKind,
        related_id: u64,
        value_0: u64,
        value_1: u64,
        backtrace: BacktraceCapture,
    ) {
        seismograph::record(EventClass::RuntimeTask, || {
            Some(runtime_record(at, kind, self, related_id, value_0, value_1, backtrace))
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
