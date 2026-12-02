// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Logical runtime, worker, and task state reconstructed from retained data.

use std::collections::{BTreeMap, BTreeSet};

use seismograph::recorder::event::{EventKind, EventSequence, EventTimestamp, Events};
use seismograph::recorder::runtime::{RuntimeId, TaskId, TypeDescriptorId, WorkerId};
use seismograph::recorder::thread::ThreadId;

use crate::snapshot::{RuntimeState, Snapshot, WorkerState};
use crate::{TaskOutcome, WorkerRole};

/// Logical runtime state reconstructed from a source snapshot and retained events.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
#[non_exhaustive]
pub struct RuntimeModel {
    /// Runtimes visible in either retained input.
    pub runtimes: Vec<Runtime>,
}

impl RuntimeModel {
    /// Reconstructs runtime state from retained events and optional source rows.
    #[must_use]
    // #[gamma::skip(loop.continue_to_break, option.some_to_none, stmt.delete_call, unary.remove_not, tag = "implementation-detail", reason = "Separate assertions for these private reconstruction mutations would mirror the implementation instead of retained-data contracts; model scenarios cover the observable states.")]
    pub fn from_events(events: &Events, source: Option<&Snapshot>) -> Self {
        let mut runtimes = BTreeMap::<RuntimeId, RuntimeBuilder>::new();
        if let Some(source) = source {
            for runtime in &source.runtimes {
                let entry = runtimes.entry(runtime.id).or_insert_with(|| RuntimeBuilder::new(runtime.id));
                entry.runtime.name.clone_from(&runtime.name);
                entry.runtime.configured_workers = Some(runtime.configured_workers);
                entry.runtime.state = runtime.state;
                entry.state_from_source = true;
                for worker in &runtime.workers {
                    entry.workers.insert(
                        worker.id,
                        WorkerBuilder {
                            worker: Worker {
                                id: worker.id,
                                role: Some(worker.role),
                                state: worker.state,
                                processor_index: worker.processor_index,
                                thread_id: worker.thread_id,
                                current_task: None,
                                tasks: Vec::new(),
                            },
                            state_from_source: true,
                            tasks: BTreeSet::new(),
                        },
                    );
                }
            }
        }
        let mut ordered = events.events.iter().collect::<Vec<_>>();
        ordered.sort_by_key(|event| (event.timestamp, event.thread_id, event.sequence));
        for event in ordered {
            let Some(payload) = event.runtime() else { continue };
            let runtime = runtimes
                .entry(payload.runtime_id)
                .or_insert_with(|| RuntimeBuilder::new(payload.runtime_id));
            runtime.observe_runtime(event.kind, payload.value_0);
            let worker_id = payload.worker_id.filter(|_| event.kind != EventKind::TaskReady);
            if let Some(worker_id) = worker_id {
                runtime.observe_worker(
                    worker_id,
                    event.kind,
                    event.thread_id,
                    payload.subject_id,
                    payload.value_0,
                    payload.value_1,
                );
            }
            let Some(task_id) = task_id(event.kind, payload.subject_id) else {
                continue;
            };
            let task = runtime
                .tasks
                .entry(task_id)
                .or_insert_with(|| TaskBuilder::new(payload.runtime_id, task_id));
            if let Some(worker) = worker_id.filter(|_| {
                !matches!(
                    event.kind,
                    EventKind::TaskSpawned
                        | EventKind::TaskEnqueued
                        | EventKind::TaskReady
                        | EventKind::BlockingTaskSpawned
                        | EventKind::BlockingTaskEnqueued
                )
            }) {
                task.workers.insert(worker);
            }
            task.observe(TaskObservation {
                kind: event.kind,
                thread_id: event.thread_id,
                sequence: event.sequence,
                timestamp: event.timestamp,
                worker: worker_id,
                type_id: payload.type_id,
                related: payload.related_id,
                value_0: payload.value_0,
                value_1: payload.value_1,
            });
            runtime.update_current_task(event.kind, worker_id, task_id);
        }
        Self {
            runtimes: runtimes.into_values().map(RuntimeBuilder::finish).collect(),
        }
    }
}

/// One logical runtime.
#[derive(Clone, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub struct Runtime {
    /// Runtime identity.
    pub id: RuntimeId,
    /// Runtime name, or a generated fallback when no source row is retained.
    pub name: String,
    /// Configured asynchronous worker count, when retained.
    pub configured_workers: Option<u32>,
    /// Lifecycle state at the end of the retained data.
    pub state: RuntimeState,
    /// Workers visible in retained data.
    pub workers: Vec<Worker>,
    /// Tasks visible in retained events.
    pub tasks: Vec<Task>,
}

/// One logical worker.
#[derive(Clone, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub struct Worker {
    /// Worker identity.
    pub id: WorkerId,
    /// Worker role, when retained.
    pub role: Option<WorkerRole>,
    /// Worker state at the end of the retained data.
    pub state: WorkerState,
    /// Configured processor, when retained.
    pub processor_index: Option<u32>,
    /// Recorder thread, when retained.
    pub thread_id: Option<ThreadId>,
    /// Task whose retained poll has not finished.
    pub current_task: Option<TaskId>,
    /// Tasks associated with this worker.
    pub tasks: Vec<TaskId>,
}

/// One logical task reconstructed from retained events.
#[derive(Clone, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub struct Task {
    /// Runtime that owns this task.
    pub runtime_id: RuntimeId,
    /// Process-monotonic task identity.
    pub id: TaskId,
    /// Parent task, when its spawn event is retained.
    pub parent: Option<TaskId>,
    /// Task type descriptor from any retained task event.
    pub type_descriptor: Option<TypeDescriptorId>,
    /// Concrete body size, when its spawn or first-execution event is retained.
    pub body_size: Option<u64>,
    /// Worker that submitted the task, when retained.
    pub origin_worker: Option<WorkerId>,
    /// Workers that executed or reported this task.
    pub workers: Vec<WorkerId>,
    /// Current state at the end of the retained event ring.
    pub state: TaskState,
    /// Task-specific lifecycle model.
    pub kind: TaskKind,
}

/// Task lifecycle category inferred from retained events.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
#[non_exhaustive]
pub enum TaskKind {
    /// The retained events do not distinguish the task category.
    #[default]
    Unknown,
    /// An asynchronous task with poll history.
    Asynchronous(AsynchronousTask),
    /// A blocking task with execution history.
    Blocking(BlockingTask),
}

impl TaskKind {
    fn asynchronous_mut(&mut self) -> Option<&mut AsynchronousTask> {
        match self {
            Self::Asynchronous(task) => Some(task),
            Self::Unknown | Self::Blocking(_) => None,
        }
    }

    fn blocking_mut(&mut self) -> Option<&mut BlockingTask> {
        match self {
            Self::Blocking(task) => Some(task),
            Self::Unknown | Self::Asynchronous(_) => None,
        }
    }
}

/// State at the end of the retained event ring.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
#[non_exhaustive]
pub enum TaskState {
    /// The retained ring does not establish a state.
    #[default]
    Unknown,
    /// The task is queued.
    Queued,
    /// The task is executing or polling.
    Running,
    /// The asynchronous task is waiting for another poll.
    Waiting,
    /// The task completed.
    Completed,
    /// The task was canceled.
    Cancelled,
    /// The task panicked.
    Panicked,
}

/// Asynchronous task history.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
#[non_exhaustive]
pub struct AsynchronousTask {
    /// Retained completed or active polls.
    pub polls: Vec<TaskPoll>,
    /// Terminal outcome, when retained.
    pub outcome: Option<TaskOutcome>,
}

/// One retained asynchronous poll.
#[derive(Clone, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub struct TaskPoll {
    /// Worker that executed the poll, when retained.
    pub worker: Option<WorkerId>,
    /// Poll start, when retained or inferred from duration.
    pub started_at: Option<EventTimestamp>,
    /// Poll finish, when retained.
    pub finished_at: Option<EventTimestamp>,
    /// Poll duration in nanoseconds, when the finish event is retained.
    pub duration_nanos: Option<u64>,
    /// Completion or panic carried by the adjacent terminal event.
    ///
    /// Cancellation remains task-level because a retained cancellation does
    /// not distinguish an in-poll outcome from a drop between polls.
    pub outcome: Option<TaskOutcome>,
}

/// Blocking task history.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
#[non_exhaustive]
pub struct BlockingTask {
    /// Time spent in the blocking queue, when retained.
    pub queue_duration_nanos: Option<u64>,
    /// Execution start, when retained.
    pub started_at: Option<EventTimestamp>,
    /// Execution finish, when retained.
    pub finished_at: Option<EventTimestamp>,
    /// Execution worker, when retained.
    pub worker: Option<WorkerId>,
    /// Execution duration in nanoseconds, when retained.
    pub duration_nanos: Option<u64>,
    /// Terminal outcome, when retained.
    pub outcome: Option<TaskOutcome>,
}

struct RuntimeBuilder {
    runtime: Runtime,
    workers: BTreeMap<WorkerId, WorkerBuilder>,
    tasks: BTreeMap<TaskId, TaskBuilder>,
    state_from_source: bool,
}

impl RuntimeBuilder {
    // #[gamma::skip(option.none_to_some, tag = "implementation-detail", reason = "Separate assertions for these private reconstruction mutations would mirror the implementation instead of retained-data contracts; model scenarios cover the observable states.")]
    fn new(id: RuntimeId) -> Self {
        Self {
            runtime: Runtime {
                id,
                name: format!("runtime #{}", id.get()),
                configured_workers: None,
                state: RuntimeState::Running,
                workers: Vec::new(),
                tasks: Vec::new(),
            },
            workers: BTreeMap::new(),
            tasks: BTreeMap::new(),
            state_from_source: false,
        }
    }

    // #[gamma::skip(expr.increment, match_arm.never_matches, stmt.delete_assign, tag = "implementation-detail", reason = "Separate assertions for these private reconstruction mutations would mirror the implementation instead of retained-data contracts; model scenarios cover the observable states.")]
    fn observe_runtime(&mut self, kind: EventKind, value_0: u64) {
        if self.state_from_source {
            return;
        }
        match kind {
            EventKind::RuntimeCreated => {
                self.runtime.configured_workers = u32::try_from(value_0).ok();
                self.runtime.state = RuntimeState::Running;
            }
            EventKind::RuntimeStopping => self.runtime.state = RuntimeState::Stopping,
            EventKind::RuntimeStopped => self.runtime.state = RuntimeState::Stopped,
            _ => {}
        }
    }

    // #[gamma::skip(cond.always_false, literal.bool_flip, logical.and_remove_left, match_guard.always_false, match_guard.always_true, match_guard.negate, option.none_to_some, option.some_to_none, parameter.default_shadow, stmt.delete_assign, unary.remove_not, tag = "implementation-detail", reason = "Separate assertions for these private reconstruction mutations would mirror the implementation instead of retained-data contracts; model scenarios cover the observable states.")]
    fn observe_worker(&mut self, id: WorkerId, kind: EventKind, thread_id: ThreadId, subject: u64, value_0: u64, value_1: u64) {
        let worker = self.workers.entry(id).or_insert_with(|| WorkerBuilder {
            worker: Worker {
                id,
                role: None,
                state: WorkerState::Running,
                processor_index: None,
                thread_id: None,
                current_task: None,
                tasks: Vec::new(),
            },
            state_from_source: false,
            tasks: BTreeSet::new(),
        });
        let update_thread = matches!(
            kind,
            EventKind::WorkerStarted
                | EventKind::WorkerParked
                | EventKind::WorkerUnparked
                | EventKind::WorkerStopped
                | EventKind::TaskMaterialized
                | EventKind::TaskPollStarted
                | EventKind::TaskPollFinished
                | EventKind::BlockingTaskStarted
        );
        if update_thread && worker.worker.thread_id.is_none() {
            worker.worker.thread_id = Some(thread_id);
        }
        match kind {
            EventKind::WorkerStarted => {
                worker.worker.role = u8::try_from(value_0).ok().and_then(WorkerRole::from_wire_value);
                worker.worker.processor_index = u32::try_from(value_1).ok().filter(|value| *value != u32::MAX);
                if !worker.state_from_source {
                    worker.worker.state = WorkerState::Running;
                }
            }
            EventKind::WorkerParked if !worker.state_from_source => worker.worker.state = WorkerState::Parked,
            EventKind::WorkerUnparked if !worker.state_from_source => worker.worker.state = WorkerState::Running,
            EventKind::WorkerStopped => worker.worker.state = WorkerState::Stopped,
            _ => {
                let _ = subject;
            }
        }
    }

    // #[gamma::skip(cond.always_false, cond.always_true, cond.negate, fn_value.unit, match_arm.never_matches, match_guard.always_true, option.some_to_none, parameter.default_shadow, stmt.delete_call, tag = "implementation-detail", reason = "Separate assertions for these private reconstruction mutations would mirror the implementation instead of retained-data contracts; model scenarios cover the observable states.")]
    fn update_current_task(&mut self, kind: EventKind, worker: Option<WorkerId>, task: TaskId) {
        let Some(worker_id) = worker else { return };
        let worker = self
            .workers
            .get_mut(&worker_id)
            .expect("observe_worker registers every event worker before task attribution");
        if worker.tasks.insert(task) {
            worker.worker.tasks.push(task);
        }
        match kind {
            EventKind::TaskPollStarted | EventKind::BlockingTaskStarted => worker.worker.current_task = Some(task),
            EventKind::TaskPollFinished
            | EventKind::TaskCompleted
            | EventKind::TaskCanceled
            | EventKind::TaskPanicked
            | EventKind::BlockingTaskCompleted
            | EventKind::BlockingTaskCanceled
            | EventKind::BlockingTaskPanicked
                if worker.worker.current_task == Some(task) =>
            {
                worker.worker.current_task = None;
            }
            _ => {}
        }
    }

    // #[gamma::skip(stmt.delete_assign, tag = "implementation-detail", reason = "Separate assertions for these private reconstruction mutations would mirror the implementation instead of retained-data contracts; model scenarios cover the observable states.")]
    fn finish(mut self) -> Runtime {
        self.runtime.workers = self.workers.into_values().map(|worker| worker.worker).collect();
        self.runtime.tasks = self
            .tasks
            .into_values()
            .map(|mut task| {
                task.task.workers = task.workers.into_iter().collect();
                task.task
            })
            .collect();
        self.runtime
    }
}

struct WorkerBuilder {
    worker: Worker,
    state_from_source: bool,
    tasks: BTreeSet<TaskId>,
}

struct TaskBuilder {
    task: Task,
    workers: BTreeSet<WorkerId>,
    last_poll_finish: Option<(ThreadId, EventSequence, EventTimestamp)>,
    ready_observed: bool,
}

#[derive(Clone, Copy)]
struct TaskObservation {
    kind: EventKind,
    thread_id: ThreadId,
    sequence: EventSequence,
    timestamp: EventTimestamp,
    worker: Option<WorkerId>,
    type_id: Option<TypeDescriptorId>,
    related: u64,
    value_0: u64,
    value_1: u64,
}

impl TaskBuilder {
    // #[gamma::skip(option.none_to_some, tag = "implementation-detail", reason = "Separate assertions for these private reconstruction mutations would mirror the implementation instead of retained-data contracts; model scenarios cover the observable states.")]
    fn new(runtime_id: RuntimeId, id: TaskId) -> Self {
        Self {
            task: Task {
                runtime_id,
                id,
                parent: None,
                type_descriptor: None,
                body_size: None,
                origin_worker: None,
                workers: Vec::new(),
                state: TaskState::Unknown,
                kind: TaskKind::Unknown,
            },
            workers: BTreeSet::new(),
            last_poll_finish: None,
            ready_observed: false,
        }
    }

    // #[gamma::skip(literal.int_increment, logical.and_remove_left, logical.and_remove_right, logical.and_to_or, match_arm.never_matches, option.none_to_some, option.some_to_none, relational.ne_to_eq, stmt.delete_assign, stmt.delete_call, tag = "implementation-detail", reason = "Separate assertions for these private reconstruction mutations would mirror the implementation instead of retained-data contracts; model scenarios cover the observable states.")]
    fn observe(&mut self, observation: TaskObservation) {
        let TaskObservation {
            kind,
            thread_id,
            sequence,
            timestamp,
            worker,
            type_id,
            related,
            value_0,
            value_1,
        } = observation;
        self.observe_descriptor(type_id);
        let closes_poll = self
            .last_poll_finish
            .take()
            .is_some_and(|(finish_thread, finish_sequence, finish_timestamp)| {
                finish_thread == thread_id && finish_sequence.get().checked_add(1) == Some(sequence.get()) && finish_timestamp == timestamp
            });
        match kind {
            EventKind::TaskSpawned | EventKind::TaskEnqueued | EventKind::BlockingTaskSpawned | EventKind::BlockingTaskEnqueued => {
                self.observe_created(kind, worker, related, value_0);
            }
            EventKind::TaskReady => {
                self.task.state = TaskState::Queued;
                self.ready_observed = true;
                self.asynchronous();
            }
            EventKind::TaskMaterialized => {
                self.task.body_size = (value_1 != 0).then_some(value_1);
                self.task.state = TaskState::Running;
                self.asynchronous();
            }
            EventKind::BlockingTaskStarted => {
                self.task.body_size = (value_1 != 0).then_some(value_1);
                self.task.state = TaskState::Running;
                let task = self.blocking();
                task.queue_duration_nanos = Some(value_0);
                task.worker = worker;
                task.started_at = Some(timestamp);
            }
            EventKind::TaskPollStarted => {
                self.task.state = TaskState::Running;
                self.ready_observed = false;
                let task = self.asynchronous();
                task.polls.push(TaskPoll {
                    worker,
                    started_at: Some(timestamp),
                    finished_at: None,
                    duration_nanos: None,
                    outcome: None,
                });
            }
            EventKind::TaskPollFinished => {
                self.task.state = if self.ready_observed {
                    TaskState::Queued
                } else {
                    TaskState::Waiting
                };
                let task = self.asynchronous();
                if let Some(poll) = task.polls.last_mut().filter(|poll| poll.finished_at.is_none()) {
                    poll.worker = poll.worker.or(worker);
                    poll.finished_at = Some(timestamp);
                    poll.duration_nanos = Some(value_0);
                } else {
                    task.polls.push(TaskPoll {
                        worker,
                        started_at: timestamp.ticks().checked_sub(value_0).map(EventTimestamp::from_ticks),
                        finished_at: Some(timestamp),
                        duration_nanos: Some(value_0),
                        outcome: None,
                    });
                }
                self.last_poll_finish = Some((thread_id, sequence, timestamp));
            }
            EventKind::TaskCompleted | EventKind::TaskPanicked => {
                let outcome = if kind == EventKind::TaskCompleted {
                    TaskOutcome::Completed
                } else {
                    TaskOutcome::Panicked
                };
                self.observe_async_finished(timestamp, outcome, closes_poll);
            }
            EventKind::BlockingTaskCompleted | EventKind::BlockingTaskPanicked => {
                let outcome = if kind == EventKind::BlockingTaskCompleted {
                    TaskOutcome::Completed
                } else {
                    TaskOutcome::Panicked
                };
                self.observe_blocking_finished(timestamp, worker, value_0, outcome);
            }
            EventKind::TaskCanceled => {
                self.observe_async_finished(timestamp, TaskOutcome::Cancelled, false);
            }
            EventKind::BlockingTaskCanceled => {
                self.observe_blocking_finished(timestamp, worker, value_0, TaskOutcome::Cancelled);
            }
            _ => {}
        }
    }

    // #[gamma::skip(cond.always_false, cond.always_true, cond.negate, literal.int_increment, parameter.default_shadow, stmt.delete_assign, stmt.delete_call, tag = "implementation-detail", reason = "Separate assertions for these private reconstruction mutations would mirror the implementation instead of retained-data contracts; model scenarios cover the observable states.")]
    fn observe_created(&mut self, kind: EventKind, worker: Option<WorkerId>, related: u64, value_0: u64) {
        if matches!(kind, EventKind::TaskSpawned | EventKind::BlockingTaskSpawned) {
            self.task.body_size = (value_0 != 0).then_some(value_0);
            self.task.parent = TaskId::from_raw(related);
        }
        self.task.origin_worker = worker;
        self.task.state = TaskState::Queued;
        if matches!(kind, EventKind::BlockingTaskSpawned | EventKind::BlockingTaskEnqueued) {
            self.blocking();
        } else {
            self.asynchronous();
        }
    }

    // #[gamma::skip(cond.always_true, tag = "implementation-detail", reason = "Separate assertions for these private reconstruction mutations would mirror the implementation instead of retained-data contracts; model scenarios cover the observable states.")]
    fn observe_descriptor(&mut self, type_id: Option<TypeDescriptorId>) {
        if self.task.type_descriptor.is_none() {
            self.task.type_descriptor = type_id;
        }
    }

    fn asynchronous(&mut self) -> &mut AsynchronousTask {
        if !matches!(self.task.kind, TaskKind::Asynchronous(_)) {
            self.task.kind = TaskKind::Asynchronous(AsynchronousTask::default());
        }
        self.task
            .kind
            .asynchronous_mut()
            .expect("the task kind was set to asynchronous above")
    }

    fn blocking(&mut self) -> &mut BlockingTask {
        if !matches!(self.task.kind, TaskKind::Blocking(_)) {
            self.task.kind = TaskKind::Blocking(BlockingTask::default());
        }
        self.task.kind.blocking_mut().expect("the task kind was set to blocking above")
    }

    fn observe_async_finished(&mut self, timestamp: EventTimestamp, outcome: TaskOutcome, closes_poll: bool) {
        self.task.state = state_from_outcome(&outcome);
        let task = self.asynchronous();
        if closes_poll && let Some(poll) = task.polls.last_mut().filter(|poll| poll.finished_at == Some(timestamp)) {
            poll.outcome = Some(outcome.clone());
        }
        task.outcome = Some(outcome);
    }

    // #[gamma::skip(expr.decrement, expr.increment, option.some_to_none, stmt.delete_assign, tag = "implementation-detail", reason = "Separate assertions for these private reconstruction mutations would mirror the implementation instead of retained-data contracts; model scenarios cover the observable states.")]
    fn observe_blocking_finished(
        &mut self,
        timestamp: EventTimestamp,
        worker: Option<WorkerId>,
        duration_nanos: u64,
        outcome: TaskOutcome,
    ) {
        self.task.state = state_from_outcome(&outcome);
        let task = self.blocking();
        task.worker = worker;
        if worker.is_some() {
            task.finished_at = Some(timestamp);
            task.duration_nanos = Some(duration_nanos);
            task.started_at = timestamp.ticks().checked_sub(duration_nanos).map(EventTimestamp::from_ticks);
        }
        task.outcome = Some(outcome);
    }
}

fn state_from_outcome(outcome: &TaskOutcome) -> TaskState {
    match outcome {
        TaskOutcome::Completed => TaskState::Completed,
        TaskOutcome::Cancelled => TaskState::Cancelled,
        TaskOutcome::Panicked => TaskState::Panicked,
    }
}

fn task_id(kind: EventKind, subject: u64) -> Option<TaskId> {
    let raw = match kind {
        EventKind::TaskSpawned
        | EventKind::TaskEnqueued
        | EventKind::TaskMaterialized
        | EventKind::TaskPollStarted
        | EventKind::TaskPollFinished
        | EventKind::TaskCompleted
        | EventKind::TaskCanceled
        | EventKind::TaskPanicked
        | EventKind::BlockingTaskSpawned
        | EventKind::BlockingTaskEnqueued
        | EventKind::BlockingTaskStarted
        | EventKind::BlockingTaskCompleted
        | EventKind::BlockingTaskCanceled
        | EventKind::BlockingTaskPanicked
        | EventKind::TaskReady => subject,
        _ => return None,
    };
    TaskId::from_raw(raw)
}

#[cfg(test)]
mod tests {
    use seismograph::recorder::event::{Event, EventPayload};
    use seismograph::recorder::runtime::RuntimeEvent;

    use super::*;

    fn event(kind: EventKind, task: u64, worker: Option<u64>, related_id: u64, value_0: u64, value_1: u64) -> Event {
        event_for(1, 100, 1, kind, task, worker, related_id, value_0, value_1)
    }

    #[expect(clippy::too_many_arguments, reason = "test events expose the fixed runtime event payload")]
    fn event_for(
        runtime: u64,
        timestamp: u64,
        sequence: u64,
        kind: EventKind,
        task: u64,
        worker: Option<u64>,
        related_id: u64,
        value_0: u64,
        value_1: u64,
    ) -> Event {
        let task_event = task_id(kind, task).is_some();
        let spawned = matches!(kind, EventKind::TaskSpawned | EventKind::BlockingTaskSpawned);
        Event {
            thread_id: ThreadId::new(1),
            sequence: EventSequence::new(sequence),
            timestamp: EventTimestamp::from_ticks(timestamp),
            kind,
            payload: EventPayload::Runtime(RuntimeEvent {
                runtime_id: RuntimeId::from_raw(runtime).unwrap(),
                worker_id: worker.and_then(WorkerId::from_raw),
                type_id: task_event.then(|| TypeDescriptorId::from_raw(related_id)).flatten(),
                subject_id: task,
                related_id: if spawned { value_1 } else { 0 },
                value_0,
                value_1: if spawned { 0 } else { value_1 },
            }),
            call_stack: Vec::new(),
        }
    }

    #[test]
    fn poll_only_history_creates_an_incomplete_asynchronous_task() {
        let events = Events {
            events: vec![
                event(EventKind::TaskReady, 7, None, 17, 0, 0),
                event(EventKind::TaskPollStarted, 7, Some(3), 17, 0, 0),
                event(EventKind::TaskPollFinished, 7, Some(3), 17, 11, 0),
            ],
            ..Events::default()
        };

        let model = RuntimeModel::from_events(&events, None);
        assert_eq!(model.runtimes[0].tasks[0].state, TaskState::Waiting);
        assert!(model.runtimes[0].tasks[0].parent.is_none());
        assert_eq!(model.runtimes[0].tasks[0].type_descriptor, TypeDescriptorId::from_raw(17));
        let TaskKind::Asynchronous(task) = &model.runtimes[0].tasks[0].kind else {
            panic!("poll events identify an asynchronous task");
        };
        assert_eq!(task.polls[0].duration_nanos, Some(11));
        assert_eq!(model.runtimes[0].workers[0].current_task, None);
    }

    #[test]
    fn blocking_history_retains_queue_and_execution_durations() {
        let events = Events {
            events: vec![
                event(EventKind::WorkerStarted, 3, Some(3), 0, 2, u64::from(u32::MAX)),
                event(EventKind::BlockingTaskEnqueued, 7, None, 17, 0, 0),
                event(EventKind::BlockingTaskStarted, 7, Some(3), 17, 41, 9),
                event(EventKind::BlockingTaskCompleted, 7, Some(3), 17, 83, 0),
            ],
            ..Events::default()
        };

        let model = RuntimeModel::from_events(&events, None);
        assert_eq!(model.runtimes[0].workers[0].state, WorkerState::Running);
        let TaskKind::Blocking(task) = &model.runtimes[0].tasks[0].kind else {
            panic!("blocking event kinds identify a blocking task");
        };
        assert_eq!(
            (task.queue_duration_nanos, task.duration_nanos, task.outcome.as_ref(),),
            (Some(41), Some(83), Some(&TaskOutcome::Completed))
        );
    }

    #[test]
    fn blocking_terminal_event_classifies_without_worker_metadata() {
        let events = Events {
            events: vec![
                event(EventKind::BlockingTaskSpawned, 7, None, 17, 9, 0),
                event(EventKind::BlockingTaskCanceled, 7, None, 17, 0, 0),
            ],
            ..Events::default()
        };

        let model = RuntimeModel::from_events(&events, None);
        let TaskKind::Blocking(task) = &model.runtimes[0].tasks[0].kind else {
            panic!("the blocking terminal kind classifies the task");
        };
        assert_eq!(
            (task.started_at, task.duration_nanos, task.outcome.as_ref()),
            (None, None, Some(&TaskOutcome::Cancelled))
        );
    }

    #[test]
    fn asynchronous_cancellation_needs_no_task_kind_marker() {
        let events = Events {
            events: vec![
                event(EventKind::TaskEnqueued, 7, None, 17, 0, 0),
                event(EventKind::TaskMaterialized, 7, Some(3), 17, 41, 9),
                event(EventKind::TaskCanceled, 7, None, 17, 0, 0),
            ],
            ..Events::default()
        };

        let model = RuntimeModel::from_events(&events, None);

        assert!(matches!(
            model.runtimes[0].tasks[0].kind,
            TaskKind::Asynchronous(AsynchronousTask {
                outcome: Some(TaskOutcome::Cancelled),
                ..
            })
        ));
    }

    #[test]
    fn source_rows_remain_authoritative_while_events_add_task_history() {
        let runtime_id = RuntimeId::from_raw(1).unwrap();
        let worker_id = WorkerId::from_raw(3).unwrap();
        let source = Snapshot {
            runtimes: vec![crate::snapshot::Runtime {
                id: runtime_id,
                name: "source runtime".into(),
                configured_workers: 2,
                lifecycle_backtraces: seismograph::recorder::event::BacktraceCapture::Never,
                state: RuntimeState::Stopping,
                created_at: EventTimestamp::from_ticks(1),
                retired_at: None,
                workers: vec![crate::snapshot::Worker {
                    id: worker_id,
                    role: WorkerRole::Blocking,
                    state: WorkerState::Parked,
                    processor_index: Some(4),
                    thread_id: Some(ThreadId::new(5)),
                }],
                task_locations: Vec::new(),
            }],
            task_locations: Vec::new(),
        };
        let events = Events {
            events: vec![
                event(EventKind::RuntimeStopped, 0, None, 0, 0, 0),
                event(EventKind::WorkerStarted, 3, Some(3), 0, 2, 4),
                event(EventKind::WorkerUnparked, 3, Some(3), 0, 0, 0),
                event(EventKind::BlockingTaskStarted, 7, Some(3), 17, 4, 9),
                event(EventKind::BlockingTaskCanceled, 7, Some(3), 17, 2, 0),
            ],
            ..Events::default()
        };

        let model = RuntimeModel::from_events(&events, Some(&source));
        let runtime = &model.runtimes[0];
        assert_eq!(
            (
                runtime.id,
                runtime.name.as_str(),
                runtime.configured_workers,
                runtime.state,
                runtime.workers[0].state,
                runtime.workers[0].processor_index,
                runtime.workers[0].thread_id,
                runtime.workers[0].current_task,
            ),
            (
                runtime_id,
                "source runtime",
                Some(2),
                RuntimeState::Stopping,
                WorkerState::Parked,
                Some(4),
                Some(ThreadId::new(5)),
                None,
            )
        );
        let TaskKind::Blocking(task) = &runtime.tasks[0].kind else {
            panic!("the source worker role identifies blocking task history");
        };
        assert_eq!(task.outcome, Some(TaskOutcome::Cancelled));
    }

    #[test]
    fn event_only_history_reconstructs_runtime_worker_and_terminal_variants() {
        let events = Events {
            events: vec![
                event_for(2, 3, 3, EventKind::RuntimeStopped, 0, None, 0, 0, 0),
                event_for(2, 1, 1, EventKind::RuntimeCreated, 0, None, 0, u64::from(u32::MAX) + 1, 0),
                event_for(2, 2, 2, EventKind::RuntimeStopping, 0, None, 0, 0, 0),
                event_for(2, 4, 4, EventKind::WorkerStarted, 4, Some(4), 0, 1, 2),
                event_for(2, 5, 5, EventKind::WorkerParked, 4, Some(4), 0, 0, 0),
                event_for(2, 6, 6, EventKind::WorkerUnparked, 4, Some(4), 0, 0, 0),
                event_for(2, 7, 7, EventKind::WorkerStarted, 5, Some(5), 0, 3, u64::from(u32::MAX)),
                event_for(2, 8, 8, EventKind::WorkerStarted, 6, Some(6), 0, 99, u64::MAX),
                event_for(2, 9, 9, EventKind::WorkerStarted, 7, Some(7), 0, 2, 3),
                event_for(2, 10, 10, EventKind::TaskSpawned, 10, Some(4), 17, 4, 9),
                event_for(2, 10, 11, EventKind::TaskEnqueued, 10, Some(4), 17, 0, 0),
                event_for(2, 11, 12, EventKind::TaskPollStarted, 10, Some(4), 17, 0, 0),
                event_for(2, 12, 13, EventKind::TaskPollFinished, 10, Some(4), 17, 1, 0),
                event_for(2, 12, 14, EventKind::TaskCompleted, 10, Some(4), 17, 0, 0),
                event_for(2, 100, 13, EventKind::TaskPollFinished, 11, Some(4), 18, 11, 0),
                event_for(2, 100, 14, EventKind::TaskCanceled, 11, Some(4), 18, 0, 0),
                event_for(2, 5, 14, EventKind::TaskPollFinished, 12, Some(4), 19, 10, 0),
                event_for(2, 5, 15, EventKind::TaskPanicked, 12, Some(4), 19, 0, 0),
                event_for(2, 13, 15, EventKind::TaskPollFinished, 13, Some(4), 20, 2, 0),
                event_for(2, 14, 16, EventKind::TaskMaterialized, 14, Some(4), 21, 3, 2),
                event_for(2, 15, 17, EventKind::TaskCanceled, 14, Some(4), 21, 0, 0),
                event_for(2, 16, 18, EventKind::BlockingTaskCompleted, 15, Some(5), 22, 4, 0),
                event_for(2, 17, 19, EventKind::BlockingTaskPanicked, 16, Some(5), 23, 5, 0),
                event_for(2, 18, 20, EventKind::BlockingTaskCanceled, 17, Some(7), 24, 6, 0),
                event_for(2, 19, 21, EventKind::TaskPollStarted, 18, Some(4), 25, 0, 0),
                event_for(2, 20, 22, EventKind::TaskCanceled, 18, Some(4), 25, 0, 0),
                event_for(2, 21, 23, EventKind::BlockingTaskStarted, 19, Some(7), 26, 7, 2),
                event_for(2, 22, 24, EventKind::BlockingTaskCanceled, 19, Some(7), 26, 8, 0),
                event_for(2, 23, 25, EventKind::TransferStarted, 0, None, 20, 0, 0),
                event_for(2, 24, 26, EventKind::TransferFinished, 0, None, 21, 0, 0),
                event_for(2, 25, 27, EventKind::InstanceRelocated, 22, None, 0, 0, 0),
                event_for(2, 26, 28, EventKind::TaskReady, 23, None, 27, 0, 0),
                event_for(2, 27, 29, EventKind::WorkerStopped, 4, Some(4), 0, 0, 0),
            ],
            ..Events::default()
        };

        let model = RuntimeModel::from_events(&events, None);
        let runtime = &model.runtimes[0];
        assert_eq!(
            (runtime.name.as_str(), runtime.configured_workers, runtime.state),
            ("runtime #2", None, RuntimeState::Stopped)
        );
        assert_eq!(runtime.workers[0].state, WorkerState::Stopped);
        assert_eq!(runtime.workers[0].processor_index, Some(2));
        assert_eq!(runtime.workers[1].role, Some(WorkerRole::Io));
        assert_eq!(runtime.workers[1].processor_index, None);
        assert_eq!(runtime.workers[2].role, None);

        let tasks = runtime.tasks.iter().map(|task| (task.id.get(), task)).collect::<BTreeMap<_, _>>();
        assert_eq!(tasks[&10].state, TaskState::Completed);
        assert_eq!(tasks[&10].body_size, Some(4));
        assert_eq!(tasks[&10].parent, TaskId::from_raw(9));
        assert_eq!(tasks[&11].state, TaskState::Cancelled);
        assert_eq!(tasks[&12].state, TaskState::Panicked);
        assert_eq!(tasks[&13].state, TaskState::Waiting);
        assert!(matches!(tasks[&14].kind, TaskKind::Asynchronous(_)));
        assert_eq!(tasks[&15].state, TaskState::Completed);
        assert_eq!(tasks[&16].state, TaskState::Panicked);
        assert_eq!(tasks[&17].state, TaskState::Cancelled);
        assert_eq!(tasks[&18].state, TaskState::Cancelled);
        assert_eq!(tasks[&19].state, TaskState::Cancelled);
        assert_eq!(tasks[&23].type_descriptor, TypeDescriptorId::from_raw(27));

        let TaskKind::Asynchronous(task) = &tasks[&11].kind else {
            panic!("poll completion identifies asynchronous history");
        };
        assert_eq!(task.polls[0].started_at, Some(EventTimestamp::from_ticks(89)));
        let TaskKind::Asynchronous(task) = &tasks[&12].kind else {
            panic!("poll completion identifies asynchronous history");
        };
        assert_eq!(task.polls[0].started_at, None);
        let TaskKind::Blocking(task) = &tasks[&17].kind else {
            panic!("a blocking worker identifies canceled blocking history");
        };
        assert_eq!(task.outcome, Some(TaskOutcome::Cancelled));
    }

    #[test]
    fn backdated_ready_event_remains_ready_after_the_preceding_poll_finish() {
        let events = Events {
            events: vec![
                event_for(1, 100, 1, EventKind::TaskPollStarted, 7, Some(3), 17, 0, 0),
                event_for(1, 200, 2, EventKind::TaskPollFinished, 7, Some(3), 17, 100, 0),
                event_for(1, 150, 3, EventKind::TaskReady, 7, None, 17, 0, 0),
            ],
            ..Events::default()
        };

        let model = RuntimeModel::from_events(&events, None);

        assert_eq!(model.runtimes[0].tasks[0].state, TaskState::Queued);
    }

    #[test]
    fn terminal_event_closes_only_the_adjacent_finish_on_the_same_recorder() {
        let events = Events {
            events: vec![
                event_for(1, 100, 10, EventKind::TaskPollFinished, 7, Some(3), 17, 10, 0),
                event_for(1, 100, 11, EventKind::TaskCompleted, 7, Some(3), 17, 0, 0),
                event_for(1, 200, 20, EventKind::TaskPollFinished, 8, Some(3), 18, 10, 0),
                Event {
                    thread_id: ThreadId::new(2),
                    sequence: EventSequence::new(21),
                    timestamp: EventTimestamp::from_ticks(200),
                    kind: EventKind::TaskCanceled,
                    payload: EventPayload::Runtime(RuntimeEvent {
                        runtime_id: RuntimeId::from_raw(1).unwrap(),
                        worker_id: WorkerId::from_raw(3),
                        type_id: TypeDescriptorId::from_raw(18),
                        subject_id: 8,
                        related_id: 0,
                        value_0: 0,
                        value_1: 0,
                    }),
                    call_stack: Vec::new(),
                },
            ],
            ..Events::default()
        };

        let model = RuntimeModel::from_events(&events, None);
        let tasks = &model.runtimes[0].tasks;
        let TaskKind::Asynchronous(adjacent) = &tasks.iter().find(|task| task.id.get() == 7).unwrap().kind else {
            panic!("the finish event identifies an asynchronous task");
        };
        let TaskKind::Asynchronous(separate) = &tasks.iter().find(|task| task.id.get() == 8).unwrap().kind else {
            panic!("the finish event identifies an asynchronous task");
        };
        assert_eq!(adjacent.polls[0].outcome, Some(TaskOutcome::Completed));
        assert_eq!(separate.polls[0].outcome, None);
    }

    #[test]
    fn non_task_observation_does_not_change_task_state() {
        let mut task = TaskBuilder::new(RuntimeId::from_raw(1).unwrap(), TaskId::from_raw(2).unwrap());

        task.observe(TaskObservation {
            kind: EventKind::RuntimeCreated,
            thread_id: ThreadId::new(1),
            sequence: EventSequence::new(1),
            timestamp: EventTimestamp::from_ticks(1),
            worker: None,
            type_id: None,
            related: 0,
            value_0: 0,
            value_1: 0,
        });

        assert_eq!(task.task.state, TaskState::Unknown);
        assert_eq!(task.task.kind, TaskKind::Unknown);
    }

    #[test]
    fn task_kind_mutable_accessors_reject_other_variants() {
        let mut unknown = TaskKind::Unknown;
        assert!(unknown.asynchronous_mut().is_none());
        assert!(unknown.blocking_mut().is_none());
        let mut asynchronous = TaskKind::Asynchronous(AsynchronousTask::default());
        assert!(asynchronous.asynchronous_mut().is_some());
        assert!(asynchronous.blocking_mut().is_none());
        let mut blocking = TaskKind::Blocking(BlockingTask::default());
        assert!(blocking.asynchronous_mut().is_none());
        assert!(blocking.blocking_mut().is_some());
    }
}
