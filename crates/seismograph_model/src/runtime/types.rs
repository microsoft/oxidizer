// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use std::time::Duration;

use seismograph::recorder::event::{EventSequence, EventTimestamp};
use seismograph::recorder::runtime::{RuntimeId, TaskId};
use seismograph::recorder::thread::ThreadId;

use crate::EventId;

/// Capture-scoped identity of one task.
#[derive(Clone, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct TaskKey {
    pub(super) runtime_id: RuntimeId,
    pub(super) task_id: TaskId,
}

impl TaskKey {
    /// Creates a task key from producer identities.
    #[must_use]
    pub fn new(runtime_id: RuntimeId, task_id: TaskId) -> Self {
        Self { runtime_id, task_id }
    }

    /// Returns the runtime identity.
    #[must_use]
    pub fn runtime_id(&self) -> RuntimeId {
        self.runtime_id
    }

    /// Returns the process-monotonic task identity.
    #[must_use]
    pub fn task_id(&self) -> TaskId {
        self.task_id
    }
}

/// Capture-scoped identity of one worker or the unassigned worker group.
#[derive(Clone, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct WorkerKey {
    runtime_id: RuntimeId,
    thread_id: Option<ThreadId>,
}

impl WorkerKey {
    pub(super) fn new(runtime_id: RuntimeId, thread_id: Option<ThreadId>) -> Self {
        Self { runtime_id, thread_id }
    }

    /// Returns the runtime identity.
    #[must_use]
    pub fn runtime_id(&self) -> RuntimeId {
        self.runtime_id
    }

    /// Returns the recorder thread that identifies this worker.
    #[must_use]
    pub fn thread_id(&self) -> Option<ThreadId> {
        self.thread_id
    }
}

/// Stable identity of one complete retained poll.
#[derive(Clone, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct PollId {
    pub(super) thread_id: ThreadId,
    pub(super) start_sequence: EventSequence,
    pub(super) finish_sequence: EventSequence,
}

impl PollId {
    /// Creates a poll identity from retained recorder boundaries.
    #[must_use]
    pub fn new(thread_id: ThreadId, start_sequence: EventSequence, finish_sequence: EventSequence) -> Self {
        Self {
            thread_id,
            start_sequence,
            finish_sequence,
        }
    }

    /// Returns the recorder thread that retained both boundaries.
    #[must_use]
    pub fn thread_id(&self) -> ThreadId {
        self.thread_id
    }

    /// Returns the retained start sequence.
    #[must_use]
    pub fn start_sequence(&self) -> EventSequence {
        self.start_sequence
    }

    /// Returns the retained finish sequence.
    #[must_use]
    pub fn finish_sequence(&self) -> EventSequence {
        self.finish_sequence
    }
}

/// Runtime worker category.
#[derive(Clone, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub enum WorkerKind {
    /// An asynchronous core or I/O worker.
    Asynchronous,
    /// A blocking worker.
    Blocking,
    /// A worker whose role is unavailable.
    Unknown,
}

/// Runtime state observed for one worker thread.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub enum WorkerState {
    /// The worker can execute tasks.
    Running,
    /// The worker is parked.
    Parked,
    /// The worker stopped.
    Stopped,
}

/// Runtime task category.
#[derive(Clone, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub enum TaskKind {
    /// An asynchronous task.
    Asynchronous,
    /// A blocking task.
    Blocking,
    /// A task whose retained evidence does not establish its category.
    Unknown,
}

/// Task state at the end of retained lifecycle evidence.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
#[non_exhaustive]
pub enum TaskState {
    /// The retained evidence does not establish a state.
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

/// Typed duration statistics.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct DurationSummary {
    /// Number of retained samples.
    pub samples: u64,
    /// Saturating sum of retained samples.
    pub total: Duration,
    /// Minimum retained sample, when at least one sample exists.
    pub minimum: Option<Duration>,
    /// Arithmetic mean, when at least one sample exists.
    pub mean: Option<Duration>,
    /// Median retained sample, when at least one sample exists.
    pub median: Option<Duration>,
    /// Maximum retained sample, when at least one sample exists.
    pub maximum: Option<Duration>,
}

/// Typed count statistics.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct CountSummary {
    /// Number of retained samples.
    pub samples: u64,
    /// Saturating sum of retained samples.
    pub total: u64,
    /// Minimum retained sample, when at least one sample exists.
    pub minimum: Option<u64>,
    /// Arithmetic mean, when at least one sample exists.
    pub mean: Option<u64>,
    /// Maximum retained sample, when at least one sample exists.
    pub maximum: Option<u64>,
}

/// Summary of complete executor cycles executed on one asynchronous worker.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct CycleSummary {
    /// Complete executor cycles observed on this worker.
    pub cycles: u64,
    /// Cycle durations observed on this worker.
    pub duration: DurationSummary,
    /// Newly accepted task counts per cycle.
    pub new_tasks: CountSummary,
    /// Awakened task counts per cycle.
    pub woken_tasks: CountSummary,
}

/// Summary of busy periods observed on one asynchronous worker.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct BusyPeriodSummary {
    /// Retained busy periods on this worker, including open or truncated periods.
    pub periods: u64,
    /// Durations of complete busy periods with both start and finish timestamps.
    pub duration: DurationSummary,
    /// Completed executor cycle counts per busy period.
    pub cycles: CountSummary,
}

/// Summary of the complete runtime model.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct Summary {
    /// Logical runtimes.
    pub runtimes: u64,
    /// Logical workers, including explicit unassigned groups.
    pub workers: u64,
    /// Worker-local task groups.
    pub task_groups: u64,
    /// Canonical tasks.
    pub tasks: u64,
    /// Complete, unambiguous polls.
    pub polls: u64,
    /// Complete, unambiguous blocking executions.
    pub executions: u64,
}

/// Summary of one runtime.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct RuntimeSummary {
    /// Logical workers, including an unassigned worker when present.
    pub workers: u64,
    /// Worker-local task groups.
    pub task_groups: u64,
    /// Canonical tasks.
    pub tasks: u64,
    /// Complete polls.
    pub polls: u64,
    /// Complete blocking executions.
    pub executions: u64,
    /// Tasks whose retained evidence does not establish a category.
    pub unknown_tasks: u64,
}

/// Summary local to one execution worker.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct WorkerSummary {
    /// Task groups on this worker.
    pub task_groups: u64,
    /// Canonical tasks associated with this worker.
    pub tasks: u64,
    /// Complete polls executed on this worker.
    pub polls: u64,
    /// Complete blocking executions on this worker.
    pub executions: u64,
    /// Retained worker park events.
    pub parks: u64,
    /// Retained worker unpark events.
    pub unparks: u64,
    /// Poll durations local to this worker.
    pub poll_time: DurationSummary,
    /// Queue times and later poll delays on this worker.
    pub poll_delay: DurationSummary,
    /// Blocking queue times local to this worker.
    pub queue_time: DurationSummary,
    /// Blocking execution durations local to this worker.
    pub execution_time: DurationSummary,
    /// Complete executor cycles observed on this asynchronous worker.
    pub cycles: CycleSummary,
    /// Busy periods between unpark and park observed on this asynchronous worker.
    pub busy_periods: BusyPeriodSummary,
}

/// Summary local to one worker and task descriptor group.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct TaskGroupSummary {
    /// Canonical tasks associated with this worker group.
    pub tasks: u64,
    /// Complete polls executed on this worker.
    pub polls: u64,
    /// Complete blocking executions on this worker.
    pub executions: u64,
    /// Task outcomes across canonical group members.
    pub outcomes: TaskOutcomeSummary,
    /// Poll durations local to this worker group.
    pub poll_time: DurationSummary,
    /// Queue times and later poll delays in this worker group.
    pub poll_delay: DurationSummary,
    /// Blocking queue times local to this worker group.
    pub queue_time: DurationSummary,
    /// Blocking execution durations local to this worker group.
    pub execution_time: DurationSummary,
}

/// Task state totals for one runtime group.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct TaskOutcomeSummary {
    /// Tasks with queued, running, or waiting final state.
    pub active: u64,
    /// Tasks with completed final state.
    pub completed: u64,
    /// Tasks with canceled final state.
    pub cancelled: u64,
    /// Tasks with panicked final state.
    pub panicked: u64,
}

/// Summary of one canonical task across all associated workers.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct TaskSummary {
    /// Direct and confidently attributed event occurrences.
    pub events: u64,
    /// Complete polls across all workers.
    pub polls: u64,
    /// Whether a complete blocking execution is retained.
    pub execution: bool,
    /// Poll durations across all workers.
    pub poll_time: DurationSummary,
    /// Queue times and later poll delays across all workers.
    pub poll_delay: DurationSummary,
}

/// Time an asynchronous task spent in the queue before its first poll.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub struct QueueTime {
    /// Worker thread that started the first poll.
    pub worker: ThreadId,
    /// Time when the worker started the first poll.
    pub started_at: EventTimestamp,
    /// Time from spawn to first poll.
    pub duration: Duration,
}

/// Reason that retained lifecycle evidence was not exposed as a poll or execution.
#[derive(Clone, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub enum DiagnosticKind {
    /// A finish boundary has no retained start.
    MissingPollStart,
    /// A start boundary has no retained finish.
    MissingPollFinish,
    /// Poll boundaries are nested on one recorder thread.
    NestedPoll,
    /// Poll boundaries conflict by task, worker, or thread.
    ConflictingPoll,
    /// Recorder sequences are missing or duplicated inside the poll.
    DiscontinuousPoll,
    /// Poll timestamps move backwards.
    ReversedPollTimestamp,
    /// Runtime-task events were disabled for the capture.
    RuntimeEventsDisabled,
    /// Runtime-task events were sampled, so complete attribution is not possible.
    RuntimeEventsSampled,
    /// The same task has overlapping polls on different recorder threads.
    ConcurrentPoll,
    /// A blocking finish has no retained start boundary.
    MissingExecutionStart,
    /// A blocking start boundary has no retained finish.
    MissingExecutionFinish,
    /// Blocking execution boundaries conflict.
    ConflictingExecution,
    /// Runtime-task events were disabled, so execution attribution is incomplete.
    ExecutionEventsDisabled,
    /// Runtime-task events were sampled, so execution attribution is incomplete.
    ExecutionEventsSampled,
    /// Recorder sequences are missing or duplicated inside the execution.
    DiscontinuousExecution,
    /// Execution timestamps move backwards.
    ReversedExecutionTimestamp,
    /// The producer duration does not match retained execution timestamps.
    ExecutionDurationMismatch,
}

/// One typed runtime reconstruction diagnostic.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Diagnostic {
    pub(super) runtime_id: RuntimeId,
    pub(super) task_id: Option<TaskId>,
    pub(super) event_id: Option<EventId>,
    pub(super) kind: DiagnosticKind,
}

impl Diagnostic {
    /// Returns the affected runtime.
    #[must_use]
    pub fn runtime_id(&self) -> RuntimeId {
        self.runtime_id
    }

    /// Returns the affected task, when known.
    #[must_use]
    pub fn task_id(&self) -> Option<TaskId> {
        self.task_id
    }

    /// Returns one relevant source event, when retained.
    #[must_use]
    pub fn event_id(&self) -> Option<EventId> {
        self.event_id.clone()
    }

    /// Returns the diagnostic category.
    #[must_use]
    pub fn kind(&self) -> &DiagnosticKind {
        &self.kind
    }
}

/// Runtime reconstruction diagnostics.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct Diagnostics {
    pub(super) skipped_polls: u64,
    pub(super) skipped_executions: u64,
    pub(super) entries: Box<[Diagnostic]>,
}

impl Diagnostics {
    /// Returns the number of skipped poll candidates.
    #[must_use]
    pub fn skipped_polls(&self) -> u64 {
        self.skipped_polls
    }

    /// Returns the number of skipped blocking execution candidates.
    #[must_use]
    pub fn skipped_executions(&self) -> u64 {
        self.skipped_executions
    }

    /// Returns typed diagnostics in deterministic order.
    #[must_use]
    pub fn entries(&self) -> &[Diagnostic] {
        &self.entries
    }
}
