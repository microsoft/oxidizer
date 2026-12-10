// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Eager runtime, worker, task-group, task, poll, and execution models.

// Intentional design boundary: producers emit observations only. Keep worker
// identity, kind, state, grouping, and task attribution inference in this
// module. Do not require producers to retain a duplicate worker identity or a
// task-to-worker map.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::slice;
use std::sync::Arc;
use std::time::Duration;

use seismograph::Location;
use seismograph::recorder::Policies;
use seismograph::recorder::event::{BacktraceCapture, EventKind, EventPayload, EventSequence, EventTimestamp};
use seismograph::recorder::runtime::{RuntimeEvent, RuntimeId, TaskId};
use seismograph::recorder::thread::ThreadId;
use seismograph_runtime::TaskOutcome;
use seismograph_runtime::snapshot::{RuntimeState, Snapshot};

use crate::build::{EventObservation, EventObserver};
use crate::capture::{CompactEvent, Storage};
use crate::{CallSite, EventCollection, EventId, EventSummary};

pub(crate) fn task_key(kind: EventKind, payload: EventPayload) -> Option<TaskKey> {
    let EventPayload::Runtime(payload) = payload else {
        return None;
    };
    task_id(kind, payload.subject_id, payload.related_id).map(|task_id| TaskKey::new(payload.runtime_id, task_id))
}

/// Capture-scoped identity of one task.
#[derive(Clone, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct TaskKey {
    runtime_id: RuntimeId,
    task_id: TaskId,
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
    fn new(runtime_id: RuntimeId, thread_id: Option<ThreadId>) -> Self {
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
    thread_id: ThreadId,
    start_sequence: EventSequence,
    finish_sequence: EventSequence,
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
    runtime_id: RuntimeId,
    task_id: Option<TaskId>,
    event_id: Option<EventId>,
    kind: DiagnosticKind,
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
    skipped_polls: u64,
    skipped_executions: u64,
    entries: Box<[Diagnostic]>,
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

/// Eager immutable runtime hierarchy.
pub struct Model {
    summary: Summary,
    runtimes: Box<[Runtime]>,
    tasks: BTreeMap<TaskKey, Arc<Task>>,
    diagnostics: Diagnostics,
}

/// One logical runtime.
pub struct Runtime {
    id: RuntimeId,
    name: Box<str>,
    lifecycle_backtraces: Option<BacktraceCapture>,
    state: RuntimeState,
    created_at: Option<EventTimestamp>,
    retired_at: Option<EventTimestamp>,
    summary: RuntimeSummary,
    workers: Box<[Worker]>,
    tasks: Box<[Arc<Task>]>,
    diagnostics: Diagnostics,
}

/// One logical worker, including the explicit unassigned worker.
pub struct Worker {
    key: WorkerKey,
    kind: WorkerKind,
    state: Option<WorkerState>,
    current_task: Option<TaskId>,
    summary: WorkerSummary,
    busy_periods: Box<[BusyPeriod]>,
    task_groups: Box<[TaskGroup]>,
}

/// One continuous active period on an asynchronous worker between unpark and park.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct BusyPeriod {
    started_at: Option<EventTimestamp>,
    finished_at: Option<EventTimestamp>,
    duration: Option<Duration>,
    summary: CycleSummary,
    cycles: Box<[ExecutorCycle]>,
}

/// One complete executor cycle executed on an asynchronous worker.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ExecutorCycle {
    started_at: EventTimestamp,
    finished_at: EventTimestamp,
    duration: Duration,
    new_tasks: u64,
    woken_tasks: u64,
}

/// Tasks that share one worker-local source location and task category.
pub struct TaskGroup {
    kind: TaskKind,
    summary: TaskGroupSummary,
    location: Option<Location>,
    body_size: Option<u64>,
    tasks: Box<[Arc<Task>]>,
    poll_durations: Box<[Duration]>,
    poll_delays: Box<[Duration]>,
    queue_times: Box<[Duration]>,
    execution_durations: Box<[Duration]>,
}

/// One canonical task shared by every associated worker group.
pub struct Task {
    key: TaskKey,
    parent: Option<TaskId>,
    call_site: CallSite,
    body_size: Option<u64>,
    workers: Box<[ThreadId]>,
    state: TaskState,
    kind: TaskKind,
    spawn_event: Option<EventId>,
    summary: TaskSummary,
    queue_time: Option<QueueTime>,
    polls: Box<[Poll]>,
    execution: Option<Execution>,
    events: EventCollection,
}

/// One complete, unambiguous asynchronous poll.
pub struct Poll {
    id: PollId,
    worker: ThreadId,
    started_at: EventTimestamp,
    finished_at: EventTimestamp,
    outcome: Option<TaskOutcome>,
    duration: Duration,
    delay: Option<Duration>,
    events: EventCollection,
}

/// One complete, unambiguous blocking execution.
pub struct Execution {
    worker: ThreadId,
    started_at: EventTimestamp,
    finished_at: EventTimestamp,
    outcome: TaskOutcome,
    duration: Duration,
    queue_time: Option<Duration>,
    events: EventCollection,
}

/// Borrowed iterator over already-resolved canonical task handles.
#[derive(Debug)]
pub struct Tasks<'a> {
    inner: slice::Iter<'a, Arc<Task>>,
}

/// Borrowed iterator over one worker category.
#[derive(Debug)]
pub struct Workers<'a> {
    inner: slice::Iter<'a, Worker>,
    kind: WorkerKind,
    remaining: usize,
}

impl<'a> Iterator for Tasks<'a> {
    type Item = &'a Task;

    fn next(&mut self) -> Option<Self::Item> {
        self.inner.next().map(Arc::as_ref)
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        self.inner.size_hint()
    }
}

impl DoubleEndedIterator for Tasks<'_> {
    fn next_back(&mut self) -> Option<Self::Item> {
        self.inner.next_back().map(Arc::as_ref)
    }
}

impl ExactSizeIterator for Tasks<'_> {}

impl<'a> Iterator for Workers<'a> {
    type Item = &'a Worker;

    fn next(&mut self) -> Option<Self::Item> {
        let worker = self.inner.find(|worker| worker.kind == self.kind)?;
        self.remaining -= 1;
        Some(worker)
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        (self.remaining, Some(self.remaining))
    }
}

impl DoubleEndedIterator for Workers<'_> {
    fn next_back(&mut self) -> Option<Self::Item> {
        let worker = self.inner.rfind(|worker| worker.kind == self.kind)?;
        self.remaining -= 1;
        Some(worker)
    }
}

impl ExactSizeIterator for Workers<'_> {}

impl Model {
    /// Returns the runtime-model summary.
    #[must_use]
    pub fn summary(&self) -> &Summary {
        &self.summary
    }

    /// Returns runtimes in identity order.
    #[must_use]
    pub fn runtimes(&self) -> &[Runtime] {
        &self.runtimes
    }

    /// Finds one runtime.
    #[must_use]
    pub fn get(&self, id: RuntimeId) -> Option<&Runtime> {
        self.runtimes
            .binary_search_by_key(&id, |runtime| runtime.id)
            .ok()
            .map(|index| &self.runtimes[index])
    }

    /// Finds one canonical task through the secondary identity index.
    #[must_use]
    pub fn task(&self, key: &TaskKey) -> Option<&Task> {
        self.tasks.get(key).map(Arc::as_ref)
    }

    /// Returns runtime reconstruction diagnostics.
    #[must_use]
    pub fn diagnostics(&self) -> &Diagnostics {
        &self.diagnostics
    }
}

impl Runtime {
    /// Returns the runtime identity.
    #[must_use]
    pub fn id(&self) -> RuntimeId {
        self.id
    }

    /// Returns the source name or an event-only fallback.
    #[must_use]
    pub fn name(&self) -> &str {
        &self.name
    }

    /// Returns the source backtrace policy, when a source row is retained.
    #[must_use]
    pub fn lifecycle_backtraces(&self) -> Option<BacktraceCapture> {
        self.lifecycle_backtraces
    }

    /// Returns the authoritative final runtime state.
    #[must_use]
    pub fn state(&self) -> RuntimeState {
        self.state
    }

    /// Returns the source creation timestamp, when retained.
    #[must_use]
    pub fn created_at(&self) -> Option<EventTimestamp> {
        self.created_at
    }

    /// Returns the source retirement timestamp, when retained.
    #[must_use]
    pub fn retired_at(&self) -> Option<EventTimestamp> {
        self.retired_at
    }

    /// Returns the eager runtime summary.
    #[must_use]
    pub fn summary(&self) -> &RuntimeSummary {
        &self.summary
    }

    /// Returns workers in worker-key order.
    #[must_use]
    pub fn workers(&self) -> &[Worker] {
        &self.workers
    }

    /// Iterates asynchronous workers.
    #[must_use]
    pub fn async_workers(&self) -> Workers<'_> {
        self.workers_by_kind(WorkerKind::Asynchronous)
    }

    /// Iterates blocking workers.
    #[must_use]
    pub fn blocking_workers(&self) -> Workers<'_> {
        self.workers_by_kind(WorkerKind::Blocking)
    }

    /// Iterates workers whose task evidence does not establish a category.
    #[must_use]
    pub fn unknown_workers(&self) -> Workers<'_> {
        self.workers_by_kind(WorkerKind::Unknown)
    }

    /// Iterates canonical tasks without identity lookups or reference-count changes.
    #[must_use]
    pub fn tasks(&self) -> Tasks<'_> {
        Tasks { inner: self.tasks.iter() }
    }

    /// Returns diagnostics for this runtime.
    #[must_use]
    pub fn diagnostics(&self) -> &Diagnostics {
        &self.diagnostics
    }

    fn workers_by_kind(&self, kind: WorkerKind) -> Workers<'_> {
        let remaining = self.workers.iter().filter(|worker| worker.kind == kind).count();
        Workers {
            inner: self.workers.iter(),
            kind,
            remaining,
        }
    }
}

impl Worker {
    /// Returns the worker key.
    #[must_use]
    pub fn key(&self) -> &WorkerKey {
        &self.key
    }

    /// Returns the worker category.
    #[must_use]
    pub fn kind(&self) -> &WorkerKind {
        &self.kind
    }

    /// Returns the recorder thread that identifies this worker.
    #[must_use]
    pub fn thread_id(&self) -> Option<ThreadId> {
        self.key.thread_id()
    }

    /// Returns the latest retained worker state.
    #[must_use]
    pub fn state(&self) -> Option<WorkerState> {
        self.state
    }

    /// Returns the task with a retained unfinished execution boundary.
    #[must_use]
    pub fn current_task(&self) -> Option<TaskId> {
        self.current_task
    }

    /// Returns worker-local statistics.
    #[must_use]
    pub fn summary(&self) -> &WorkerSummary {
        &self.summary
    }

    /// Returns retained busy periods for this asynchronous worker in chronological order.
    #[must_use]
    pub fn busy_periods(&self) -> &[BusyPeriod] {
        &self.busy_periods
    }

    /// Returns worker-local task groups.
    #[must_use]
    pub fn task_groups(&self) -> &[TaskGroup] {
        &self.task_groups
    }
}

impl BusyPeriod {
    /// Returns the retained start timestamp (`WorkerStarted` or `WorkerUnparked`), when present.
    #[must_use]
    pub fn started_at(&self) -> Option<EventTimestamp> {
        self.started_at
    }

    /// Returns the retained finish timestamp (`WorkerParked` or `WorkerStopped`), when present.
    #[must_use]
    pub fn finished_at(&self) -> Option<EventTimestamp> {
        self.finished_at
    }

    /// Returns the duration of this busy period when both boundaries are retained and non-decreasing.
    #[must_use]
    pub fn duration(&self) -> Option<Duration> {
        self.duration
    }

    /// Returns statistics for complete executor cycles inside this busy period.
    #[must_use]
    pub fn summary(&self) -> &CycleSummary {
        &self.summary
    }

    /// Returns complete executor cycles executed during this busy period in chronological order.
    #[must_use]
    pub fn cycles(&self) -> &[ExecutorCycle] {
        &self.cycles
    }
}

impl ExecutorCycle {
    /// Returns the retained start timestamp.
    #[must_use]
    pub fn started_at(&self) -> EventTimestamp {
        self.started_at
    }

    /// Returns the retained finish timestamp.
    #[must_use]
    pub fn finished_at(&self) -> EventTimestamp {
        self.finished_at
    }

    /// Returns the duration derived from retained cycle timestamps.
    #[must_use]
    pub fn duration(&self) -> Duration {
        self.duration
    }

    /// Returns the number of newly accepted tasks in this cycle.
    #[must_use]
    pub fn new_tasks(&self) -> u64 {
        self.new_tasks
    }

    /// Returns the number of awakened tasks in this cycle.
    #[must_use]
    pub fn woken_tasks(&self) -> u64 {
        self.woken_tasks
    }
}

impl TaskGroup {
    /// Returns the task category.
    #[must_use]
    pub fn kind(&self) -> &TaskKind {
        &self.kind
    }

    /// Returns worker-local statistics.
    #[must_use]
    pub fn summary(&self) -> &TaskGroupSummary {
        &self.summary
    }

    /// Returns the shared source location for this task group, when retained.
    #[must_use]
    pub fn location(&self) -> Option<&Location> {
        self.location.as_ref()
    }

    /// Returns the first recorded body size in task order, or `None` if no task has one.
    #[must_use]
    pub fn body_size(&self) -> Option<u64> {
        self.body_size
    }

    /// Iterates pre-resolved canonical tasks without an identity lookup or `Arc` clone.
    #[must_use]
    pub fn tasks(&self) -> Tasks<'_> {
        Tasks { inner: self.tasks.iter() }
    }

    /// Returns complete local poll-duration samples.
    #[must_use]
    pub fn poll_durations(&self) -> &[Duration] {
        &self.poll_durations
    }

    /// Returns queue times and later poll delays on this worker.
    #[must_use]
    pub fn poll_delays(&self) -> &[Duration] {
        &self.poll_delays
    }

    /// Returns complete local blocking queue-time samples.
    #[must_use]
    pub fn queue_times(&self) -> &[Duration] {
        &self.queue_times
    }

    /// Returns complete local blocking execution-duration samples.
    #[must_use]
    pub fn execution_durations(&self) -> &[Duration] {
        &self.execution_durations
    }
}

impl Task {
    /// Returns the task key.
    #[must_use]
    pub fn key(&self) -> &TaskKey {
        &self.key
    }

    /// Returns the parent task, when retained.
    #[must_use]
    pub fn parent(&self) -> Option<TaskId> {
        self.parent
    }

    /// Returns the unified spawn call-site identity for this task.
    #[must_use]
    pub const fn call_site(&self) -> &CallSite {
        &self.call_site
    }

    /// Returns the concrete body size, including known zero.
    #[must_use]
    pub fn body_size(&self) -> Option<u64> {
        self.body_size
    }

    /// Returns worker threads that executed or polled this task.
    #[must_use]
    pub fn workers(&self) -> &[ThreadId] {
        &self.workers
    }

    /// Returns the final retained task state.
    #[must_use]
    pub fn state(&self) -> &TaskState {
        &self.state
    }

    /// Returns the task category.
    #[must_use]
    pub fn kind(&self) -> &TaskKind {
        &self.kind
    }

    /// Returns the first retained spawn event.
    #[must_use]
    pub fn spawn_event(&self) -> Option<EventId> {
        self.spawn_event.clone()
    }

    /// Returns task-wide statistics.
    #[must_use]
    pub fn summary(&self) -> &TaskSummary {
        &self.summary
    }

    /// Returns the queue time when the capture retains both spawn and first poll start.
    ///
    /// This sample contributes to [`TaskSummary::poll_delay`], but not to an individual poll's delay.
    #[must_use]
    pub fn queue_time(&self) -> Option<QueueTime> {
        self.queue_time
    }

    /// Returns all complete eligible polls across associated workers.
    #[must_use]
    pub fn polls(&self) -> &[Poll] {
        &self.polls
    }

    /// Finds one complete poll through its secondary identity.
    #[must_use]
    pub fn poll(&self, id: &PollId) -> Option<&Poll> {
        self.polls.iter().find(|poll| &poll.id == id)
    }

    /// Returns confidently actor-attributed task events.
    #[must_use]
    pub fn events(&self) -> &EventCollection {
        &self.events
    }

    /// Returns the complete blocking execution, when retained.
    #[must_use]
    pub fn execution(&self) -> Option<&Execution> {
        self.execution.as_ref()
    }
}

impl Poll {
    /// Returns the poll identity.
    #[must_use]
    pub fn id(&self) -> &PollId {
        &self.id
    }

    /// Returns the worker thread that executed this poll.
    #[must_use]
    pub fn worker(&self) -> ThreadId {
        self.worker
    }

    /// Returns the retained start timestamp.
    #[must_use]
    pub fn started_at(&self) -> EventTimestamp {
        self.started_at
    }

    /// Returns the retained finish timestamp.
    #[must_use]
    pub fn finished_at(&self) -> EventTimestamp {
        self.finished_at
    }

    /// Returns the terminal outcome that the recorder associated with this poll.
    ///
    /// An adjacent completion or panic can establish the outcome. A separate cancellation cannot.
    #[must_use]
    pub fn outcome(&self) -> Option<&TaskOutcome> {
        self.outcome.as_ref()
    }

    /// Returns the duration derived from retained poll timestamps.
    #[must_use]
    pub fn duration(&self) -> Duration {
        self.duration
    }

    /// Returns the poll delay after a wake or the delay recorded at poll start.
    ///
    /// When a wake overlaps the preceding poll, the wait starts when that poll finishes.
    /// Returns `None` when neither source establishes a delay.
    #[must_use]
    pub fn poll_delay(&self) -> Option<Duration> {
        self.delay
    }

    /// Returns events confidently attributed to this poll.
    #[must_use]
    pub fn events(&self) -> &EventCollection {
        &self.events
    }
}

impl Execution {
    /// Returns the blocking worker.
    #[must_use]
    pub fn worker(&self) -> ThreadId {
        self.worker
    }

    /// Returns the retained start timestamp.
    #[must_use]
    pub fn started_at(&self) -> EventTimestamp {
        self.started_at
    }

    /// Returns the retained finish timestamp.
    #[must_use]
    pub fn finished_at(&self) -> EventTimestamp {
        self.finished_at
    }

    /// Returns the terminal execution outcome.
    #[must_use]
    pub fn outcome(&self) -> &TaskOutcome {
        &self.outcome
    }

    /// Returns the producer-reported execution duration.
    #[must_use]
    pub fn duration(&self) -> Duration {
        self.duration
    }

    /// Returns the queue time from spawn to execution start when both events are retained.
    #[must_use]
    pub fn queue_time(&self) -> Option<Duration> {
        self.queue_time
    }

    /// Returns events confidently attributed to this execution.
    #[must_use]
    pub fn events(&self) -> &EventCollection {
        &self.events
    }
}

pub(crate) struct Builder {
    source: Option<Snapshot>,
    recording: Policies,
    event_indices_by_thread: BTreeMap<ThreadId, Vec<usize>>,
    runtime_event_indices: Vec<usize>,
    observed_events: usize,
}

impl Builder {
    pub(crate) fn new(source: Option<&Snapshot>, recording: Policies) -> Self {
        Self {
            source: source.cloned(),
            recording,
            event_indices_by_thread: BTreeMap::new(),
            runtime_event_indices: Vec::new(),
            observed_events: 0,
        }
    }

    pub(crate) fn finish(self, storage: &Arc<Storage>, expected_events: usize) -> Model {
        debug_assert_eq!(
            self.observed_events, expected_events,
            "the runtime builder must observe each event in its source collection exactly once"
        );
        Finalizer::new(self, storage).finish()
    }
}

impl EventObserver for Builder {
    fn observe(&mut self, event: EventObservation) {
        self.observed_events = self.observed_events.saturating_add(1);
        self.event_indices_by_thread.entry(event.thread_id).or_default().push(event.index);
        // #[gamma::skip(cond.always_true, reason = "Non-runtime events are ignored by lifecycle decoding, so adding their indexes changes only sorting work.")]
        if event.is_runtime {
            self.runtime_event_indices.push(event.index);
        }
    }
}

struct Finalizer<'a> {
    storage: &'a Arc<Storage>,
    recording: Policies,
    event_indices_by_thread: BTreeMap<ThreadId, Vec<usize>>,
    runtime_event_indices: Vec<usize>,
    runtimes: BTreeMap<RuntimeId, RuntimeBuilder>,
    scheduling_by_start: HashMap<usize, u64>,
    diagnostics: Vec<Diagnostic>,
    skipped_polls: u64,
    skipped_executions: u64,
}

struct RuntimeBuilder {
    id: RuntimeId,
    name: String,
    lifecycle_backtraces: Option<BacktraceCapture>,
    state: RuntimeState,
    created_at: Option<EventTimestamp>,
    retired_at: Option<EventTimestamp>,
    state_from_source: bool,
    workers: BTreeMap<Option<ThreadId>, WorkerBuilder>,
    tasks: BTreeMap<TaskId, TaskBuilder>,
}

#[derive(Default)]
struct CountAccumulator {
    samples: u64,
    total: u64,
    wide_total: u128,
    minimum: Option<u64>,
    maximum: Option<u64>,
}

impl CountAccumulator {
    fn observe(&mut self, sample: u64) {
        self.samples = self.samples.saturating_add(1);
        self.total = self.total.saturating_add(sample);
        self.wide_total = self.wide_total.saturating_add(u128::from(sample));
        self.minimum = Some(self.minimum.map_or(sample, |current| current.min(sample)));
        self.maximum = Some(self.maximum.map_or(sample, |current| current.max(sample)));
    }

    fn finish(self) -> CountSummary {
        let mean = self
            .wide_total
            .checked_div(u128::from(self.samples))
            .map(|mean| u64::try_from(mean).expect("mean of u64 values always fits in u64"));
        CountSummary {
            samples: self.samples,
            total: self.total,
            minimum: self.minimum,
            mean,
            maximum: self.maximum,
        }
    }
}

struct BusyPeriodBuilder {
    started_at: Option<EventTimestamp>,
    cycles: Vec<ExecutorCycle>,
    cycle_durations: Vec<Duration>,
    new_tasks: CountAccumulator,
    woken_tasks: CountAccumulator,
}

impl BusyPeriodBuilder {
    fn started(started_at: EventTimestamp) -> Self {
        Self {
            started_at: Some(started_at),
            cycles: Vec::new(),
            cycle_durations: Vec::new(),
            new_tasks: CountAccumulator::default(),
            woken_tasks: CountAccumulator::default(),
        }
    }

    fn truncated() -> Self {
        Self {
            started_at: None,
            cycles: Vec::new(),
            cycle_durations: Vec::new(),
            new_tasks: CountAccumulator::default(),
            woken_tasks: CountAccumulator::default(),
        }
    }

    fn push_cycle(&mut self, cycle: ExecutorCycle) {
        self.cycle_durations.push(cycle.duration);
        self.new_tasks.observe(cycle.new_tasks);
        self.woken_tasks.observe(cycle.woken_tasks);
        self.cycles.push(cycle);
    }

    fn finish(self, finished_at: Option<EventTimestamp>) -> BusyPeriod {
        let duration = self
            .started_at
            .zip(finished_at)
            .and_then(|(start, finish)| finish.ticks().checked_sub(start.ticks()))
            .map(Duration::from_nanos);
        let summary = CycleSummary {
            cycles: count(self.cycles.len()),
            duration: duration_summary(self.cycle_durations),
            new_tasks: self.new_tasks.finish(),
            woken_tasks: self.woken_tasks.finish(),
        };
        BusyPeriod {
            started_at: self.started_at,
            finished_at,
            duration,
            summary,
            cycles: self.cycles.into_boxed_slice(),
        }
    }
}

struct WorkerBuilder {
    saw_asynchronous: bool,
    saw_blocking: bool,
    state: Option<WorkerState>,
    current_task: Option<TaskId>,
    parks: u64,
    unparks: u64,
    open_cycle: Option<EventTimestamp>,
    open_busy_period: Option<BusyPeriodBuilder>,
    busy_periods: Vec<BusyPeriod>,
    busy_period_durations: Vec<Duration>,
    busy_period_cycles: CountAccumulator,
    cycle_durations: Vec<Duration>,
    cycle_new_tasks: CountAccumulator,
    cycle_woken_tasks: CountAccumulator,
}

#[derive(Clone, Copy, Eq, PartialEq)]
enum FirstPoll {
    Unseen,
    Found { worker: ThreadId, at: EventTimestamp },
    Unavailable,
}

struct TaskBuilder {
    key: TaskKey,
    parent: Option<TaskId>,
    location: Option<Location>,
    body_size: Option<u64>,
    workers: BTreeSet<ThreadId>,
    state: TaskState,
    kind: TaskKind,
    spawn_event_index: Option<usize>,
    spawned_at: Option<EventTimestamp>,
    direct_event_indices: BTreeSet<usize>,
    polls: Vec<PollDraft>,
    execution: Option<ExecutionDraft>,
    blocking_start: Option<BlockingStart>,
    first_poll: FirstPoll,
    ready_at: Option<EventTimestamp>,
    last_poll_finish: Option<EventTimestamp>,
}

struct BlockingStart {
    index: usize,
    thread: ThreadId,
    timestamp: EventTimestamp,
}

struct PollDraft {
    thread: ThreadId,
    start_index: usize,
    finish_index: usize,
    event_indices: Vec<usize>,
    started_at: EventTimestamp,
    finished_at: EventTimestamp,
    duration_nanos: u64,
    poll_delay_nanos: Option<u64>,
    outcome: Option<TaskOutcome>,
    rejection: Option<DiagnosticKind>,
}

struct ExecutionDraft {
    worker: ThreadId,
    event_indices: Vec<usize>,
    started_at: EventTimestamp,
    finished_at: EventTimestamp,
    duration_nanos: u64,
    outcome: TaskOutcome,
}

struct OpenPoll {
    key: TaskKey,
    position: usize,
    index: usize,
    nested: bool,
}

impl<'a> Finalizer<'a> {
    fn new(builder: Builder, storage: &'a Arc<Storage>) -> Self {
        let mut runtimes = BTreeMap::new();
        if let Some(source) = builder.source {
            for runtime in source.runtimes {
                runtimes.insert(
                    runtime.id,
                    RuntimeBuilder {
                        id: runtime.id,
                        name: runtime.name,
                        lifecycle_backtraces: Some(runtime.lifecycle_backtraces),
                        state: runtime.state,
                        created_at: Some(runtime.created_at),
                        retired_at: runtime.retired_at,
                        state_from_source: true,
                        workers: BTreeMap::new(),
                        tasks: BTreeMap::new(),
                    },
                );
            }
        }
        Self {
            storage,
            recording: builder.recording,
            event_indices_by_thread: builder.event_indices_by_thread,
            runtime_event_indices: builder.runtime_event_indices,
            runtimes,
            scheduling_by_start: HashMap::new(),
            diagnostics: Vec::new(),
            skipped_polls: 0,
            skipped_executions: 0,
        }
    }

    fn finish(mut self) -> Model {
        for indices in self.event_indices_by_thread.values_mut() {
            indices.sort_unstable_by_key(|&index| (self.storage.events[index].sequence, index));
        }
        self.observe_chronological_lifecycle();
        self.collect_polls();
        self.finish_open_executions();

        let mut task_index = BTreeMap::new();
        let mut runtimes = Vec::with_capacity(self.runtimes.len());
        let all_diagnostics = Diagnostics {
            skipped_polls: self.skipped_polls,
            skipped_executions: self.skipped_executions,
            entries: self.diagnostics.clone().into_boxed_slice(),
        };
        for runtime_builder in std::mem::take(&mut self.runtimes).into_values() {
            let runtime_id = runtime_builder.id;
            let runtime_diagnostics = diagnostics_for_runtime(&all_diagnostics, runtime_id);
            let runtime = self.finish_runtime(runtime_builder, runtime_diagnostics);
            for task in &runtime.tasks {
                task_index.insert(task.key.clone(), Arc::clone(task));
            }
            runtimes.push(runtime);
        }
        let summary = Summary {
            runtimes: count(runtimes.len()),
            workers: runtimes.iter().map(|runtime| count(runtime.workers.len())).sum(),
            task_groups: runtimes
                .iter()
                .flat_map(|runtime| runtime.workers.iter())
                .map(|worker| count(worker.task_groups.len()))
                .sum(),
            tasks: count(task_index.len()),
            polls: task_index.values().map(|task| count(task.polls.len())).sum(),
            executions: task_index.values().map(|task| u64::from(task.execution.is_some())).sum(),
        };
        Model {
            summary,
            runtimes: runtimes.into_boxed_slice(),
            tasks: task_index,
            diagnostics: all_diagnostics,
        }
    }

    fn runtime_mut(&mut self, id: RuntimeId) -> &mut RuntimeBuilder {
        self.runtimes.entry(id).or_insert_with(|| RuntimeBuilder {
            id,
            name: format!("runtime #{}", id.get()),
            lifecycle_backtraces: None,
            state: RuntimeState::Running,
            created_at: None,
            retired_at: None,
            state_from_source: false,
            workers: BTreeMap::new(),
            tasks: BTreeMap::new(),
        })
    }

    fn observe_chronological_lifecycle(&mut self) {
        let events = &self.storage.events;
        self.runtime_event_indices.sort_unstable_by_key(|&index| {
            let event = &events[index];
            (event.thread_id, event.sequence, index)
        });
        let mut ordered = Vec::with_capacity(self.runtime_event_indices.len());
        for recorder in self
            .runtime_event_indices
            .chunk_by(|&a, &b| events[a].thread_id == events[b].thread_id)
        {
            let mut observed_at = EventTimestamp::from_ticks(0);
            for &index in recorder {
                let event = &events[index];
                // Ready records carry the wake time, not the time the recorder wrote them.
                observed_at = if event.kind == EventKind::TaskReady {
                    observed_at.max(event.timestamp)
                } else {
                    event.timestamp
                };
                ordered.push((observed_at, event.thread_id, event.sequence, index));
            }
        }
        ordered.sort_unstable();
        for (_, _, _, index) in ordered {
            self.observe_lifecycle(index);
        }
    }

    fn observe_lifecycle(&mut self, index: usize) {
        let event = &self.storage.events[index];
        let EventPayload::Runtime(payload) = event.payload else {
            return;
        };
        let runtime = self.runtime_mut(payload.runtime_id);
        if !runtime.state_from_source {
            match event.kind {
                EventKind::RuntimeCreated => {
                    runtime.created_at = Some(event.timestamp);
                    runtime.state = RuntimeState::Running;
                }
                EventKind::RuntimeStopping => runtime.state = RuntimeState::Stopping,
                EventKind::RuntimeStopped => {
                    runtime.state = RuntimeState::Stopped;
                    runtime.retired_at = Some(event.timestamp);
                }
                _ => {}
            }
        }
        let worker_kind = worker_kind(event.kind, payload.value_0);
        let worker_event = worker_kind.is_some() || is_worker_lifecycle(event.kind);
        let worker_thread = worker_event.then_some(event.thread_id);
        if worker_event {
            let worker = runtime.workers.entry(Some(event.thread_id)).or_insert_with(WorkerBuilder::unknown);
            worker.observe(event.kind, event.timestamp, payload, worker_kind.as_ref());
        }
        let Some(task_id) = task_id(event.kind, payload.subject_id, payload.related_id) else {
            return;
        };
        let task = runtime
            .tasks
            .entry(task_id)
            .or_insert_with(|| TaskBuilder::new(payload.runtime_id, task_id));
        task.direct_event_indices.insert(index);
        if let Some(worker_thread) = worker_thread {
            task.workers.insert(worker_thread);
        }
        let poll_delay = task.observe(index, event, payload);
        if let Some(worker_thread) = worker_thread {
            let worker = runtime
                .workers
                .get_mut(&Some(worker_thread))
                .expect("the event thread was inserted before task state was updated");
            match event.kind {
                EventKind::TaskPollStarted | EventKind::BlockingTaskStarted => {
                    worker.current_task = Some(task_id);
                }
                EventKind::TaskPollFinished
                | EventKind::BlockingTaskCompleted
                | EventKind::BlockingTaskCanceled
                | EventKind::BlockingTaskPanicked
                    if worker.current_task == Some(task_id) =>
                {
                    worker.current_task = None;
                }
                _ => {}
            }
        } else if matches!(
            event.kind,
            EventKind::TaskCompleted | EventKind::TaskCanceled | EventKind::TaskPanicked
        ) {
            for worker in runtime.workers.values_mut() {
                if worker.current_task == Some(task_id) {
                    worker.current_task = None;
                }
            }
        }
        if let Some(delay) = poll_delay {
            self.scheduling_by_start.insert(index, delay);
        }
        if matches!(
            event.kind,
            EventKind::BlockingTaskCompleted | EventKind::BlockingTaskCanceled | EventKind::BlockingTaskPanicked
        ) {
            self.finish_execution(payload.runtime_id, task_id, index, payload.value_0);
        }
    }

    fn finish_execution(&mut self, runtime_id: RuntimeId, task_id: TaskId, finish_index: usize, duration_nanos: u64) {
        let event = &self.storage.events[finish_index];
        let outcome = outcome_from_kind(event.kind).expect("blocking terminal kinds always have outcomes");
        let start = self
            .runtimes
            .get_mut(&runtime_id)
            .and_then(|runtime| runtime.tasks.get_mut(&task_id))
            .expect("the task is inserted before its execution is finalized")
            .blocking_start
            .take();
        let Some(start) = start else {
            self.skipped_executions = self.skipped_executions.saturating_add(1);
            self.push_diagnostic(runtime_id, Some(task_id), Some(finish_index), DiagnosticKind::MissingExecutionStart);
            return;
        };
        let event_indices = self.continuous_thread_range(start.thread, start.index, finish_index);
        let rejection = if !self.recording.runtime_tasks.enabled {
            Some(DiagnosticKind::ExecutionEventsDisabled)
        } else if self.recording.runtime_tasks.event_sampling.get() != 1 {
            Some(DiagnosticKind::ExecutionEventsSampled)
        } else if let Some(indices) = event_indices.as_deref() {
            validate_execution_range(self.storage, indices, duration_nanos)
        } else {
            Some(DiagnosticKind::ConflictingExecution)
        };
        if let Some(kind) = rejection {
            self.skipped_executions = self.skipped_executions.saturating_add(1);
            self.push_diagnostic(runtime_id, Some(task_id), Some(finish_index), kind);
            return;
        }
        let task = self
            .runtimes
            .get_mut(&runtime_id)
            .and_then(|runtime| runtime.tasks.get_mut(&task_id))
            .expect("the task remains available after execution validation");
        task.execution = Some(ExecutionDraft {
            worker: start.thread,
            event_indices: event_indices.expect("checked above"),
            started_at: start.timestamp,
            finished_at: event.timestamp,
            duration_nanos,
            outcome,
        });
    }

    fn finish_open_executions(&mut self) {
        let mut missing = Vec::new();
        for runtime in self.runtimes.values_mut() {
            for task in runtime.tasks.values_mut() {
                if let Some(start) = task.blocking_start.take() {
                    missing.push((runtime.id, task.key.task_id, start.index));
                }
            }
        }
        for (runtime_id, task_id, index) in missing {
            self.skipped_executions = self.skipped_executions.saturating_add(1);
            self.push_diagnostic(runtime_id, Some(task_id), Some(index), DiagnosticKind::MissingExecutionFinish);
        }
    }

    fn collect_polls(&mut self) {
        let policy_rejection = if !self.recording.runtime_tasks.enabled {
            Some(DiagnosticKind::RuntimeEventsDisabled)
        } else if self.recording.runtime_tasks.event_sampling.get() != 1 {
            Some(DiagnosticKind::RuntimeEventsSampled)
        } else {
            None
        };
        let mut candidates = Vec::<(TaskKey, PollDraft)>::new();
        let threads = std::mem::take(&mut self.event_indices_by_thread);
        for (thread_id, indices) in threads {
            let mut open = Vec::<OpenPoll>::new();
            for (position, &index) in indices.iter().enumerate() {
                let event = &self.storage.events[index];
                let EventPayload::Runtime(payload) = event.payload else {
                    continue;
                };
                let Some(task_id) = TaskId::from_raw(payload.subject_id) else {
                    continue;
                };
                let key = TaskKey::new(payload.runtime_id, task_id);
                match event.kind {
                    EventKind::TaskPollStarted => {
                        let nested = !open.is_empty();
                        // #[gamma::skip(cond.always_true, reason = "When no poll is open, the loop body is empty. When a poll is open, nested is already true.")]
                        if nested {
                            for poll in &mut open {
                                poll.nested = true;
                            }
                        }
                        open.push(OpenPoll {
                            key,
                            position,
                            index,
                            nested,
                        });
                    }
                    EventKind::TaskPollFinished => {
                        let Some(start) = self.take_poll_start(&mut open, &key, index) else {
                            continue;
                        };
                        let event_indices = indices[start.position..=position].to_vec();
                        let mut rejection = policy_rejection.clone();
                        if start.nested {
                            rejection = Some(DiagnosticKind::NestedPoll);
                        } else if let Some(kind) = validate_poll_range(self.storage, &event_indices) {
                            rejection = Some(kind);
                        }
                        let started_at = self.storage.events[start.index].timestamp;
                        candidates.push((
                            key,
                            PollDraft {
                                thread: thread_id,
                                start_index: start.index,
                                finish_index: index,
                                event_indices,
                                started_at,
                                finished_at: event.timestamp,
                                duration_nanos: event.timestamp.ticks().saturating_sub(started_at.ticks()),
                                poll_delay_nanos: self.scheduling_by_start.get(&start.index).copied(),
                                outcome: poll_outcome(payload.value_1).or_else(|| {
                                    let next = &self.storage.events[*indices.get(position + 1)?];
                                    adjacent_poll_outcome(event, next)
                                }),
                                rejection,
                            },
                        ));
                    }
                    _ => {}
                }
            }
            for poll in open {
                self.skipped_polls = self.skipped_polls.saturating_add(1);
                self.push_diagnostic(
                    poll.key.runtime_id,
                    Some(poll.key.task_id),
                    Some(poll.index),
                    DiagnosticKind::MissingPollFinish,
                );
            }
        }
        reject_concurrent_polls(&mut candidates);
        for (key, candidate) in candidates {
            if let Some(kind) = candidate.rejection.clone() {
                self.skipped_polls = self.skipped_polls.saturating_add(1);
                self.push_diagnostic(key.runtime_id, Some(key.task_id), Some(candidate.finish_index), kind);
            }
            let task = self
                .runtimes
                .get_mut(&key.runtime_id)
                .and_then(|runtime| runtime.tasks.get_mut(&key.task_id))
                .expect("poll candidates are created only after their task is observed");
            task.polls.push(candidate);
        }
    }

    fn take_poll_start(&mut self, open: &mut Vec<OpenPoll>, key: &TaskKey, finish_index: usize) -> Option<OpenPoll> {
        let Some(matching) = open.iter().rposition(|poll| &poll.key == key) else {
            self.skipped_polls = self.skipped_polls.saturating_add(1);
            self.push_diagnostic(
                key.runtime_id,
                Some(key.task_id),
                Some(finish_index),
                DiagnosticKind::MissingPollStart,
            );
            return None;
        };
        if matching + 1 == open.len() {
            return open.pop();
        }
        for poll in open.split_off(matching) {
            self.skipped_polls = self.skipped_polls.saturating_add(1);
            self.push_diagnostic(
                poll.key.runtime_id,
                Some(poll.key.task_id),
                Some(poll.index),
                DiagnosticKind::ConflictingPoll,
            );
        }
        None
    }

    fn continuous_thread_range(&self, thread: ThreadId, start: usize, finish: usize) -> Option<Vec<usize>> {
        let indices = self.event_indices_by_thread.get(&thread)?;
        let start_key = (self.storage.events[start].sequence, start);
        let finish_key = (self.storage.events[finish].sequence, finish);
        let start = indices
            .binary_search_by_key(&start_key, |&index| (self.storage.events[index].sequence, index))
            .expect("the start event came from this thread's event index and remains present");
        let finish = indices
            .binary_search_by_key(&finish_key, |&index| (self.storage.events[index].sequence, index))
            .ok()?;
        // #[gamma::skip(relational.le_to_lt, reason = "A complete execution has distinct start and finish events, so the two positions cannot be equal.")]
        (start <= finish).then(|| indices[start..=finish].to_vec())
    }

    fn finish_runtime(&self, builder: RuntimeBuilder, diagnostics: Diagnostics) -> Runtime {
        let runtime_id = builder.id;
        let mut tasks = Vec::with_capacity(builder.tasks.len());
        for task in builder.tasks.into_values() {
            tasks.push(Arc::new(self.finish_task(task)));
        }
        let mut worker_builders = builder.workers;
        let mut grouped = BTreeMap::<Option<ThreadId>, BTreeMap<(TaskKindKey, Option<Location>), Vec<Arc<Task>>>>::new();
        for task in &tasks {
            let unassigned = task.workers.is_empty();
            let worker_threads = task.workers.iter().copied().map(Some).chain(unassigned.then_some(None));
            for worker_thread in worker_threads {
                worker_builders.entry(worker_thread).or_insert_with(WorkerBuilder::unknown);
                grouped
                    .entry(worker_thread)
                    .or_default()
                    .entry((TaskKindKey::from(&task.kind), task.call_site().location().cloned()))
                    .or_default()
                    .push(Arc::clone(task));
            }
        }
        let mut workers = Vec::with_capacity(worker_builders.len());
        for (worker_thread, worker_builder) in worker_builders {
            let groups = grouped
                .remove(&worker_thread)
                .map(|worker_groups| {
                    worker_groups
                        .into_iter()
                        .map(|((kind, location), group_tasks)| {
                            TaskGroup::new(kind.task_kind(), location, group_tasks.into_boxed_slice(), worker_thread)
                        })
                        .collect()
                })
                .unwrap_or_default();
            workers.push(Worker::new(runtime_id, worker_thread, worker_builder, groups));
        }
        let summary = RuntimeSummary {
            workers: count(workers.len()),
            task_groups: workers.iter().map(|worker| count(worker.task_groups.len())).sum(),
            tasks: count(tasks.len()),
            polls: tasks.iter().map(|task| count(task.polls.len())).sum(),
            executions: tasks.iter().map(|task| u64::from(task.execution.is_some())).sum(),
            unknown_tasks: count(tasks.iter().filter(|task| task.kind == TaskKind::Unknown).count()),
        };
        Runtime {
            id: runtime_id,
            name: builder.name.into_boxed_str(),
            lifecycle_backtraces: builder.lifecycle_backtraces,
            state: builder.state,
            created_at: builder.created_at,
            retired_at: builder.retired_at,
            summary,
            workers: workers.into_boxed_slice(),
            tasks: tasks.into_boxed_slice(),
            diagnostics,
        }
    }

    fn finish_task(&self, builder: TaskBuilder) -> Task {
        let mut task_event_indices = builder.direct_event_indices;
        let mut polls = Vec::new();
        for draft in builder.polls.into_iter().filter(|poll| poll.rejection.is_none()) {
            task_event_indices.extend(draft.event_indices.iter().copied());
            let events = event_collection(self.storage, draft.event_indices);
            polls.push(Poll {
                id: PollId {
                    thread_id: draft.thread,
                    start_sequence: self.storage.events[draft.start_index].sequence,
                    finish_sequence: self.storage.events[draft.finish_index].sequence,
                },
                worker: draft.thread,
                started_at: draft.started_at,
                finished_at: draft.finished_at,
                outcome: draft.outcome,
                duration: Duration::from_nanos(draft.duration_nanos),
                delay: draft.poll_delay_nanos.map(Duration::from_nanos),
                events,
            });
        }
        polls.sort_by_key(|poll| (poll.started_at, poll.id.thread_id, poll.id.start_sequence));
        let execution = builder.execution.map(|draft| {
            task_event_indices.extend(draft.event_indices.iter().copied());
            let events = event_collection(self.storage, draft.event_indices);
            let queue_time = builder
                .spawned_at
                .and_then(|spawned_at| draft.started_at.ticks().checked_sub(spawned_at.ticks()))
                .map(Duration::from_nanos);
            Execution {
                worker: draft.worker,
                started_at: draft.started_at,
                finished_at: draft.finished_at,
                outcome: draft.outcome,
                duration: Duration::from_nanos(draft.duration_nanos),
                queue_time,
                events,
            }
        });
        let events = event_collection(self.storage, task_event_indices.into_iter().collect());
        let poll_durations = polls.iter().map(|poll| poll.duration).collect::<Vec<_>>();
        let queue_time = if builder.kind == TaskKind::Asynchronous
            && let (Some(spawned_at), FirstPoll::Found { worker, at }) = (builder.spawned_at, builder.first_poll)
        {
            at.ticks().checked_sub(spawned_at.ticks()).map(|nanos| QueueTime {
                worker,
                started_at: at,
                duration: Duration::from_nanos(nanos),
            })
        } else {
            None
        };
        let poll_delays = queue_time
            .into_iter()
            .map(|wait| wait.duration)
            .chain(polls.iter().filter_map(|poll| poll.delay))
            .collect();
        let spawn_event = builder.spawn_event_index.and_then(|index| EventId::from_index(index).ok());
        let spawn_stack = builder
            .spawn_event_index
            .and_then(|index| self.storage.events[index].call_site.stack_id());
        Task {
            key: builder.key,
            parent: builder.parent,
            call_site: CallSite::new(spawn_stack, builder.location),
            body_size: builder.body_size,
            workers: builder.workers.into_iter().collect::<Vec<_>>().into_boxed_slice(),
            state: builder.state,
            kind: builder.kind,
            spawn_event,
            summary: TaskSummary {
                events: count(events.len()),
                polls: count(polls.len()),
                execution: execution.is_some(),
                poll_time: duration_summary(poll_durations),
                poll_delay: duration_summary(poll_delays),
            },
            queue_time,
            polls: polls.into_boxed_slice(),
            execution,
            events,
        }
    }

    fn push_diagnostic(&mut self, runtime_id: RuntimeId, task_id: Option<TaskId>, event_index: Option<usize>, kind: DiagnosticKind) {
        self.diagnostics.push(Diagnostic {
            runtime_id,
            task_id,
            event_id: event_index.and_then(|index| EventId::from_index(index).ok()),
            kind,
        });
    }
}

impl WorkerBuilder {
    fn unknown() -> Self {
        Self {
            saw_asynchronous: false,
            saw_blocking: false,
            state: None,
            current_task: None,
            parks: 0,
            unparks: 0,
            open_cycle: None,
            open_busy_period: None,
            busy_periods: Vec::new(),
            busy_period_durations: Vec::new(),
            busy_period_cycles: CountAccumulator::default(),
            cycle_durations: Vec::new(),
            cycle_new_tasks: CountAccumulator::default(),
            cycle_woken_tasks: CountAccumulator::default(),
        }
    }

    fn worker_kind(&self) -> WorkerKind {
        match (self.saw_asynchronous, self.saw_blocking) {
            (true, false) => WorkerKind::Asynchronous,
            (false, true) => WorkerKind::Blocking,
            (false, false) | (true, true) => WorkerKind::Unknown,
        }
    }

    fn close_busy_period(&mut self, finished_at: Option<EventTimestamp>) {
        if let Some(period) = self.open_busy_period.take() {
            let period = period.finish(finished_at);
            if let Some(duration) = period.duration {
                self.busy_period_durations.push(duration);
            }
            self.busy_period_cycles.observe(period.summary.cycles);
            self.busy_periods.push(period);
        }
    }

    fn observe(&mut self, event: EventKind, timestamp: EventTimestamp, payload: RuntimeEvent, kind: Option<&WorkerKind>) {
        match kind {
            Some(WorkerKind::Asynchronous) => self.saw_asynchronous = true,
            Some(WorkerKind::Blocking) => self.saw_blocking = true,
            _ => {}
        }
        match event {
            EventKind::WorkerStarted | EventKind::WorkerUnparked => {
                if event == EventKind::WorkerUnparked {
                    self.unparks = self.unparks.saturating_add(1);
                }
                self.open_cycle = None;
                self.close_busy_period(None);
                self.open_busy_period = Some(BusyPeriodBuilder::started(timestamp));
                self.state = Some(WorkerState::Running);
            }
            EventKind::WorkerParked => {
                self.parks = self.parks.saturating_add(1);
                self.open_cycle = None;
                self.close_busy_period(Some(timestamp));
                self.state = Some(WorkerState::Parked);
            }
            EventKind::WorkerStopped => {
                self.open_cycle = None;
                self.close_busy_period(Some(timestamp));
                self.state = Some(WorkerState::Stopped);
            }
            EventKind::WorkerCycleStarted => {
                self.open_cycle = Some(timestamp);
            }
            EventKind::WorkerCycleFinished => {
                if let Some(started_at) = self.open_cycle.take()
                    && let Some(nanos) = timestamp.ticks().checked_sub(started_at.ticks())
                {
                    let duration = Duration::from_nanos(nanos);
                    let cycle = ExecutorCycle {
                        started_at,
                        finished_at: timestamp,
                        duration,
                        new_tasks: payload.value_0,
                        woken_tasks: payload.value_1,
                    };
                    self.cycle_durations.push(duration);
                    self.cycle_new_tasks.observe(cycle.new_tasks);
                    self.cycle_woken_tasks.observe(cycle.woken_tasks);
                    self.open_busy_period
                        .get_or_insert_with(BusyPeriodBuilder::truncated)
                        .push_cycle(cycle);
                }
            }
            _ => {}
        }
    }
}

impl TaskBuilder {
    fn new(runtime_id: RuntimeId, task_id: TaskId) -> Self {
        Self {
            key: TaskKey::new(runtime_id, task_id),
            parent: None,
            location: None,
            body_size: None,
            workers: BTreeSet::new(),
            state: TaskState::Unknown,
            kind: TaskKind::Unknown,
            spawn_event_index: None,
            spawned_at: None,
            direct_event_indices: BTreeSet::new(),
            polls: Vec::new(),
            execution: None,
            blocking_start: None,
            first_poll: FirstPoll::Unseen,
            ready_at: None,
            last_poll_finish: None,
        }
    }

    fn poll_delay(&mut self, started_at: EventTimestamp, value_0: u64, value_1: u64) -> Option<u64> {
        self.ready_at
            .take()
            .and_then(|wake| {
                started_at
                    .ticks()
                    .checked_sub(wake.max(self.last_poll_finish.unwrap_or(wake)).ticks())
            })
            .or_else(|| (value_1 == 0 && value_0 > 0).then_some(value_0))
    }

    fn set_active_state(&mut self, state: TaskState) {
        if !matches!(self.state, TaskState::Completed | TaskState::Cancelled | TaskState::Panicked) {
            self.state = state;
        }
    }

    fn observe_spawn(&mut self, index: usize, event: &CompactEvent, payload: RuntimeEvent) {
        self.spawn_event_index.get_or_insert(index);
        self.spawned_at.get_or_insert(event.timestamp);
        self.parent = TaskId::from_raw(payload.related_id);
        self.body_size = (payload.value_0 != 0).then_some(payload.value_0);
        if self.state == TaskState::Unknown {
            self.state = TaskState::Queued;
        }
        if event.kind == EventKind::BlockingTaskSpawned {
            self.kind = TaskKind::Blocking;
        }
    }

    fn observe_poll_started(&mut self, event: &CompactEvent, payload: RuntimeEvent) -> Option<u64> {
        self.kind = TaskKind::Asynchronous;
        self.set_active_state(TaskState::Running);
        let delay = self.poll_delay(event.timestamp, payload.value_0, payload.value_1);
        if self.first_poll == FirstPoll::Unseen {
            self.first_poll = if delay.is_none() && payload.value_1 == 1 {
                FirstPoll::Found {
                    worker: event.thread_id,
                    at: event.timestamp,
                }
            } else {
                FirstPoll::Unavailable
            };
        }
        delay
    }

    fn observe(&mut self, index: usize, event: &CompactEvent, payload: RuntimeEvent) -> Option<u64> {
        let kind = event.kind;
        if self.kind == TaskKind::Unknown
            && matches!(
                kind,
                EventKind::TaskSpawned
                    | EventKind::TaskReady
                    | EventKind::TaskCompleted
                    | EventKind::TaskCanceled
                    | EventKind::TaskPanicked
            )
        {
            self.kind = TaskKind::Asynchronous;
        }
        if self.location.is_none()
            && let Some(location) = event.call_site.location()
        {
            self.location = Some(location.clone());
        }
        match kind {
            EventKind::TaskSpawned | EventKind::BlockingTaskSpawned => {
                self.observe_spawn(index, event, payload);
            }
            EventKind::BlockingTaskStarted => {
                if payload.value_1 != 0 {
                    self.body_size = Some(payload.value_1);
                }
                self.set_active_state(TaskState::Running);
                self.kind = TaskKind::Blocking;
                self.blocking_start = Some(BlockingStart {
                    index,
                    thread: event.thread_id,
                    timestamp: event.timestamp,
                });
            }
            EventKind::TaskReady => {
                self.ready_at = Some(event.timestamp);
                self.set_active_state(TaskState::Queued);
            }
            EventKind::TaskPollStarted => return self.observe_poll_started(event, payload),
            EventKind::TaskPollFinished => {
                if self.body_size.is_none() && payload.value_0 != 0 {
                    self.body_size = Some(payload.value_0);
                }
                if self.first_poll == FirstPoll::Unseen {
                    self.first_poll = FirstPoll::Unavailable;
                }
                self.kind = TaskKind::Asynchronous;
                self.last_poll_finish = Some(event.timestamp);
                if let Some(outcome) = poll_outcome(payload.value_1) {
                    self.state = state_from_outcome(outcome);
                } else {
                    self.set_active_state(if self.ready_at.is_some() {
                        TaskState::Queued
                    } else {
                        TaskState::Waiting
                    });
                }
            }
            EventKind::TaskCompleted | EventKind::TaskPanicked | EventKind::BlockingTaskCompleted | EventKind::BlockingTaskPanicked => {
                if matches!(kind, EventKind::BlockingTaskCompleted | EventKind::BlockingTaskPanicked) {
                    self.kind = TaskKind::Blocking;
                }
                self.state = state_from_outcome(outcome_from_kind(kind).expect("terminal kind has outcome"));
            }
            EventKind::TaskCanceled | EventKind::BlockingTaskCanceled => {
                if kind == EventKind::BlockingTaskCanceled {
                    self.kind = TaskKind::Blocking;
                }
                self.state = TaskState::Cancelled;
            }
            _ => {}
        }
        // #[gamma::skip(option.none_to_some, reason = "Only poll-start return values are read. Other lifecycle event indexes are never queried as poll starts.")]
        None
    }
}

impl Worker {
    fn new(runtime_id: RuntimeId, worker_thread: Option<ThreadId>, mut builder: WorkerBuilder, task_groups: Vec<TaskGroup>) -> Self {
        builder.close_busy_period(None);
        let kind = builder.worker_kind();
        let (busy_periods, busy_period_summary, cycles) = if kind == WorkerKind::Blocking {
            (Vec::new(), BusyPeriodSummary::default(), CycleSummary::default())
        } else {
            let cycles = CycleSummary {
                cycles: count(builder.cycle_durations.len()),
                duration: duration_summary(builder.cycle_durations),
                new_tasks: builder.cycle_new_tasks.finish(),
                woken_tasks: builder.cycle_woken_tasks.finish(),
            };
            let busy_period_summary = BusyPeriodSummary {
                periods: count(builder.busy_periods.len()),
                duration: duration_summary(builder.busy_period_durations),
                cycles: builder.busy_period_cycles.finish(),
            };
            (builder.busy_periods, busy_period_summary, cycles)
        };
        let summary = WorkerSummary {
            task_groups: count(task_groups.len()),
            tasks: task_groups.iter().map(|group| group.summary.tasks).sum(),
            polls: task_groups.iter().map(|group| group.summary.polls).sum(),
            executions: task_groups.iter().map(|group| group.summary.executions).sum(),
            parks: builder.parks,
            unparks: builder.unparks,
            poll_time: duration_summary(task_groups.iter().flat_map(|group| group.poll_durations.iter().copied()).collect()),
            poll_delay: duration_summary(task_groups.iter().flat_map(|group| group.poll_delays.iter().copied()).collect()),
            queue_time: duration_summary(task_groups.iter().flat_map(|group| group.queue_times.iter().copied()).collect()),
            execution_time: duration_summary(
                task_groups
                    .iter()
                    .flat_map(|group| group.execution_durations.iter().copied())
                    .collect(),
            ),
            cycles,
            busy_periods: busy_period_summary,
        };
        Self {
            key: WorkerKey::new(runtime_id, worker_thread),
            kind,
            state: builder.state,
            current_task: builder.current_task,
            summary,
            busy_periods: busy_periods.into_boxed_slice(),
            task_groups: task_groups.into_boxed_slice(),
        }
    }
}

impl TaskGroup {
    fn new(kind: TaskKind, location: Option<Location>, tasks: Box<[Arc<Task>]>, worker: Option<ThreadId>) -> Self {
        let local_polls = tasks
            .iter()
            .flat_map(|task| task.polls.iter())
            .filter(|poll| Some(poll.worker) == worker)
            .collect::<Vec<_>>();
        let local_executions = tasks
            .iter()
            .filter_map(|task| task.execution.as_ref())
            .filter(|execution| Some(execution.worker) == worker)
            .collect::<Vec<_>>();
        let poll_durations = local_polls.iter().map(|poll| poll.duration).collect::<Vec<_>>();
        let poll_delays = tasks
            .iter()
            .filter_map(|task| task.queue_time)
            .filter(|wait| Some(wait.worker) == worker)
            .map(|wait| wait.duration)
            .chain(local_polls.iter().filter_map(|poll| poll.delay))
            .collect::<Vec<_>>();
        let queue_times = local_executions
            .iter()
            .filter_map(|execution| execution.queue_time)
            .collect::<Vec<_>>();
        let execution_durations = local_executions.iter().map(|execution| execution.duration).collect::<Vec<_>>();
        let summary = TaskGroupSummary {
            tasks: count(tasks.len()),
            polls: count(local_polls.len()),
            executions: count(local_executions.len()),
            outcomes: task_outcomes(&tasks),
            poll_time: duration_summary(poll_durations.clone()),
            poll_delay: duration_summary(poll_delays.clone()),
            queue_time: duration_summary(queue_times.clone()),
            execution_time: duration_summary(execution_durations.clone()),
        };
        Self {
            kind,
            summary,
            location,
            body_size: tasks.iter().find_map(|task| task.body_size),
            tasks,
            poll_durations: poll_durations.into_boxed_slice(),
            poll_delays: poll_delays.into_boxed_slice(),
            queue_times: queue_times.into_boxed_slice(),
            execution_durations: execution_durations.into_boxed_slice(),
        }
    }
}

fn task_outcomes(tasks: &[Arc<Task>]) -> TaskOutcomeSummary {
    let mut summary = TaskOutcomeSummary::default();
    for task in tasks {
        match task.state {
            TaskState::Queued | TaskState::Running | TaskState::Waiting => {
                summary.active = summary.active.saturating_add(1);
            }
            TaskState::Completed => summary.completed = summary.completed.saturating_add(1),
            TaskState::Cancelled => summary.cancelled = summary.cancelled.saturating_add(1),
            TaskState::Panicked => summary.panicked = summary.panicked.saturating_add(1),
            TaskState::Unknown => {}
        }
    }
    summary
}

#[derive(Clone, Debug, Eq, Ord, PartialEq, PartialOrd)]
enum TaskKindKey {
    Asynchronous,
    Blocking,
    Unknown,
}

impl TaskKindKey {
    fn task_kind(&self) -> TaskKind {
        match self {
            Self::Asynchronous => TaskKind::Asynchronous,
            Self::Blocking => TaskKind::Blocking,
            Self::Unknown => TaskKind::Unknown,
        }
    }
}

impl From<&TaskKind> for TaskKindKey {
    fn from(kind: &TaskKind) -> Self {
        match kind {
            TaskKind::Asynchronous => Self::Asynchronous,
            TaskKind::Blocking => Self::Blocking,
            TaskKind::Unknown => Self::Unknown,
        }
    }
}

fn validate_poll_range(storage: &Storage, indices: &[usize]) -> Option<DiagnosticKind> {
    for pair in indices.windows(2) {
        let previous = &storage.events[pair[0]];
        let current = &storage.events[pair[1]];
        if previous.sequence.get().checked_add(1) != Some(current.sequence.get()) {
            return Some(DiagnosticKind::DiscontinuousPoll);
        }
        if previous.timestamp > current.timestamp {
            return Some(DiagnosticKind::ReversedPollTimestamp);
        }
    }
    None
}

fn validate_execution_range(storage: &Storage, indices: &[usize], duration_nanos: u64) -> Option<DiagnosticKind> {
    for pair in indices.windows(2) {
        let previous = &storage.events[pair[0]];
        let current = &storage.events[pair[1]];
        if previous.sequence.get().checked_add(1) != Some(current.sequence.get()) {
            return Some(DiagnosticKind::DiscontinuousExecution);
        }
        if previous.timestamp > current.timestamp {
            return Some(DiagnosticKind::ReversedExecutionTimestamp);
        }
    }
    // #[gamma::skip(try.propagate_to_unwrap, reason = "Every execution range contains its start and finish events.")]
    let start = &storage.events[*indices.first()?];
    // #[gamma::skip(try.propagate_to_unwrap, reason = "Every execution range contains its start and finish events.")]
    let finish = &storage.events[*indices.last()?];
    if finish.timestamp.ticks().checked_sub(start.timestamp.ticks()) != Some(duration_nanos) {
        return Some(DiagnosticKind::ExecutionDurationMismatch);
    }
    None
}

fn reject_concurrent_polls(candidates: &mut [(TaskKey, PollDraft)]) {
    let mut by_task = BTreeMap::<TaskKey, Vec<usize>>::new();
    for (index, (key, candidate)) in candidates.iter().enumerate() {
        if candidate.rejection.is_none() {
            by_task.entry(key.clone()).or_default().push(index);
        }
    }
    for mut indices in by_task.into_values() {
        indices.sort_by_key(|&index| candidates[index].1.started_at);
        // #[gamma::skip(range.exclusive_to_inclusive, reason = "The inclusive endpoint is indices.len(), which is not a valid candidate index and always panics before producing a verdict.")]
        for left in 0..indices.len() {
            // #[gamma::skip(arith.add_to_mul, literal.int_decrement, reason = "Starting at left only adds a self-comparison on the same thread, which cannot reject a poll.")]
            for right in left + 1..indices.len() {
                let left_index = indices[left];
                let right_index = indices[right];
                if candidates[right_index].1.started_at > candidates[left_index].1.finished_at {
                    // #[gamma::skip(loop.break_to_continue, reason = "Candidates are sorted by start time. Later candidates also cannot overlap this poll.")]
                    break;
                }
                if candidates[left_index].1.thread != candidates[right_index].1.thread {
                    candidates[left_index].1.rejection = Some(DiagnosticKind::ConcurrentPoll);
                    candidates[right_index].1.rejection = Some(DiagnosticKind::ConcurrentPoll);
                }
            }
        }
    }
}

fn event_collection(storage: &Arc<Storage>, mut indices: Vec<usize>) -> EventCollection {
    indices.sort_unstable();
    // #[gamma::skip(iter.remove_dedup, reason = "Poll and execution ranges contain unique indexes, and task indexes come from a BTreeSet.")]
    indices.dedup();
    let retained = count(indices.len());
    EventCollection::new(
        Arc::clone(storage),
        indices,
        EventSummary {
            reported: None,
            retained,
            lost: None,
            selected: retained,
        },
    )
}

fn duration_summary(mut samples: Vec<Duration>) -> DurationSummary {
    if samples.is_empty() {
        // #[gamma::skip(return_value.default, reason = "DurationSummary::default() and Default::default() return the same value.")]
        return DurationSummary::default();
    }
    samples.sort_unstable();
    let total = samples.iter().copied().fold(Duration::ZERO, Duration::saturating_add);
    let count = count(samples.len());
    let middle = samples.len() / 2;
    let median = if samples.len().is_multiple_of(2) {
        let lower = samples[middle - 1];
        let span = samples[middle]
            .checked_sub(lower)
            .expect("sorted samples make the upper middle duration at least the lower middle duration");
        lower
            .checked_add(span / 2)
            .expect("the midpoint cannot exceed the upper middle duration")
    } else {
        samples[middle]
    };
    DurationSummary {
        samples: count,
        total,
        minimum: samples.first().copied(),
        mean: divide_duration(total, count),
        median: Some(median),
        maximum: samples.last().copied(),
    }
}

fn divide_duration(duration: Duration, divisor: u64) -> Option<Duration> {
    if divisor == 0 {
        return None;
    }
    let nanos = duration.as_nanos() / u128::from(divisor);
    // #[gamma::skip(try.propagate_to_unwrap, reason = "Dividing a Duration by a positive value cannot exceed Duration::MAX seconds.")]
    let seconds = u64::try_from(nanos / 1_000_000_000).ok()?;
    let subsecond_nanos = u32::try_from(nanos % 1_000_000_000).expect("a nanosecond remainder is always less than one billion");
    Some(Duration::new(seconds, subsecond_nanos))
}

fn diagnostics_for_runtime(diagnostics: &Diagnostics, runtime_id: RuntimeId) -> Diagnostics {
    let entries = diagnostics
        .entries
        .iter()
        .filter(|diagnostic| diagnostic.runtime_id == runtime_id)
        .cloned()
        .collect::<Vec<_>>();
    Diagnostics {
        skipped_polls: count(entries.iter().filter(|entry| is_poll_diagnostic(&entry.kind)).count()),
        skipped_executions: count(entries.iter().filter(|entry| is_execution_diagnostic(&entry.kind)).count()),
        entries: entries.into_boxed_slice(),
    }
}

fn is_poll_diagnostic(kind: &DiagnosticKind) -> bool {
    matches!(
        kind,
        DiagnosticKind::MissingPollStart
            | DiagnosticKind::MissingPollFinish
            | DiagnosticKind::NestedPoll
            | DiagnosticKind::ConflictingPoll
            | DiagnosticKind::DiscontinuousPoll
            | DiagnosticKind::ReversedPollTimestamp
            | DiagnosticKind::RuntimeEventsDisabled
            | DiagnosticKind::RuntimeEventsSampled
            | DiagnosticKind::ConcurrentPoll
    )
}

fn is_execution_diagnostic(kind: &DiagnosticKind) -> bool {
    matches!(
        kind,
        DiagnosticKind::MissingExecutionStart
            | DiagnosticKind::MissingExecutionFinish
            | DiagnosticKind::ConflictingExecution
            | DiagnosticKind::ExecutionEventsDisabled
            | DiagnosticKind::ExecutionEventsSampled
            | DiagnosticKind::DiscontinuousExecution
            | DiagnosticKind::ReversedExecutionTimestamp
            | DiagnosticKind::ExecutionDurationMismatch
    )
}

fn poll_outcome(value: u64) -> Option<TaskOutcome> {
    match value {
        1 => Some(TaskOutcome::Completed),
        2 => Some(TaskOutcome::Cancelled),
        3 => Some(TaskOutcome::Panicked),
        _ => None,
    }
}

fn adjacent_poll_outcome(finish: &CompactEvent, next: &CompactEvent) -> Option<TaskOutcome> {
    let (EventPayload::Runtime(poll), EventPayload::Runtime(terminal)) = (finish.payload, next.payload) else {
        return None;
    };
    if poll.runtime_id != terminal.runtime_id
        || poll.subject_id != terminal.subject_id
        || finish.sequence.get().checked_add(1) != Some(next.sequence.get())
        || finish.timestamp != next.timestamp
    {
        return None;
    }
    // Dropping a pending task also emits TaskCanceled, independent of its last poll.
    match next.kind {
        EventKind::TaskCompleted => Some(TaskOutcome::Completed),
        EventKind::TaskPanicked => Some(TaskOutcome::Panicked),
        _ => None,
    }
}

fn outcome_from_kind(kind: EventKind) -> Option<TaskOutcome> {
    match kind {
        EventKind::TaskCompleted | EventKind::BlockingTaskCompleted => Some(TaskOutcome::Completed),
        EventKind::TaskCanceled | EventKind::BlockingTaskCanceled => Some(TaskOutcome::Cancelled),
        EventKind::TaskPanicked | EventKind::BlockingTaskPanicked => Some(TaskOutcome::Panicked),
        _ => None,
    }
}

fn state_from_outcome(outcome: TaskOutcome) -> TaskState {
    // #[gamma::skip(collection.reverse_array, reason = "Each distinct outcome matches one tuple, so tuple order cannot change the result.")]
    [
        (TaskOutcome::Completed, TaskState::Completed),
        (TaskOutcome::Cancelled, TaskState::Cancelled),
        (TaskOutcome::Panicked, TaskState::Panicked),
    ]
    .into_iter()
    .find_map(|(candidate, state)| (outcome == candidate).then_some(state))
    .unwrap_or(TaskState::Unknown)
}

fn worker_kind(kind: EventKind, duration_nanos: u64) -> Option<WorkerKind> {
    match kind {
        EventKind::TaskPollStarted | EventKind::TaskPollFinished | EventKind::WorkerCycleStarted | EventKind::WorkerCycleFinished => {
            Some(WorkerKind::Asynchronous)
        }
        EventKind::BlockingTaskStarted | EventKind::BlockingTaskCompleted | EventKind::BlockingTaskPanicked => Some(WorkerKind::Blocking),
        EventKind::BlockingTaskCanceled if duration_nanos != 0 => Some(WorkerKind::Blocking),
        _ => None,
    }
}

fn is_worker_lifecycle(kind: EventKind) -> bool {
    matches!(
        kind,
        EventKind::WorkerStarted | EventKind::WorkerStopped | EventKind::WorkerParked | EventKind::WorkerUnparked
    )
}

fn task_id(kind: EventKind, subject: u64, related: u64) -> Option<TaskId> {
    let raw = match kind {
        EventKind::TaskSpawned
        | EventKind::TaskPollStarted
        | EventKind::TaskPollFinished
        | EventKind::TaskCompleted
        | EventKind::TaskCanceled
        | EventKind::TaskPanicked
        | EventKind::BlockingTaskSpawned
        | EventKind::BlockingTaskStarted
        | EventKind::BlockingTaskCompleted
        | EventKind::BlockingTaskCanceled
        | EventKind::BlockingTaskPanicked
        | EventKind::InstanceRelocated
        | EventKind::TaskReady => subject,
        EventKind::TransferStarted | EventKind::TransferFinished => related,
        _ => return None,
    };
    TaskId::from_raw(raw)
}

fn count(value: usize) -> u64 {
    // #[gamma::skip(expr.decrement, reason = "usize always fits in u64 on supported Rust targets, so the fallback is unreachable.")]
    u64::try_from(value).unwrap_or(u64::MAX)
}

impl std::fmt::Debug for Model {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Model").field("summary", &self.summary).finish_non_exhaustive()
    }
}

impl std::fmt::Debug for Runtime {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Runtime")
            .field("id", &self.id)
            .field("name", &self.name)
            .field("summary", &self.summary)
            .finish_non_exhaustive()
    }
}

impl std::fmt::Debug for Worker {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Worker")
            .field("key", &self.key)
            .field("kind", &self.kind)
            .field("summary", &self.summary)
            .finish_non_exhaustive()
    }
}

impl std::fmt::Debug for TaskGroup {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TaskGroup")
            .field("kind", &self.kind)
            .field("location", &self.location)
            .field("summary", &self.summary)
            .finish_non_exhaustive()
    }
}

impl std::fmt::Debug for Task {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Task")
            .field("key", &self.key)
            .field("state", &self.state)
            .field("kind", &self.kind)
            .field("summary", &self.summary)
            .finish_non_exhaustive()
    }
}

impl std::fmt::Debug for Poll {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Poll")
            .field("id", &self.id)
            .field("worker", &self.worker)
            .field("duration", &self.duration)
            .field("poll_delay", &self.delay)
            .field("events", &self.events.len())
            .finish_non_exhaustive()
    }
}

impl std::fmt::Debug for Execution {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Execution")
            .field("worker", &self.worker)
            .field("duration", &self.duration)
            .field("queue_time", &self.queue_time)
            .field("events", &self.events.len())
            .finish_non_exhaustive()
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::sync::Arc;
    use std::time::Duration;

    use seismograph::recorder::event::{
        Event, EventClock, EventKind, EventPayload, EventSequence, EventTimestamp, Events, NumericEvent, ObjectId,
    };
    use seismograph::recorder::runtime::{RuntimeEvent, RuntimeId, TaskId};
    use seismograph::recorder::thread::ThreadId;
    use seismograph::recorder::{Policies, Policy};
    use seismograph::snapshot::DecodedSnapshot;

    use super::{
        Builder, DiagnosticKind, PollDraft, TaskKey, WorkerBuilder, WorkerKind, divide_duration, outcome_from_kind, poll_outcome,
        reject_concurrent_polls, task_id, worker_kind,
    };

    #[test]
    fn wire_outcomes_and_task_relations_reject_unsupported_values() {
        assert!(poll_outcome(3).is_some());
        assert_eq!(poll_outcome(4), None);
        assert_eq!(outcome_from_kind(EventKind::CacheHit), None);
        assert_eq!(task_id(EventKind::TransferStarted, 9, 7).unwrap().get(), 7);
        assert_eq!(task_id(EventKind::TransferFinished, 9, 8).unwrap().get(), 8);
        assert_eq!(task_id(EventKind::CacheHit, 9, 8), None);
        assert_eq!(worker_kind(EventKind::TaskPollStarted, 0), Some(WorkerKind::Asynchronous));
        assert_eq!(worker_kind(EventKind::BlockingTaskStarted, 0), Some(WorkerKind::Blocking));
        assert_eq!(worker_kind(EventKind::BlockingTaskCanceled, 0), None);
        assert_eq!(worker_kind(EventKind::BlockingTaskCanceled, 1), Some(WorkerKind::Blocking));

        let empty_payload = RuntimeEvent::new(RuntimeId::from_raw(1).unwrap());
        let mut worker = WorkerBuilder::unknown();
        worker.observe(
            EventKind::TaskPollStarted,
            EventTimestamp::from_ticks(1),
            empty_payload,
            Some(&WorkerKind::Asynchronous),
        );
        assert_eq!(worker.worker_kind(), WorkerKind::Asynchronous);
        worker.observe(
            EventKind::TaskPollFinished,
            EventTimestamp::from_ticks(2),
            empty_payload,
            Some(&WorkerKind::Asynchronous),
        );
        assert_eq!(worker.worker_kind(), WorkerKind::Asynchronous);
        worker.observe(
            EventKind::BlockingTaskStarted,
            EventTimestamp::from_ticks(3),
            empty_payload,
            Some(&WorkerKind::Blocking),
        );
        assert_eq!(worker.worker_kind(), WorkerKind::Unknown);
        worker.observe(
            EventKind::BlockingTaskCompleted,
            EventTimestamp::from_ticks(4),
            empty_payload,
            Some(&WorkerKind::Blocking),
        );
        assert_eq!(worker.worker_kind(), WorkerKind::Unknown);
    }

    #[test]
    fn blocking_execution_requires_matching_inferred_start_and_finish_threads() {
        let event = |thread, sequence, kind, value_0| {
            Event::new(
                ThreadId::new(thread),
                EventSequence::new(sequence),
                kind,
                RuntimeEvent::new(RuntimeId::from_raw(1).unwrap()).subject_id(1).value_0(value_0),
            )
            .timestamp(EventTimestamp::from_ticks(sequence * 10))
        };
        let model = |finish_thread| {
            let mut snapshot = DecodedSnapshot::new();
            snapshot.events.clock = EventClock::ProcessMonotonic;
            snapshot.events.recording = Policies::new().runtime_tasks(Policy::enabled());
            snapshot.events.events = vec![
                event(1, 1, EventKind::BlockingTaskStarted, 0),
                event(finish_thread, 2, EventKind::BlockingTaskCompleted, 10),
            ];
            crate::Model::from_snapshot(snapshot).unwrap()
        };

        let conflicting = model(2);
        assert_eq!(
            conflicting.runtime().diagnostics().entries()[0].kind(),
            &DiagnosticKind::ConflictingExecution
        );
        let valid = model(1);
        assert!(valid.runtime().diagnostics().entries().is_empty());
        assert_eq!(
            valid.runtime().runtimes()[0]
                .blocking_workers()
                .next()
                .unwrap()
                .summary()
                .executions,
            1
        );
    }

    #[test]
    fn unrelated_blocking_terminal_does_not_clear_the_current_task() {
        let event = |sequence, kind, task| {
            Event::new(
                ThreadId::new(1),
                EventSequence::new(sequence),
                kind,
                RuntimeEvent::new(RuntimeId::from_raw(1).unwrap()).subject_id(task).value_0(10),
            )
            .timestamp(EventTimestamp::from_ticks(sequence * 10))
        };
        let mut snapshot = DecodedSnapshot::new();
        snapshot.events.clock = EventClock::ProcessMonotonic;
        snapshot.events.recording = Policies::new().runtime_tasks(Policy::enabled());
        snapshot.events.events = vec![
            event(1, EventKind::BlockingTaskStarted, 1),
            event(2, EventKind::BlockingTaskCompleted, 2),
        ];

        let model = crate::Model::from_snapshot(snapshot).unwrap();
        let worker = &model.runtime().runtimes()[0].workers()[0];

        assert_eq!(worker.current_task(), TaskId::from_raw(1));
    }

    #[test]
    fn defensive_runtime_builder_paths_keep_invalid_internal_evidence_out() {
        let ordinary = Event::new(
            ThreadId::new(1),
            EventSequence::new(1),
            EventKind::CacheHit,
            EventPayload::Numeric(NumericEvent::new(ObjectId::new(1))),
        )
        .timestamp(EventTimestamp::from_ticks(1));
        let ordinary_storage = storage(vec![ordinary]);
        let builder = Builder {
            source: None,
            recording: Policies::default(),
            event_indices_by_thread: BTreeMap::new(),
            runtime_event_indices: vec![0],
            observed_events: 1,
        };
        assert!(builder.finish(&ordinary_storage, 1).runtimes().is_empty());

        let runtime = |sequence, kind| {
            Event::new(
                ThreadId::new(1),
                EventSequence::new(sequence),
                kind,
                EventPayload::Runtime(
                    RuntimeEvent::new(RuntimeId::from_raw(1).unwrap())
                        .subject_id(1)
                        .value_0(if kind == EventKind::BlockingTaskCompleted { 10 } else { 0 }),
                ),
            )
            .timestamp(EventTimestamp::from_ticks(sequence * 10))
        };
        let storage = storage(vec![
            runtime(1, EventKind::BlockingTaskStarted),
            runtime(2, EventKind::BlockingTaskCompleted),
        ]);
        let builder = Builder {
            source: None,
            recording: Policies::new().runtime_tasks(Policy::enabled()),
            event_indices_by_thread: BTreeMap::new(),
            runtime_event_indices: vec![0, 1],
            observed_events: 0,
        };
        let model = builder.finish(&storage, 0);
        assert_eq!(model.diagnostics().entries()[0].kind(), &DiagnosticKind::ConflictingExecution);
    }

    #[test]
    fn concurrent_poll_rejection_distinguishes_threads_and_zero_divisors() {
        let key = TaskKey::new(RuntimeId::from_raw(1).unwrap(), TaskId::from_raw(1).unwrap());
        let draft = |thread, started_at, finished_at| PollDraft {
            thread: ThreadId::new(thread),
            start_index: 0,
            finish_index: 1,
            event_indices: vec![0, 1],
            started_at: EventTimestamp::from_ticks(started_at),
            finished_at: EventTimestamp::from_ticks(finished_at),
            duration_nanos: 1,
            poll_delay_nanos: None,
            outcome: None,
            rejection: None,
        };
        let mut same_thread = [(key.clone(), draft(1, 1, 2)), (key.clone(), draft(1, 1, 2))];
        reject_concurrent_polls(&mut same_thread);
        assert!(same_thread.iter().all(|(_, poll)| poll.rejection.is_none()));
        let mut different_threads = [(key.clone(), draft(1, 1, 2)), (key.clone(), draft(2, 1, 2))];
        reject_concurrent_polls(&mut different_threads);
        assert!(
            different_threads
                .iter()
                .all(|(_, poll)| poll.rejection == Some(DiagnosticKind::ConcurrentPoll))
        );
        let mut touching = [(key.clone(), draft(1, 1, 2)), (key, draft(2, 2, 3))];
        reject_concurrent_polls(&mut touching);
        assert!(
            touching
                .iter()
                .all(|(_, poll)| poll.rejection == Some(DiagnosticKind::ConcurrentPoll))
        );
        let key = TaskKey::new(RuntimeId::from_raw(1).unwrap(), TaskId::from_raw(2).unwrap());
        let mut already_rejected = [(key.clone(), draft(1, 1, 3)), (key, draft(2, 2, 4))];
        already_rejected[0].1.rejection = Some(DiagnosticKind::ReversedPollTimestamp);
        reject_concurrent_polls(&mut already_rejected);
        assert_eq!(already_rejected[0].1.rejection, Some(DiagnosticKind::ReversedPollTimestamp));
        assert_eq!(already_rejected[1].1.rejection, None);
        assert_eq!(divide_duration(Duration::from_nanos(10), 0), None);
        assert_eq!(divide_duration(Duration::from_nanos(10), 2), Some(Duration::from_nanos(5)));
        assert_eq!(divide_duration(Duration::new(2, 1), 2), Some(Duration::new(1, 0)));
        assert_eq!(divide_duration(Duration::MAX, 1), Some(Duration::MAX));
    }

    fn storage(events: Vec<Event>) -> Arc<crate::capture::Storage> {
        let model = crate::Model::from_snapshot({
            let mut value = DecodedSnapshot::new();
            value.events = {
                let mut value = Events::new();
                value.events = events;
                value
            };
            value
        })
        .unwrap();
        Arc::clone(&model.capture().events().storage)
    }
}
