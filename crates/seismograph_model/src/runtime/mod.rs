// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Eager runtime, worker, task-group, task, poll, and execution models.

// Intentional design boundary: producers emit observations only. Keep worker
// identity, kind, state, grouping, and task attribution inference in this
// module. Do not require producers to retain a duplicate worker identity or a
// task-to-worker map.

mod builder;
mod types;

use std::slice;
use std::sync::Arc;
use std::time::Duration;

use foldhash::HashMap;
use seismograph::Location;
use seismograph::recorder::event::{BacktraceCapture, EventTimestamp};
use seismograph::recorder::runtime::{RuntimeId, TaskId};
use seismograph::recorder::thread::ThreadId;
use seismograph_runtime::TaskOutcome;
use seismograph_runtime::snapshot::RuntimeState;

pub(crate) use self::builder::{Builder, task_key};
pub use self::types::*;
use crate::{CallSite, EventCollection, EventId};

/// Eager immutable runtime hierarchy.
pub struct Model {
    pub(super) summary: Summary,
    pub(super) runtimes: Box<[Runtime]>,
    pub(super) tasks: HashMap<TaskKey, Arc<Task>>,
    pub(super) diagnostics: Diagnostics,
}

/// One logical runtime.
pub struct Runtime {
    pub(super) id: RuntimeId,
    pub(super) name: Box<str>,
    pub(super) lifecycle_backtraces: Option<BacktraceCapture>,
    pub(super) state: RuntimeState,
    pub(super) created_at: Option<EventTimestamp>,
    pub(super) retired_at: Option<EventTimestamp>,
    pub(super) summary: RuntimeSummary,
    pub(super) workers: Box<[Worker]>,
    pub(super) tasks: Box<[Arc<Task>]>,
    pub(super) diagnostics: Diagnostics,
}

/// One logical worker, including the explicit unassigned worker.
pub struct Worker {
    pub(super) key: WorkerKey,
    pub(super) kind: WorkerKind,
    pub(super) state: Option<WorkerState>,
    pub(super) current_task: Option<TaskId>,
    pub(super) summary: WorkerSummary,
    pub(super) busy_periods: Box<[BusyPeriod]>,
    pub(super) task_groups: Box<[TaskGroup]>,
}

/// One continuous active period on an asynchronous worker between unpark and park.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct BusyPeriod {
    pub(super) started_at: Option<EventTimestamp>,
    pub(super) finished_at: Option<EventTimestamp>,
    pub(super) duration: Option<Duration>,
    pub(super) summary: CycleSummary,
    pub(super) cycles: Box<[ExecutorCycle]>,
}

/// One complete executor cycle executed on an asynchronous worker.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ExecutorCycle {
    pub(super) started_at: EventTimestamp,
    pub(super) finished_at: EventTimestamp,
    pub(super) duration: Duration,
    pub(super) new_tasks: u64,
    pub(super) woken_tasks: u64,
}

/// Tasks that share one worker-local source location and task category.
pub struct TaskGroup {
    pub(super) kind: TaskKind,
    pub(super) summary: TaskGroupSummary,
    pub(super) location: Option<Location>,
    pub(super) body_size: Option<u64>,
    pub(super) tasks: Box<[Arc<Task>]>,
    pub(super) poll_durations: Box<[Duration]>,
    pub(super) poll_delays: Box<[Duration]>,
    pub(super) queue_times: Box<[Duration]>,
    pub(super) execution_durations: Box<[Duration]>,
}

/// One canonical task shared by every associated worker group.
pub struct Task {
    pub(super) key: TaskKey,
    pub(super) parent: Option<TaskId>,
    pub(super) call_site: CallSite,
    pub(super) body_size: Option<u64>,
    pub(super) workers: Box<[ThreadId]>,
    pub(super) state: TaskState,
    pub(super) kind: TaskKind,
    pub(super) spawn_event: Option<EventId>,
    pub(super) summary: TaskSummary,
    pub(super) queue_time: Option<QueueTime>,
    pub(super) polls: Box<[Poll]>,
    pub(super) execution: Option<Execution>,
    pub(super) events: EventCollection,
}

/// One complete, unambiguous asynchronous poll.
pub struct Poll {
    pub(super) id: PollId,
    pub(super) worker: ThreadId,
    pub(super) started_at: EventTimestamp,
    pub(super) finished_at: EventTimestamp,
    pub(super) outcome: Option<TaskOutcome>,
    pub(super) duration: Duration,
    pub(super) delay: Option<Duration>,
    pub(super) events: EventCollection,
}

/// One complete, unambiguous blocking execution.
pub struct Execution {
    pub(super) worker: ThreadId,
    pub(super) started_at: EventTimestamp,
    pub(super) finished_at: EventTimestamp,
    pub(super) outcome: TaskOutcome,
    pub(super) duration: Duration,
    pub(super) queue_time: Option<Duration>,
    pub(super) events: EventCollection,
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
