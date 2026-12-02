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
    last_worker: Option<WorkerId>,
    runtime_registered: bool,
    recorded: bool,
}

#[derive(Clone, Copy, Debug)]
struct QueueData {
    task: TaskData,
    parent: Option<TaskId>,
    body_size: u64,
    enqueued_at: Option<EventTimestamp>,
}

/// An asynchronous task created before it enters a queue.
#[derive(Debug)]
#[must_use = "enqueue the task handle or drop it to finish the spawned lifecycle"]
pub struct TaskHandle {
    data: QueueData,
    origin: Option<WorkerId>,
    cancel_on_drop: bool,
}

impl TaskHandle {
    // #[gamma::skip(cond.always_false, literal.bool_flip, literal.int_increment, stmt.delete_assign, tag = "global-recorder", reason = "Distinguishing these recorder mutations requires serial observation of process-global event state; lifecycle tests cover the retained public contract.")]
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
                    last_worker: None,
                    runtime_registered: true,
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
                EventKind::TaskSpawned,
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
    // #[gamma::skip(option.some_to_none, stmt.delete_assign, tag = "global-recorder", reason = "Distinguishing these recorder mutations requires serial observation of process-global event state; lifecycle tests cover the retained public contract.")]
    pub fn enqueued(mut self, queue_len: u64) -> QueuedTask {
        let enqueued_at = EventTimestamp::now();
        self.data.enqueued_at = Some(enqueued_at);
        seismograph::record(EventClass::RuntimeTask, || {
            self.data.task.recorded = true;
            Some(runtime_record(
                enqueued_at,
                EventKind::TaskEnqueued,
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
    // #[gamma::skip(call.replace_with_default, cond.always_false, fn_value.unit, stmt.delete_call, tag = "global-recorder", reason = "Distinguishing these recorder mutations requires serial observation of process-global event state; lifecycle tests cover the retained public contract.")]
    fn drop(&mut self) {
        if self.cancel_on_drop {
            record_cancelled(self.data.task);
        }
    }
}

/// An asynchronous task waiting for its first execution.
#[derive(Debug)]
#[must_use = "activate the queued task or drop it to record cancellation"]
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

    /// Activates the task on its first execution worker.
    // #[gamma::skip(literal.int_increment, option.some_to_none, struct_field.omit, tag = "global-recorder", reason = "Distinguishing these recorder mutations requires serial observation of process-global event state; lifecycle tests cover the retained public contract.")]
    pub fn activated(mut self, worker: &super::Worker) -> Task {
        // Runtime integrations own task/worker affinity. This hot transition
        // intentionally does not repeat that integration invariant.
        let activated_at = EventTimestamp::now();
        record(
            activated_at,
            EventKind::TaskMaterialized,
            self.data.task,
            Some(worker.id()),
            self.data
                .enqueued_at
                .map_or(0, |enqueued_at| crate::runtime::duration_nanos(activated_at, enqueued_at)),
            self.data.body_size,
            BacktraceCapture::Never,
        );
        self.cancel_on_drop = false;
        let cancel_on_drop = self.data.task.recorded;
        Task {
            data: TaskData {
                last_worker: Some(worker.id()),
                ..self.data.task
            },
            cancel_on_drop,
            retain_on_pending: true,
            ready_at: None,
            last_poll_finished_at: None,
        }
    }
}

impl Drop for QueuedTask {
    fn drop(&mut self) {
        if self.cancel_on_drop {
            record_cancelled(self.data.task);
        }
    }
}

/// An activated asynchronous task between polls.
#[derive(Debug)]
#[must_use = "start a poll or drop the task to record cancellation"]
pub struct Task {
    data: TaskData,
    cancel_on_drop: bool,
    retain_on_pending: bool,
    ready_at: Option<EventTimestamp>,
    last_poll_finished_at: Option<EventTimestamp>,
}

impl Task {
    /// Creates a task with no retained queue lifecycle.
    ///
    /// Its polls are independent. Finishing a pending poll does not return task
    /// state for the next poll. The first recorded poll registers the spawn
    /// location for source snapshots. This token does not invent spawn, queue,
    /// or materialization events that recording missed.
    // #[gamma::skip(logical.and_remove_left, option.some_to_none, tag = "global-recorder", reason = "Distinguishing these recorder mutations requires serial observation of process-global event state; lifecycle tests cover the retained public contract.")]
    pub fn unrecorded(identity: TaskIdentity, worker: &super::Worker, lifecycle_started: bool) -> Self {
        let runtime_registered = worker.runtime().is_registered();
        let recording = runtime_registered && is_enabled(EventClass::RuntimeTask);
        if recording {
            worker.runtime().register_task_identity(identity);
        }
        let recorded = recording && lifecycle_started;
        Self {
            data: TaskData {
                identity,
                runtime: worker.runtime().id(),
                backtrace: worker.runtime().lifecycle_backtraces(),
                last_worker: Some(worker.id()),
                runtime_registered,
                recorded,
            },
            cancel_on_drop: recorded,
            retain_on_pending: lifecycle_started,
            ready_at: None,
            last_poll_finished_at: None,
        }
    }

    /// Returns the caller-assigned task identity.
    #[must_use]
    pub const fn identity(&self) -> TaskIdentity {
        self.data.identity
    }

    /// Records that the task became ready for another poll.
    ///
    /// Pass the timestamp from the accepted wake. Call this method immediately
    /// before the next poll.
    // #[gamma::skip(cond.always_true, literal.bool_flip, literal.int_increment, option.some_to_none, stmt.delete_assign, stmt.delete_call, tag = "global-recorder", reason = "Distinguishing these recorder mutations requires serial observation of process-global event state; lifecycle tests cover the retained public contract.")]
    pub fn ready(mut self, ready_at: EventTimestamp) -> Self {
        if !self.data.runtime_registered {
            return self;
        }
        self.ready_at = Some(ready_at);
        seismograph::record(EventClass::RuntimeTask, || {
            self.data.recorded = true;
            Some(runtime_record(
                ready_at,
                EventKind::TaskReady,
                self.data.runtime,
                None,
                self.data.identity.id().get(),
                self.data.identity.descriptor(),
                0,
                0,
                0,
                BacktraceCapture::Never,
            ))
        });
        self
    }

    /// Starts one poll.
    // #[gamma::skip(iter.max_to_min, literal.int_increment, option.some_to_none, stmt.delete_assign, struct_field.omit, tag = "global-recorder", reason = "Distinguishing these recorder mutations requires serial observation of process-global event state; lifecycle tests cover the retained public contract.")]
    pub fn poll_started(mut self, worker: &super::Worker) -> Poll {
        // Runtime integrations own task/worker affinity. This hot transition
        // intentionally does not repeat that integration invariant.
        let mut started_at = None;
        if self.data.runtime_registered {
            seismograph::record(EventClass::RuntimeTask, || {
                let at = EventTimestamp::now();
                started_at = Some(at);
                self.data.recorded = true;
                let scheduling_delay = self.ready_at.zip(self.last_poll_finished_at).map_or(0, |(ready_at, finished_at)| {
                    crate::runtime::duration_nanos(at, ready_at.max(finished_at))
                });
                Some(runtime_record(
                    at,
                    EventKind::TaskPollStarted,
                    self.data.runtime,
                    Some(worker.id()),
                    self.data.identity.id().get(),
                    self.data.identity.descriptor(),
                    0,
                    scheduling_delay,
                    0,
                    BacktraceCapture::Never,
                ))
            });
        }
        self.cancel_on_drop = false;
        Poll {
            data: TaskData {
                last_worker: Some(worker.id()),
                ..self.data
            },
            started_at,
            retain_on_pending: self.retain_on_pending,
        }
    }
}

impl Drop for Task {
    fn drop(&mut self) {
        if self.cancel_on_drop {
            record_cancelled(self.data);
        }
    }
}

/// One active asynchronous task poll.
#[derive(Debug)]
#[must_use = "finish the poll to return or complete its task"]
pub struct Poll {
    data: TaskData,
    started_at: Option<EventTimestamp>,
    retain_on_pending: bool,
}

impl Poll {
    /// Finishes the poll and returns the task while it remains pending.
    #[must_use = "a pending poll returns the task for its next poll"]
    #[expect(
        clippy::needless_pass_by_value,
        reason = "the affine poll transition consumes its optional terminal outcome"
    )]
    pub fn finished(self, outcome: Option<TaskOutcome>) -> Option<Task> {
        let finished_at = self.record_finished(outcome.as_ref());
        (outcome.is_none() && self.retain_on_pending).then(|| Task {
            data: self.data,
            cancel_on_drop: self.data.recorded,
            retain_on_pending: true,
            ready_at: None,
            last_poll_finished_at: finished_at,
        })
    }

    // #[gamma::skip(cond.always_false, cond.always_true, cond.negate, relational.eq_to_ne, tag = "global-recorder", reason = "Distinguishing these recorder mutations requires serial observation of process-global event state; lifecycle tests cover the retained public contract.")]
    fn record_finished(&self, outcome: Option<&TaskOutcome>) -> Option<EventTimestamp> {
        self.started_at.map(|started_at| {
            let finished_at = EventTimestamp::now();
            record(
                finished_at,
                EventKind::TaskPollFinished,
                self.data,
                self.data.last_worker,
                crate::runtime::duration_nanos(finished_at, started_at),
                0,
                BacktraceCapture::Never,
            );
            if let Some(outcome) = outcome {
                let kind = match outcome {
                    TaskOutcome::Completed => EventKind::TaskCompleted,
                    TaskOutcome::Cancelled => EventKind::TaskCanceled,
                    TaskOutcome::Panicked => EventKind::TaskPanicked,
                };
                let backtrace = if outcome == &TaskOutcome::Panicked {
                    self.data.backtrace
                } else {
                    BacktraceCapture::Never
                };
                record(finished_at, kind, self.data, self.data.last_worker, 0, 0, backtrace);
            }
            finished_at
        })
    }
}

// #[gamma::skip(cond.always_false, literal.int_increment, logical.or_remove_left, logical.or_remove_right, logical.or_to_and, tag = "global-recorder", reason = "Distinguishing these recorder mutations requires serial observation of process-global event state; lifecycle tests cover the retained public contract.")]
fn record_cancelled(data: TaskData) {
    if !data.recorded || !is_enabled(EventClass::RuntimeTask) {
        return;
    }
    record(
        EventTimestamp::now(),
        EventKind::TaskCanceled,
        data,
        data.last_worker,
        0,
        0,
        BacktraceCapture::Never,
    );
}

fn encode_body_size(body_size: usize) -> u64 {
    u64::try_from(body_size).expect("a concrete task body must fit in the fixed-width event field")
}

// #[gamma::skip(parameter.default_shadow, tag = "global-recorder", reason = "Distinguishing these recorder mutations requires serial observation of process-global event state; lifecycle tests cover the retained public contract.")]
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
    use std::panic::Location;

    use super::*;

    fn task_data(recorded: bool) -> TaskData {
        TaskData {
            identity: TaskIdentity::from_location(Location::caller()),
            runtime: RuntimeId::from_raw(11).unwrap(),
            backtrace: BacktraceCapture::Configured,
            last_worker: WorkerId::from_raw(13),
            runtime_registered: true,
            recorded,
        }
    }

    #[test]
    fn pending_poll_returns_only_the_retained_recorded_task_state() {
        let mut task = Poll {
            data: task_data(true),
            started_at: None,
            retain_on_pending: true,
        }
        .finished(None)
        .unwrap();

        assert!(task.cancel_on_drop);
        assert!(task.retain_on_pending);
        assert!(task.ready_at.is_none());
        assert!(task.last_poll_finished_at.is_none());
        task.cancel_on_drop = false;

        assert!(
            Poll {
                data: task_data(false),
                started_at: None,
                retain_on_pending: false,
            }
            .finished(None)
            .is_none()
        );
        assert!(
            Poll {
                data: task_data(false),
                started_at: None,
                retain_on_pending: true,
            }
            .finished(Some(TaskOutcome::Completed))
            .is_none()
        );
    }

    #[test]
    fn runtime_record_preserves_the_fixed_task_payload_contract() {
        let timestamp = EventTimestamp::from_ticks(17);
        let runtime = RuntimeId::from_raw(19).unwrap();
        let worker = WorkerId::from_raw(23).unwrap();
        let type_id = TypeDescriptorId::from_raw(29).unwrap();

        assert_eq!(
            runtime_record(
                timestamp,
                EventKind::TaskPollStarted,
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
                EventKind::TaskPollStarted,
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
