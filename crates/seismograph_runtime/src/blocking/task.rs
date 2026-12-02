// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use seismograph::recorder::event::{BacktraceCapture, EventClass, EventKind, EventTimestamp, Record};
use seismograph::recorder::is_enabled;
use seismograph::recorder::runtime::{RuntimeEvent, RuntimeId, TaskId, TypeDescriptorId, WorkerId};

use crate::{TaskIdentity, TaskOutcome, TaskProperties};

#[derive(Clone, Copy, Debug)]
struct TaskData {
    identity: TaskIdentity,
    runtime: RuntimeId,
    backtrace: BacktraceCapture,
    recorded: bool,
}

#[derive(Clone, Copy, Debug)]
struct QueueData {
    task: TaskData,
    parent: Option<TaskId>,
    body_size: u64,
    enqueued_at: Option<EventTimestamp>,
}

/// A blocking task created before it enters a queue.
#[derive(Debug)]
#[must_use = "enqueue the task handle or drop it to finish the spawned lifecycle"]
pub struct TaskHandle {
    data: QueueData,
    origin: Option<WorkerId>,
    cancel_on_drop: bool,
}

impl TaskHandle {
    // #[gamma::skip(cond.always_false, literal.bool_flip, tag = "global-recorder", reason = "Distinguishing these recorder mutations requires serial observation of process-global event state; lifecycle tests cover the retained public contract.")]
    pub(crate) fn new(
        runtime: RuntimeId,
        backtrace: BacktraceCapture,
        identity: TaskIdentity,
        properties: impl FnOnce() -> TaskProperties,
    ) -> Option<Self> {
        if !is_enabled(EventClass::RuntimeTask) {
            return None;
        }
        let properties = properties();
        let mut handle = Self {
            data: QueueData {
                task: TaskData {
                    identity,
                    runtime,
                    backtrace,
                    recorded: false,
                },
                parent: properties.parent,
                body_size: encode_body_size(properties.body_size),
                enqueued_at: None,
            },
            origin: properties.origin.and_then(|origin| origin.worker_for(runtime)),
            cancel_on_drop: false,
        };
        seismograph::record(EventClass::RuntimeTask, || {
            let spawned_at = EventTimestamp::now();
            handle.data.task.recorded = true;
            Some(runtime_record(
                spawned_at,
                EventKind::BlockingTaskSpawned,
                runtime,
                handle.origin,
                identity.id().get(),
                identity.descriptor(),
                handle.data.parent.map_or(0, TaskId::get),
                handle.data.body_size,
                0,
                backtrace,
            ))
        });
        handle.cancel_on_drop = handle.data.task.recorded;
        handle.data.task.recorded.then_some(handle)
    }

    /// Records the task entering a queue.
    // #[gamma::skip(literal.bool_flip, option.some_to_none, stmt.delete_assign, tag = "global-recorder", reason = "Distinguishing these recorder mutations requires serial observation of process-global event state; lifecycle tests cover the retained public contract.")]
    pub fn enqueued(mut self, queue_len: u64) -> QueuedTask {
        let enqueued_at = EventTimestamp::now();
        self.data.enqueued_at = Some(enqueued_at);
        seismograph::record(EventClass::RuntimeTask, || {
            self.data.task.recorded = true;
            Some(runtime_record(
                enqueued_at,
                EventKind::BlockingTaskEnqueued,
                self.data.task.runtime,
                self.origin,
                self.data.task.identity.id().get(),
                self.data.task.identity.descriptor(),
                0,
                queue_len,
                0,
                self.data.task.backtrace,
            ))
        });
        self.cancel_on_drop = false;
        let cancel_on_drop = self.data.task.recorded;
        QueuedTask {
            data: self.data,
            cancel_on_drop,
        }
    }
}

impl Drop for TaskHandle {
    // #[gamma::skip(cond.always_true, literal.int_increment, tag = "global-recorder", reason = "Distinguishing these recorder mutations requires serial observation of process-global event state; lifecycle tests cover the retained public contract.")]
    fn drop(&mut self) {
        if self.cancel_on_drop {
            record_finished(
                self.data.task,
                None,
                EventTimestamp::now(),
                0,
                &TaskOutcome::Cancelled,
                BacktraceCapture::Never,
            );
        }
    }
}

/// A blocking task waiting in its queue.
#[derive(Debug)]
#[must_use = "start the queued task or drop it to record cancellation"]
pub struct QueuedTask {
    data: QueueData,
    cancel_on_drop: bool,
}

impl QueuedTask {
    /// Returns the caller-assigned task identity.
    #[must_use]
    pub const fn identity(&self) -> TaskIdentity {
        self.data.task.identity
    }

    /// Starts execution on a blocking worker.
    // #[gamma::skip(bool_expr.negate, literal.bool_flip, literal.int_increment, stmt.delete_assign, tag = "global-recorder", reason = "Distinguishing these recorder mutations requires serial observation of process-global event state; lifecycle tests cover the retained public contract.")]
    pub fn started(mut self, worker: &super::Worker) -> Execution {
        // Runtime integrations own task/worker affinity. This hot transition
        // intentionally does not repeat that integration invariant.
        let started_at = EventTimestamp::now();
        record(
            started_at,
            EventKind::BlockingTaskStarted,
            self.data.task,
            Some(worker.id()),
            self.data
                .enqueued_at
                .map_or(0, |enqueued_at| crate::runtime::duration_nanos(started_at, enqueued_at)),
            self.data.body_size,
            BacktraceCapture::Never,
        );
        self.cancel_on_drop = false;
        Execution {
            data: self.data.task,
            worker: worker.id(),
            started_at,
            finish_on_drop: self.data.task.recorded,
        }
    }
}

impl Drop for QueuedTask {
    // #[gamma::skip(cond.always_true, literal.int_increment, tag = "global-recorder", reason = "Distinguishing these recorder mutations requires serial observation of process-global event state; lifecycle tests cover the retained public contract.")]
    fn drop(&mut self) {
        if self.cancel_on_drop {
            record_finished(
                self.data.task,
                None,
                EventTimestamp::now(),
                0,
                &TaskOutcome::Cancelled,
                BacktraceCapture::Never,
            );
        }
    }
}

/// One active blocking task execution.
#[derive(Debug)]
#[must_use = "finish the blocking execution"]
pub struct Execution {
    data: TaskData,
    worker: WorkerId,
    started_at: EventTimestamp,
    finish_on_drop: bool,
}

impl Execution {
    /// Returns the caller-assigned task identity.
    #[must_use]
    pub const fn identity(&self) -> TaskIdentity {
        self.data.identity
    }

    /// Records the task outcome and execution duration.
    #[expect(
        clippy::needless_pass_by_value,
        reason = "the affine execution transition consumes its terminal outcome"
    )]
    // #[gamma::skip(cond.always_false, cond.always_true, cond.negate, literal.bool_flip, relational.eq_to_ne, stmt.delete_assign, tag = "global-recorder", reason = "Distinguishing these recorder mutations requires serial observation of process-global event state; lifecycle tests cover the retained public contract.")]
    pub fn finished(mut self, outcome: TaskOutcome) {
        if is_enabled(EventClass::RuntimeTask) {
            let finished_at = EventTimestamp::now();
            let backtrace = if outcome == TaskOutcome::Panicked {
                self.data.backtrace
            } else {
                BacktraceCapture::Never
            };
            record_finished(
                self.data,
                Some(self.worker),
                finished_at,
                crate::runtime::duration_nanos(finished_at, self.started_at),
                &outcome,
                backtrace,
            );
        }
        self.finish_on_drop = false;
    }
}

impl Drop for Execution {
    // #[gamma::skip(call.replace_with_default, cond.always_false, cond.always_true, cond.negate, fn_value.unit, logical.and_remove_left, logical.and_remove_right, logical.and_to_or, option.some_to_none, stmt.delete_call, tag = "global-recorder", reason = "Distinguishing these recorder mutations requires serial observation of process-global event state; lifecycle tests cover the retained public contract.")]
    fn drop(&mut self) {
        if self.finish_on_drop && is_enabled(EventClass::RuntimeTask) {
            let finished_at = EventTimestamp::now();
            record_finished(
                self.data,
                Some(self.worker),
                finished_at,
                crate::runtime::duration_nanos(finished_at, self.started_at),
                &TaskOutcome::Cancelled,
                BacktraceCapture::Never,
            );
        }
    }
}

// #[gamma::skip(expr.increment, parameter.default_shadow, tag = "global-recorder", reason = "Distinguishing these recorder mutations requires serial observation of process-global event state; lifecycle tests cover the retained public contract.")]
fn record_finished(
    data: TaskData,
    worker: Option<WorkerId>,
    at: EventTimestamp,
    duration: u64,
    outcome: &TaskOutcome,
    backtrace: BacktraceCapture,
) {
    let _ = data.recorded.then(|| {
        let kind = match outcome {
            TaskOutcome::Completed => EventKind::BlockingTaskCompleted,
            TaskOutcome::Cancelled => EventKind::BlockingTaskCanceled,
            TaskOutcome::Panicked => EventKind::BlockingTaskPanicked,
        };
        record(at, kind, data, worker, duration, 0, backtrace);
    });
}

fn encode_body_size(body_size: usize) -> u64 {
    u64::try_from(body_size).expect("a concrete blocking task body must fit in the fixed-width event field")
}

// #[gamma::skip(expr.increment, parameter.default_shadow, tag = "global-recorder", reason = "Distinguishing these recorder mutations requires serial observation of process-global event state; lifecycle tests cover the retained public contract.")]
fn record(
    at: EventTimestamp,
    kind: EventKind,
    data: TaskData,
    worker: Option<WorkerId>,
    value_0: u64,
    value_1: u64,
    backtrace: BacktraceCapture,
) {
    let _ = data.recorded.then(|| {
        seismograph::record(EventClass::RuntimeTask, || {
            Some(runtime_record(
                at,
                kind,
                data.runtime,
                worker,
                data.identity.id().get(),
                data.identity.descriptor(),
                0,
                value_0,
                value_1,
                backtrace,
            ))
        });
    });
}

#[expect(
    clippy::too_many_arguments,
    reason = "The fixed runtime event payload has a timestamp, two identities, and two numeric values"
)]
fn runtime_record(
    timestamp: EventTimestamp,
    kind: EventKind,
    runtime: RuntimeId,
    worker: Option<WorkerId>,
    subject_id: u64,
    type_id: TypeDescriptorId,
    related_id: u64,
    value_0: u64,
    value_1: u64,
    backtrace: BacktraceCapture,
) -> Record {
    Record::runtime(
        timestamp,
        kind,
        RuntimeEvent {
            runtime_id: runtime,
            worker_id: worker,
            type_id: Some(type_id),
            subject_id,
            related_id,
            value_0,
            value_1,
        },
        backtrace,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn runtime_record_preserves_the_fixed_blocking_payload_contract() {
        let timestamp = EventTimestamp::from_ticks(17);
        let runtime = RuntimeId::from_raw(19).unwrap();
        let worker = WorkerId::from_raw(23).unwrap();
        let type_id = TypeDescriptorId::from_raw(29).unwrap();

        assert_eq!(
            runtime_record(
                timestamp,
                EventKind::BlockingTaskStarted,
                runtime,
                Some(worker),
                31,
                type_id,
                37,
                41,
                43,
                BacktraceCapture::Always,
            ),
            Record::runtime(
                timestamp,
                EventKind::BlockingTaskStarted,
                RuntimeEvent {
                    runtime_id: runtime,
                    worker_id: Some(worker),
                    type_id: Some(type_id),
                    subject_id: 31,
                    related_id: 37,
                    value_0: 41,
                    value_1: 43,
                },
                BacktraceCapture::Always,
            )
        );
    }
}
