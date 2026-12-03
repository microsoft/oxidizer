// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Eager runtime, worker, task-group, task, poll, and execution models.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::slice;
use std::sync::Arc;
use std::time::Duration;

use seismograph::recorder::Policies;
use seismograph::recorder::event::{BacktraceCapture, EventKind, EventPayload, EventSequence, EventTimestamp};
use seismograph::recorder::runtime::{RuntimeEvent, RuntimeId, TaskId, TypeDescriptorId, WorkerId};
use seismograph::recorder::thread::ThreadId;
use seismograph_runtime::snapshot::{RuntimeState, Snapshot, WorkerState};
use seismograph_runtime::{TaskOutcome, WorkerRole};

use crate::build::{EventObservation, EventObserver};
use crate::capture::{CompactEvent, Storage};
use crate::{EventCollection, EventId, EventSummary, StackId};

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
    worker_id: Option<WorkerId>,
}

impl WorkerKey {
    fn new(runtime_id: RuntimeId, worker_id: Option<WorkerId>) -> Self {
        Self { runtime_id, worker_id }
    }

    /// Returns the runtime identity.
    #[must_use]
    pub fn runtime_id(&self) -> RuntimeId {
        self.runtime_id
    }

    /// Returns the worker identity, or `None` for unassigned work.
    #[must_use]
    pub fn worker_id(&self) -> Option<WorkerId> {
        self.worker_id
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
    /// Arithmetic mean, when at least one sample exists.
    pub mean: Option<Duration>,
    /// Median retained sample, when at least one sample exists.
    pub median: Option<Duration>,
    /// Maximum retained sample, when at least one sample exists.
    pub maximum: Option<Duration>,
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
    /// Initial queue waits and later scheduling delays on this worker.
    pub scheduling_time: DurationSummary,
    /// Blocking queue delays local to this worker.
    pub queue_time: DurationSummary,
    /// Blocking execution durations local to this worker.
    pub execution_time: DurationSummary,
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
    /// Initial queue waits and later scheduling delays in this worker group.
    pub scheduling_time: DurationSummary,
    /// Blocking queue delays local to this worker group.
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
    /// Initial queue waits and later scheduling delays across all workers.
    pub scheduling_time: DurationSummary,
    /// Legacy wake-latency samples that are not pure queue intervals.
    pub wake_time: DurationSummary,
}

/// Time an asynchronous task spent in the queue before its first activation.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub struct InitialQueueWait {
    /// Worker that activated the task, if recorded.
    pub worker: Option<WorkerId>,
    /// Time when the worker activated the task.
    pub activated_at: EventTimestamp,
    /// Time from enqueue to activation.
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
    /// The producer duration does not match retained boundary timestamps.
    PollDurationMismatch,
    /// Runtime-task events were disabled for the capture.
    RuntimeEventsDisabled,
    /// Runtime-task events were sampled, so complete attribution is not possible.
    RuntimeEventsSampled,
    /// The same task has overlapping polls on different recorder threads.
    ConcurrentPoll,
    /// A blocking finish has no retained materialization boundary.
    MissingExecutionStart,
    /// A blocking materialization boundary has no retained finish.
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
    configured_workers: Option<u32>,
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
    role: Option<WorkerRole>,
    state: Option<WorkerState>,
    processor_index: Option<u32>,
    thread_id: Option<ThreadId>,
    current_task: Option<TaskId>,
    summary: WorkerSummary,
    task_groups: Box<[TaskGroup]>,
}

/// Tasks that share one worker-local descriptor and task category.
pub struct TaskGroup {
    kind: TaskKind,
    type_descriptor: Option<TypeDescriptorId>,
    summary: TaskGroupSummary,
    location: Option<TaskLocation>,
    body_size: Option<u64>,
    tasks: Box<[Arc<Task>]>,
    poll_durations: Box<[Duration]>,
    scheduling_delays: Box<[Duration]>,
    queue_delays: Box<[Duration]>,
    execution_durations: Box<[Duration]>,
}

/// One canonical task shared by every associated worker group.
pub struct Task {
    key: TaskKey,
    parent: Option<TaskId>,
    type_descriptor: Option<TypeDescriptorId>,
    location: Option<TaskLocation>,
    body_size: Option<u64>,
    origin_worker: Option<WorkerId>,
    workers: Box<[WorkerId]>,
    state: TaskState,
    kind: TaskKind,
    spawn_event: Option<EventId>,
    spawn_stack: Option<StackId>,
    summary: TaskSummary,
    initial_queue_wait: Option<InitialQueueWait>,
    polls: Box<[Poll]>,
    execution: Option<Execution>,
    events: EventCollection,
    wake_durations: Box<[Duration]>,
}

/// Source location registered for one task descriptor.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TaskLocation {
    file: Box<str>,
    line: u32,
    column: u32,
}

impl TaskLocation {
    /// Returns the source file.
    #[must_use]
    pub fn file(&self) -> &str {
        &self.file
    }

    /// Returns the one-based line.
    #[must_use]
    pub fn line(&self) -> u32 {
        self.line
    }

    /// Returns the one-based column.
    #[must_use]
    pub fn column(&self) -> u32 {
        self.column
    }
}

/// One complete, unambiguous asynchronous poll.
pub struct Poll {
    id: PollId,
    worker: Option<WorkerId>,
    started_at: EventTimestamp,
    finished_at: EventTimestamp,
    outcome: Option<TaskOutcome>,
    duration: Duration,
    scheduling_delay: Option<Duration>,
    events: EventCollection,
}

/// One complete, unambiguous blocking execution.
pub struct Execution {
    worker: WorkerId,
    started_at: EventTimestamp,
    finished_at: EventTimestamp,
    outcome: TaskOutcome,
    duration: Duration,
    queue_delay: Duration,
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

    /// Returns the configured asynchronous worker count, including known zero.
    #[must_use]
    pub fn configured_workers(&self) -> Option<u32> {
        self.configured_workers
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

    /// Iterates workers whose role is unavailable.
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

    /// Returns the producer worker role, when retained.
    #[must_use]
    pub fn role(&self) -> Option<WorkerRole> {
        self.role
    }

    /// Returns the authoritative worker state, when known.
    #[must_use]
    pub fn state(&self) -> Option<WorkerState> {
        self.state
    }

    /// Returns the configured processor, when retained.
    #[must_use]
    pub fn processor_index(&self) -> Option<u32> {
        self.processor_index
    }

    /// Returns the recorder thread, when retained.
    #[must_use]
    pub fn thread_id(&self) -> Option<ThreadId> {
        self.thread_id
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

    /// Returns worker-local task groups.
    #[must_use]
    pub fn task_groups(&self) -> &[TaskGroup] {
        &self.task_groups
    }
}

impl TaskGroup {
    /// Returns the task category.
    #[must_use]
    pub fn kind(&self) -> &TaskKind {
        &self.kind
    }

    /// Returns the shared type descriptor, when known.
    #[must_use]
    pub fn type_descriptor(&self) -> Option<TypeDescriptorId> {
        self.type_descriptor
    }

    /// Returns worker-local statistics.
    #[must_use]
    pub fn summary(&self) -> &TaskGroupSummary {
        &self.summary
    }

    /// Returns the shared source location for this descriptor, when retained.
    #[must_use]
    pub fn location(&self) -> Option<&TaskLocation> {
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

    /// Returns initial queue waits and later scheduling delays on this worker.
    #[must_use]
    pub fn scheduling_delays(&self) -> &[Duration] {
        &self.scheduling_delays
    }

    /// Returns complete local blocking queue-delay samples.
    #[must_use]
    pub fn queue_delays(&self) -> &[Duration] {
        &self.queue_delays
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

    /// Returns the type descriptor, when retained.
    #[must_use]
    pub fn type_descriptor(&self) -> Option<TypeDescriptorId> {
        self.type_descriptor
    }

    /// Returns the registered spawn location, when retained.
    #[must_use]
    pub fn location(&self) -> Option<&TaskLocation> {
        self.location.as_ref()
    }

    /// Returns the concrete body size, including known zero.
    #[must_use]
    pub fn body_size(&self) -> Option<u64> {
        self.body_size
    }

    /// Returns the worker that submitted the task, when retained.
    #[must_use]
    pub fn origin_worker(&self) -> Option<WorkerId> {
        self.origin_worker
    }

    /// Returns workers that executed or reported this task.
    #[must_use]
    pub fn workers(&self) -> &[WorkerId] {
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

    /// Returns the first retained spawn or enqueue event.
    #[must_use]
    pub fn spawn_event(&self) -> Option<EventId> {
        self.spawn_event.clone()
    }

    /// Returns the interned spawn stack, when retained.
    #[must_use]
    pub fn spawn_stack(&self) -> Option<StackId> {
        self.spawn_stack.clone()
    }

    /// Returns task-wide statistics.
    #[must_use]
    pub fn summary(&self) -> &TaskSummary {
        &self.summary
    }

    /// Returns the initial queue wait if the capture contains the task's activation.
    ///
    /// This sample contributes to the task's scheduling time, but not to a poll's delay.
    #[must_use]
    pub fn initial_queue_wait(&self) -> Option<InitialQueueWait> {
        self.initial_queue_wait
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

    /// Returns legacy wake-latency samples that are not pure queue intervals.
    #[must_use]
    pub fn wake_durations(&self) -> &[Duration] {
        &self.wake_durations
    }
}

impl Poll {
    /// Returns the poll identity.
    #[must_use]
    pub fn id(&self) -> &PollId {
        &self.id
    }

    /// Returns the execution worker, or `None` for a retained unassigned poll.
    #[must_use]
    pub fn worker(&self) -> Option<WorkerId> {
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

    /// Returns the producer-reported poll duration.
    #[must_use]
    pub fn duration(&self) -> Duration {
        self.duration
    }

    /// Returns the scheduling delay after a wake or the delay recorded at poll start.
    ///
    /// When a wake overlaps the preceding poll, the wait starts when that poll finishes.
    /// Returns `None` when neither source establishes a delay.
    #[must_use]
    pub fn scheduling_delay(&self) -> Option<Duration> {
        self.scheduling_delay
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
    pub fn worker(&self) -> WorkerId {
        self.worker
    }

    /// Returns the retained materialization timestamp.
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

    /// Returns the producer-reported queue delay.
    #[must_use]
    pub fn queue_delay(&self) -> Duration {
        self.queue_delay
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
    locations: BTreeMap<(Option<RuntimeId>, TypeDescriptorId), TaskLocation>,
    scheduling_by_start: HashMap<usize, u64>,
    diagnostics: Vec<Diagnostic>,
    skipped_polls: u64,
    skipped_executions: u64,
}

struct RuntimeBuilder {
    id: RuntimeId,
    name: String,
    configured_workers: Option<u32>,
    lifecycle_backtraces: Option<BacktraceCapture>,
    state: RuntimeState,
    created_at: Option<EventTimestamp>,
    retired_at: Option<EventTimestamp>,
    state_from_source: bool,
    workers: BTreeMap<Option<WorkerId>, WorkerBuilder>,
    tasks: BTreeMap<TaskId, TaskBuilder>,
}

struct WorkerBuilder {
    role: Option<WorkerRole>,
    state: Option<WorkerState>,
    processor_index: Option<u32>,
    thread_id: Option<ThreadId>,
    current_task: Option<TaskId>,
    state_from_source: bool,
    parks: u64,
    unparks: u64,
}

struct TaskBuilder {
    key: TaskKey,
    parent: Option<TaskId>,
    type_descriptor: Option<TypeDescriptorId>,
    body_size: Option<u64>,
    origin_worker: Option<WorkerId>,
    workers: BTreeSet<WorkerId>,
    state: TaskState,
    kind: TaskKind,
    spawn_event_index: Option<usize>,
    direct_event_indices: BTreeSet<usize>,
    polls: Vec<PollDraft>,
    execution: Option<ExecutionDraft>,
    blocking_start: Option<BlockingStart>,
    initial_queue_wait: Option<InitialQueueWait>,
    ready_at: Option<EventTimestamp>,
    last_poll_finish: Option<EventTimestamp>,
    wake_durations: Vec<Duration>,
}

struct BlockingStart {
    index: usize,
    worker: WorkerId,
    thread: ThreadId,
    timestamp: EventTimestamp,
    queue_duration_nanos: u64,
}

struct PollDraft {
    thread: ThreadId,
    worker: Option<WorkerId>,
    start_index: usize,
    finish_index: usize,
    event_indices: Vec<usize>,
    started_at: EventTimestamp,
    finished_at: EventTimestamp,
    duration_nanos: u64,
    scheduling_delay_nanos: Option<u64>,
    outcome: Option<TaskOutcome>,
    rejection: Option<DiagnosticKind>,
}

struct ExecutionDraft {
    worker: WorkerId,
    event_indices: Vec<usize>,
    started_at: EventTimestamp,
    finished_at: EventTimestamp,
    queue_duration_nanos: u64,
    duration_nanos: u64,
    outcome: TaskOutcome,
}

struct OpenPoll {
    key: TaskKey,
    worker: Option<WorkerId>,
    position: usize,
    index: usize,
    nested: bool,
}

impl<'a> Finalizer<'a> {
    fn new(builder: Builder, storage: &'a Arc<Storage>) -> Self {
        let mut runtimes = BTreeMap::new();
        let mut locations = BTreeMap::new();
        if let Some(source) = builder.source {
            for location in source.task_locations {
                locations.insert((None, location.type_descriptor), task_location(location));
            }
            for runtime in source.runtimes {
                let mut workers = BTreeMap::new();
                for worker in runtime.workers {
                    workers.insert(
                        Some(worker.id),
                        WorkerBuilder {
                            role: Some(worker.role),
                            state: Some(worker.state),
                            processor_index: worker.processor_index,
                            thread_id: worker.thread_id,
                            current_task: None,
                            state_from_source: true,
                            parks: 0,
                            unparks: 0,
                        },
                    );
                }
                for location in runtime.task_locations {
                    locations.insert((Some(runtime.id), location.type_descriptor), task_location(location));
                }
                runtimes.insert(
                    runtime.id,
                    RuntimeBuilder {
                        id: runtime.id,
                        name: runtime.name,
                        configured_workers: Some(runtime.configured_workers),
                        lifecycle_backtraces: Some(runtime.lifecycle_backtraces),
                        state: runtime.state,
                        created_at: Some(runtime.created_at),
                        retired_at: runtime.retired_at,
                        state_from_source: true,
                        workers,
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
            locations,
            scheduling_by_start: HashMap::new(),
            diagnostics: Vec::new(),
            skipped_polls: 0,
            skipped_executions: 0,
        }
    }

    fn finish(mut self) -> Model {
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
            configured_workers: None,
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
                    runtime.configured_workers = u32::try_from(payload.value_0).ok();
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
        let worker_id = payload.worker_id.filter(|_| event.kind != EventKind::TaskReady);
        if let Some(worker_id) = worker_id {
            let worker = runtime.workers.entry(Some(worker_id)).or_insert_with(WorkerBuilder::unknown);
            worker.observe(event.kind, event.thread_id, payload.value_0, payload.value_1);
        }
        let Some(task_id) = task_id(event.kind, payload.subject_id, payload.related_id) else {
            return;
        };
        let worker_role = worker_id.and_then(|worker_id| runtime.workers.get(&Some(worker_id)).and_then(|worker| worker.role));
        let task = runtime
            .tasks
            .entry(task_id)
            .or_insert_with(|| TaskBuilder::new(payload.runtime_id, task_id));
        task.direct_event_indices.insert(index);
        if let Some(worker_id) = worker_id.filter(|_| {
            !matches!(
                event.kind,
                EventKind::TaskSpawned
                    | EventKind::TaskEnqueued
                    | EventKind::BlockingTaskSpawned
                    | EventKind::BlockingTaskEnqueued
                    | EventKind::TaskReady
            )
        }) {
            task.workers.insert(worker_id);
        }
        let scheduling_delay = task.observe(index, event, payload, worker_role);
        if let Some(worker_id) = worker_id {
            let worker = runtime
                .workers
                .get_mut(&Some(worker_id))
                .expect("the event worker was inserted before task state was updated");
            match event.kind {
                EventKind::TaskPollStarted | EventKind::TaskMaterialized | EventKind::BlockingTaskStarted => {
                    worker.current_task = Some(task_id);
                }
                EventKind::TaskPollFinished
                | EventKind::TaskCompleted
                | EventKind::TaskCanceled
                | EventKind::TaskPanicked
                | EventKind::BlockingTaskCompleted
                | EventKind::BlockingTaskCanceled
                | EventKind::BlockingTaskPanicked
                    if worker.current_task == Some(task_id) =>
                {
                    worker.current_task = None;
                }
                _ => {}
            }
        }
        if let Some(delay) = scheduling_delay {
            self.scheduling_by_start.insert(index, delay);
        }
        if matches!(
            event.kind,
            EventKind::BlockingTaskCompleted | EventKind::BlockingTaskCanceled | EventKind::BlockingTaskPanicked
        ) || (matches!(
            event.kind,
            EventKind::TaskCompleted | EventKind::TaskCanceled | EventKind::TaskPanicked
        ) && worker_role == Some(WorkerRole::Blocking))
        {
            self.finish_execution(payload.runtime_id, task_id, index, worker_id, payload.value_0);
        }
    }

    fn finish_execution(
        &mut self,
        runtime_id: RuntimeId,
        task_id: TaskId,
        finish_index: usize,
        worker_id: Option<WorkerId>,
        duration_nanos: u64,
    ) {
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
        // #[gamma::skip(logical.or_remove_right, reason = "A finish on another thread is also absent from the start thread's continuous range and is rejected below.")]
        } else if worker_id != Some(start.worker) || event.thread_id != start.thread {
            Some(DiagnosticKind::ConflictingExecution)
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
            worker: start.worker,
            event_indices: event_indices.expect("checked above"),
            started_at: start.timestamp,
            finished_at: event.timestamp,
            queue_duration_nanos: start.queue_duration_nanos,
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
        for (thread_id, mut indices) in threads {
            indices.sort_by_key(|&index| (self.storage.events[index].sequence, index));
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
                            worker: payload.worker_id,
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
                        } else if start.worker != payload.worker_id {
                            rejection = Some(DiagnosticKind::ConflictingPoll);
                        } else if let Some(kind) = validate_poll_range(self.storage, &event_indices, payload.value_0) {
                            rejection = Some(kind);
                        }
                        candidates.push((
                            key,
                            PollDraft {
                                thread: thread_id,
                                worker: payload.worker_id,
                                start_index: start.index,
                                finish_index: index,
                                event_indices,
                                started_at: self.storage.events[start.index].timestamp,
                                finished_at: event.timestamp,
                                duration_nanos: payload.value_0,
                                scheduling_delay_nanos: self.scheduling_by_start.get(&start.index).copied(),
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
        let mut indices = self.event_indices_by_thread.get(&thread)?.clone();
        indices.sort_by_key(|&index| (self.storage.events[index].sequence, index));
        // #[gamma::skip(try.propagate_to_unwrap, reason = "The start index came from this thread's event index and remains present in its cloned list.")]
        let start = indices.iter().position(|&index| index == start)?;
        // #[gamma::skip(try.propagate_to_unwrap, reason = "The finish index came from this thread's event index and remains present in its cloned list.")]
        let finish = indices.iter().position(|&index| index == finish)?;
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
        let mut grouped = BTreeMap::<(Option<WorkerId>, TaskKindKey, Option<TypeDescriptorId>), Vec<Arc<Task>>>::new();
        for task in &tasks {
            let unassigned = task.workers.is_empty() || task.initial_queue_wait.is_some_and(|wait| wait.worker.is_none());
            let worker_ids = task.workers.iter().copied().map(Some).chain(unassigned.then_some(None));
            for worker_id in worker_ids {
                worker_builders.entry(worker_id).or_insert_with(WorkerBuilder::unknown);
                grouped
                    .entry((worker_id, TaskKindKey::from(&task.kind), task.type_descriptor))
                    .or_default()
                    .push(Arc::clone(task));
            }
        }
        let mut workers = Vec::with_capacity(worker_builders.len());
        for (worker_id, worker_builder) in worker_builders {
            let mut groups = Vec::new();
            for ((group_worker, kind, descriptor), group_tasks) in &grouped {
                if *group_worker == worker_id {
                    groups.push(TaskGroup::new(
                        kind.task_kind(),
                        *descriptor,
                        group_tasks.clone().into_boxed_slice(),
                        worker_id,
                    ));
                }
            }
            // #[gamma::skip(iter.remove_sort, reason = "The grouped BTreeMap already yields each worker's groups in this key order.")]
            groups.sort_by_key(|group| (TaskKindKey::from(&group.kind), group.type_descriptor));
            workers.push(Worker::new(runtime_id, worker_id, &worker_builder, groups));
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
            configured_workers: builder.configured_workers,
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
        let location = builder.type_descriptor.and_then(|descriptor| {
            self.locations
                .get(&(Some(builder.key.runtime_id), descriptor))
                .or_else(|| self.locations.get(&(None, descriptor)))
                .cloned()
        });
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
                worker: draft.worker,
                started_at: draft.started_at,
                finished_at: draft.finished_at,
                outcome: draft.outcome,
                duration: Duration::from_nanos(draft.duration_nanos),
                scheduling_delay: draft.scheduling_delay_nanos.map(Duration::from_nanos),
                events,
            });
        }
        polls.sort_by_key(|poll| (poll.started_at, poll.id.thread_id, poll.id.start_sequence));
        let execution = builder.execution.map(|draft| {
            task_event_indices.extend(draft.event_indices.iter().copied());
            let events = event_collection(self.storage, draft.event_indices);
            Execution {
                worker: draft.worker,
                started_at: draft.started_at,
                finished_at: draft.finished_at,
                outcome: draft.outcome,
                duration: Duration::from_nanos(draft.duration_nanos),
                queue_delay: Duration::from_nanos(draft.queue_duration_nanos),
                events,
            }
        });
        let events = event_collection(self.storage, task_event_indices.into_iter().collect());
        let poll_durations = polls.iter().map(|poll| poll.duration).collect::<Vec<_>>();
        let initial_queue_wait = builder.initial_queue_wait.filter(|_| builder.kind == TaskKind::Asynchronous);
        let scheduling = initial_queue_wait
            .into_iter()
            .map(|wait| wait.duration)
            .chain(polls.iter().filter_map(|poll| poll.scheduling_delay))
            .collect();
        let spawn_event = builder.spawn_event_index.and_then(|index| EventId::from_index(index).ok());
        let spawn_stack = builder.spawn_event_index.and_then(|index| self.storage.events[index].stack.clone());
        Task {
            key: builder.key,
            parent: builder.parent,
            type_descriptor: builder.type_descriptor,
            location,
            body_size: builder.body_size,
            origin_worker: builder.origin_worker,
            workers: builder.workers.into_iter().collect::<Vec<_>>().into_boxed_slice(),
            state: builder.state,
            kind: builder.kind,
            spawn_event,
            spawn_stack,
            summary: TaskSummary {
                events: count(events.len()),
                polls: count(polls.len()),
                execution: execution.is_some(),
                poll_time: duration_summary(poll_durations),
                scheduling_time: duration_summary(scheduling),
                wake_time: duration_summary(builder.wake_durations.clone()),
            },
            initial_queue_wait,
            polls: polls.into_boxed_slice(),
            execution,
            events,
            wake_durations: builder.wake_durations.into_boxed_slice(),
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
            role: None,
            state: None,
            processor_index: None,
            thread_id: None,
            current_task: None,
            state_from_source: false,
            parks: 0,
            unparks: 0,
        }
    }

    fn observe(&mut self, kind: EventKind, thread_id: ThreadId, value_0: u64, value_1: u64) {
        if self.thread_id.is_none()
            && matches!(
                kind,
                EventKind::WorkerStarted
                    | EventKind::WorkerParked
                    | EventKind::WorkerUnparked
                    | EventKind::WorkerStopped
                    | EventKind::TaskMaterialized
                    | EventKind::TaskPollStarted
                    | EventKind::TaskPollFinished
            )
        {
            self.thread_id = Some(thread_id);
        }
        match kind {
            EventKind::WorkerStarted => {
                self.role = u8::try_from(value_0).ok().and_then(WorkerRole::from_wire_value).or(self.role);
                self.processor_index = u32::try_from(value_1)
                    .ok()
                    .filter(|value| *value != u32::MAX)
                    .or(self.processor_index);
                self.state = self
                    .state_from_source
                    .then_some(self.state)
                    .flatten()
                    .or(Some(WorkerState::Running));
            }
            EventKind::WorkerParked => {
                self.parks = self.parks.saturating_add(1);
                self.state = self.state_from_source.then_some(self.state).flatten().or(Some(WorkerState::Parked));
            }
            EventKind::WorkerUnparked => {
                self.unparks = self.unparks.saturating_add(1);
                if !self.state_from_source {
                    self.state = Some(WorkerState::Running);
                }
            }
            EventKind::WorkerStopped if !self.state_from_source => self.state = Some(WorkerState::Stopped),
            _ => {}
        }
    }
}

impl TaskBuilder {
    fn new(runtime_id: RuntimeId, task_id: TaskId) -> Self {
        Self {
            key: TaskKey::new(runtime_id, task_id),
            parent: None,
            type_descriptor: None,
            body_size: None,
            origin_worker: None,
            workers: BTreeSet::new(),
            state: TaskState::Unknown,
            kind: TaskKind::Unknown,
            spawn_event_index: None,
            direct_event_indices: BTreeSet::new(),
            polls: Vec::new(),
            execution: None,
            blocking_start: None,
            initial_queue_wait: None,
            ready_at: None,
            last_poll_finish: None,
            wake_durations: Vec::new(),
        }
    }

    fn poll_delay(&mut self, started_at: EventTimestamp, descriptor: Option<TypeDescriptorId>, value_0: u64, value_1: u64) -> Option<u64> {
        let delay = self
            .ready_at
            .take()
            .and_then(|wake| {
                started_at
                    .ticks()
                    .checked_sub(wake.max(self.last_poll_finish.unwrap_or(wake)).ticks())
            })
            .or_else(|| match value_1 {
                0 if descriptor.is_some() && value_0 > 0 => Some(value_0),
                2 => Some(value_0), // Legacy marker for a measured queue interval, including zero.
                _ => None,
            });
        if delay.is_none() && value_1 == 1 {
            self.wake_durations.push(Duration::from_nanos(value_0));
        }
        delay
    }

    fn set_active_state(&mut self, state: TaskState) {
        if !matches!(self.state, TaskState::Completed | TaskState::Cancelled | TaskState::Panicked) {
            self.state = state;
        }
    }

    fn observe(&mut self, index: usize, event: &CompactEvent, payload: RuntimeEvent, worker_role: Option<WorkerRole>) -> Option<u64> {
        let kind = event.kind;
        let RuntimeEvent {
            type_id: type_descriptor,
            worker_id: worker,
            related_id: related,
            value_0,
            value_1,
            ..
        } = payload;
        let legacy_layout = type_descriptor.is_none();
        if !legacy_layout
            && self.kind == TaskKind::Unknown
            && matches!(
                kind,
                EventKind::TaskSpawned
                    | EventKind::TaskEnqueued
                    | EventKind::TaskReady
                    | EventKind::TaskMaterialized
                    | EventKind::TaskCompleted
                    | EventKind::TaskCanceled
                    | EventKind::TaskPanicked
            )
        {
            self.kind = TaskKind::Asynchronous;
        }
        if self.type_descriptor.is_none() {
            self.type_descriptor = type_descriptor.or_else(|| match kind {
                EventKind::TaskSpawned | EventKind::TaskEnqueued => TypeDescriptorId::from_raw(value_0),
                EventKind::TaskMaterialized
                | EventKind::TaskReady
                | EventKind::TaskPollStarted
                | EventKind::TaskPollFinished
                | EventKind::TaskCompleted
                | EventKind::TaskCanceled
                | EventKind::TaskPanicked => TypeDescriptorId::from_raw(related),
                _ => None,
            });
        }
        match kind {
            EventKind::TaskSpawned | EventKind::TaskEnqueued | EventKind::BlockingTaskSpawned | EventKind::BlockingTaskEnqueued => {
                self.spawn_event_index.get_or_insert(index);
                if legacy_layout && matches!(kind, EventKind::TaskSpawned | EventKind::TaskEnqueued) {
                    self.parent = TaskId::from_raw(related);
                    if kind == EventKind::TaskSpawned {
                        self.body_size = value_1.checked_sub(1);
                    }
                // #[gamma::skip(cond.always_true, reason = "Enqueue payloads normalize their parent and body fields to zero, so treating them as spawned preserves None for both fields.")]
                } else if matches!(kind, EventKind::TaskSpawned | EventKind::BlockingTaskSpawned) {
                    self.parent = TaskId::from_raw(related);
                    self.body_size = (value_0 != 0).then_some(value_0);
                }
                self.origin_worker = worker;
                self.set_active_state(TaskState::Queued);
                if matches!(kind, EventKind::BlockingTaskSpawned | EventKind::BlockingTaskEnqueued) {
                    self.kind = TaskKind::Blocking;
                }
            }
            EventKind::TaskMaterialized | EventKind::BlockingTaskStarted => {
                self.materialized(index, event, payload, worker_role);
            }
            EventKind::TaskReady => {
                self.ready_at = Some(event.timestamp);
                self.set_active_state(TaskState::Queued);
            }
            EventKind::TaskPollStarted => {
                self.kind = TaskKind::Asynchronous;
                self.set_active_state(TaskState::Running);
                return self.poll_delay(event.timestamp, type_descriptor, value_0, value_1);
            }
            EventKind::TaskPollFinished => {
                self.kind = TaskKind::Asynchronous;
                self.last_poll_finish = Some(event.timestamp);
                if let Some(outcome) = poll_outcome(value_1) {
                    self.state = state_from_outcome(&outcome);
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
                self.state = state_from_outcome(&outcome_from_kind(kind).expect("terminal kind has outcome"));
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

    fn materialized(&mut self, index: usize, event: &CompactEvent, payload: RuntimeEvent, worker_role: Option<WorkerRole>) {
        self.body_size = if payload.type_id.is_none() && event.kind == EventKind::TaskMaterialized {
            payload.value_1.checked_sub(1)
        } else {
            (payload.value_1 != 0).then_some(payload.value_1)
        };
        self.set_active_state(TaskState::Running);
        if event.kind == EventKind::BlockingTaskStarted || worker_role == Some(WorkerRole::Blocking) {
            self.kind = TaskKind::Blocking;
            self.blocking_start = payload
                .worker_id
                .map(|worker| BlockingStart {
                    index,
                    worker,
                    thread: event.thread_id,
                    timestamp: event.timestamp,
                    queue_duration_nanos: payload.value_0,
                })
                .or_else(|| self.blocking_start.take());
        } else {
            self.initial_queue_wait.get_or_insert_with(|| InitialQueueWait {
                worker: payload.worker_id,
                activated_at: event.timestamp,
                duration: Duration::from_nanos(payload.value_0),
            });
            if matches!(worker_role, Some(WorkerRole::Core | WorkerRole::Io)) && self.kind == TaskKind::Unknown {
                self.kind = TaskKind::Asynchronous;
            }
        }
    }
}

impl Worker {
    fn new(runtime_id: RuntimeId, worker_id: Option<WorkerId>, builder: &WorkerBuilder, task_groups: Vec<TaskGroup>) -> Self {
        let kind = match builder.role {
            Some(WorkerRole::Blocking) => WorkerKind::Blocking,
            Some(WorkerRole::Core | WorkerRole::Io) => WorkerKind::Asynchronous,
            Some(_) | None => WorkerKind::Unknown,
        };
        let summary = WorkerSummary {
            task_groups: count(task_groups.len()),
            tasks: task_groups.iter().map(|group| group.summary.tasks).sum(),
            polls: task_groups.iter().map(|group| group.summary.polls).sum(),
            executions: task_groups.iter().map(|group| group.summary.executions).sum(),
            parks: builder.parks,
            unparks: builder.unparks,
            poll_time: duration_summary(task_groups.iter().flat_map(|group| group.poll_durations.iter().copied()).collect()),
            scheduling_time: duration_summary(
                task_groups
                    .iter()
                    .flat_map(|group| group.scheduling_delays.iter().copied())
                    .collect(),
            ),
            queue_time: duration_summary(task_groups.iter().flat_map(|group| group.queue_delays.iter().copied()).collect()),
            execution_time: duration_summary(
                task_groups
                    .iter()
                    .flat_map(|group| group.execution_durations.iter().copied())
                    .collect(),
            ),
        };
        Self {
            key: WorkerKey::new(runtime_id, worker_id),
            kind,
            role: builder.role,
            state: builder.state,
            processor_index: builder.processor_index,
            thread_id: builder.thread_id,
            current_task: builder.current_task,
            summary,
            task_groups: task_groups.into_boxed_slice(),
        }
    }
}

impl TaskGroup {
    fn new(kind: TaskKind, type_descriptor: Option<TypeDescriptorId>, tasks: Box<[Arc<Task>]>, worker: Option<WorkerId>) -> Self {
        let local_polls = tasks
            .iter()
            .flat_map(|task| task.polls.iter())
            .filter(|poll| poll.worker == worker)
            .collect::<Vec<_>>();
        let local_executions = tasks
            .iter()
            .filter_map(|task| task.execution.as_ref())
            .filter(|execution| Some(execution.worker) == worker)
            .collect::<Vec<_>>();
        let poll_durations = local_polls.iter().map(|poll| poll.duration).collect::<Vec<_>>();
        let scheduling_delays = tasks
            .iter()
            .filter_map(|task| task.initial_queue_wait)
            .filter(|wait| wait.worker == worker)
            .map(|wait| wait.duration)
            .chain(local_polls.iter().filter_map(|poll| poll.scheduling_delay))
            .collect::<Vec<_>>();
        let queue_delays = local_executions.iter().map(|execution| execution.queue_delay).collect::<Vec<_>>();
        let execution_durations = local_executions.iter().map(|execution| execution.duration).collect::<Vec<_>>();
        let summary = TaskGroupSummary {
            tasks: count(tasks.len()),
            polls: count(local_polls.len()),
            executions: count(local_executions.len()),
            outcomes: task_outcomes(&tasks),
            poll_time: duration_summary(poll_durations.clone()),
            scheduling_time: duration_summary(scheduling_delays.clone()),
            queue_time: duration_summary(queue_delays.clone()),
            execution_time: duration_summary(execution_durations.clone()),
        };
        Self {
            kind,
            type_descriptor,
            summary,
            location: uniform(tasks.iter().map(|task| task.location.clone())),
            body_size: tasks.iter().find_map(|task| task.body_size),
            tasks,
            poll_durations: poll_durations.into_boxed_slice(),
            scheduling_delays: scheduling_delays.into_boxed_slice(),
            queue_delays: queue_delays.into_boxed_slice(),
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

fn uniform<T: Clone + Eq>(mut values: impl Iterator<Item = Option<T>>) -> Option<T> {
    let first = values.next()??;
    values.all(|value| value.as_ref() == Some(&first)).then_some(first)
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

fn validate_poll_range(storage: &Storage, indices: &[usize], duration_nanos: u64) -> Option<DiagnosticKind> {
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
    // #[gamma::skip(try.propagate_to_unwrap, reason = "Every poll range contains its start and finish events.")]
    let start = &storage.events[*indices.first()?];
    // #[gamma::skip(try.propagate_to_unwrap, reason = "Every poll range contains its start and finish events.")]
    let finish = &storage.events[*indices.last()?];
    if finish.timestamp.ticks().checked_sub(start.timestamp.ticks()) != Some(duration_nanos) {
        return Some(DiagnosticKind::PollDurationMismatch);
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
            | DiagnosticKind::PollDurationMismatch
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

fn task_location(location: seismograph_runtime::snapshot::TaskLocation) -> TaskLocation {
    TaskLocation {
        file: location.file.into_boxed_str(),
        line: location.line,
        column: location.column,
    }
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
    if poll.type_id.is_none()
        || terminal.type_id.is_none()
        || poll.runtime_id != terminal.runtime_id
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

fn state_from_outcome(outcome: &TaskOutcome) -> TaskState {
    // #[gamma::skip(collection.reverse_array, reason = "Each distinct outcome matches one tuple, so tuple order cannot change the result.")]
    [
        (TaskOutcome::Completed, TaskState::Completed),
        (TaskOutcome::Cancelled, TaskState::Cancelled),
        (TaskOutcome::Panicked, TaskState::Panicked),
    ]
    .into_iter()
    .find_map(|(candidate, state)| (outcome == &candidate).then_some(state))
    .unwrap_or(TaskState::Unknown)
}

fn task_id(kind: EventKind, subject: u64, related: u64) -> Option<TaskId> {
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
            .field("type_descriptor", &self.type_descriptor)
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
            .field("scheduling_delay", &self.scheduling_delay)
            .field("events", &self.events.len())
            .finish_non_exhaustive()
    }
}

impl std::fmt::Debug for Execution {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Execution")
            .field("worker", &self.worker)
            .field("duration", &self.duration)
            .field("queue_delay", &self.queue_delay)
            .field("events", &self.events.len())
            .finish_non_exhaustive()
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::sync::Arc;
    use std::time::Duration;

    use seismograph::recorder::event::{Event, EventKind, EventPayload, EventSequence, EventTimestamp, Events, NumericEvent, ObjectId};
    use seismograph::recorder::runtime::{RuntimeEvent, RuntimeId, TaskId, WorkerId};
    use seismograph::recorder::thread::ThreadId;
    use seismograph::recorder::{Policies, Policy};
    use seismograph::snapshot::DecodedSnapshot;

    use super::{
        Builder, DiagnosticKind, PollDraft, TaskKey, divide_duration, outcome_from_kind, poll_outcome, reject_concurrent_polls, task_id,
    };

    #[test]
    fn wire_outcomes_and_task_relations_reject_unsupported_values() {
        assert!(poll_outcome(3).is_some());
        assert_eq!(poll_outcome(4), None);
        assert_eq!(outcome_from_kind(EventKind::CacheHit), None);
        assert_eq!(task_id(EventKind::TransferStarted, 9, 7).unwrap().get(), 7);
        assert_eq!(task_id(EventKind::TransferFinished, 9, 8).unwrap().get(), 8);
        assert_eq!(task_id(EventKind::CacheHit, 9, 8), None);
    }

    #[test]
    fn defensive_runtime_builder_paths_keep_invalid_internal_evidence_out() {
        let ordinary = Event {
            thread_id: ThreadId::new(1),
            sequence: EventSequence::new(1),
            timestamp: EventTimestamp::from_ticks(1),
            kind: EventKind::CacheHit,
            payload: EventPayload::Numeric(NumericEvent {
                object_id: ObjectId::new(1),
                value: 0,
            }),
            call_stack: Vec::new(),
        };
        let ordinary_storage = storage(vec![ordinary]);
        let builder = Builder {
            source: None,
            recording: Policies::default(),
            event_indices_by_thread: BTreeMap::new(),
            runtime_event_indices: vec![0],
            observed_events: 1,
        };
        assert!(builder.finish(&ordinary_storage, 1).runtimes().is_empty());

        let runtime = |sequence, kind| Event {
            thread_id: ThreadId::new(1),
            sequence: EventSequence::new(sequence),
            timestamp: EventTimestamp::from_ticks(sequence * 10),
            kind,
            payload: EventPayload::Runtime(RuntimeEvent {
                runtime_id: RuntimeId::from_raw(1).unwrap(),
                worker_id: WorkerId::from_raw(1),
                type_id: None,
                subject_id: 1,
                related_id: 0,
                value_0: if kind == EventKind::BlockingTaskCompleted { 10 } else { 0 },
                value_1: 0,
            }),
            call_stack: Vec::new(),
        };
        let storage = storage(vec![
            runtime(1, EventKind::BlockingTaskStarted),
            runtime(2, EventKind::BlockingTaskCompleted),
        ]);
        let builder = Builder {
            source: None,
            recording: Policies {
                runtime_tasks: Policy::all(false),
                ..Policies::default()
            },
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
            worker: WorkerId::from_raw(thread),
            start_index: 0,
            finish_index: 1,
            event_indices: vec![0, 1],
            started_at: EventTimestamp::from_ticks(started_at),
            finished_at: EventTimestamp::from_ticks(finished_at),
            duration_nanos: 1,
            scheduling_delay_nanos: None,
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
        already_rejected[0].1.rejection = Some(DiagnosticKind::PollDurationMismatch);
        reject_concurrent_polls(&mut already_rejected);
        assert_eq!(already_rejected[0].1.rejection, Some(DiagnosticKind::PollDurationMismatch));
        assert_eq!(already_rejected[1].1.rejection, None);
        assert_eq!(divide_duration(Duration::from_nanos(10), 0), None);
        assert_eq!(divide_duration(Duration::from_nanos(10), 2), Some(Duration::from_nanos(5)));
        assert_eq!(divide_duration(Duration::new(2, 1), 2), Some(Duration::new(1, 0)));
        assert_eq!(divide_duration(Duration::MAX, 1), Some(Duration::MAX));
        assert_eq!(super::uniform::<u8>(std::iter::empty()), None);
        assert_eq!(super::uniform([Some(7_u8)].into_iter()), Some(7));
        assert_eq!(super::uniform([Some(7_u8), Some(7), Some(7)].into_iter()), Some(7));
        assert_eq!(super::uniform([Some(7_u8), Some(8)].into_iter()), None);
        assert_eq!(super::uniform([None, Some(7_u8)].into_iter()), None);
    }

    fn storage(events: Vec<Event>) -> Arc<crate::capture::Storage> {
        let model = crate::Model::from_snapshot(DecodedSnapshot {
            events: Events {
                events,
                ..Events::default()
            },
            ..DecodedSnapshot::default()
        })
        .unwrap();
        Arc::clone(&model.capture().events().storage)
    }
}
