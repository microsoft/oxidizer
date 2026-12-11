// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

mod state;
mod validate;

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use foldhash::{HashMap, HashMapExt};
use seismograph::Location;
use seismograph::recorder::Policies;
use seismograph::recorder::event::{EventKind, EventPayload, EventTimestamp};
use seismograph::recorder::runtime::{RuntimeId, TaskId};
use seismograph::recorder::thread::ThreadId;
use seismograph_runtime::snapshot::{RuntimeState, Snapshot};

use self::state::{
    ExecutionDraft, FirstPoll, OpenPoll, PollDraft, RuntimeBuilder, TaskBuilder, TaskKindKey, WorkerBuilder, build_task_group, build_worker,
};
use self::validate::{
    adjacent_poll_outcome, count, diagnostics_for_runtime, duration_summary, event_collection, is_worker_lifecycle, outcome_from_kind,
    poll_outcome, reject_concurrent_polls, task_id, validate_execution_range, validate_poll_range, worker_kind,
};
use super::{
    Diagnostic, DiagnosticKind, Diagnostics, Execution, Model, Poll, PollId, QueueTime, Runtime, RuntimeSummary, Summary, Task, TaskKey,
    TaskKind, TaskSummary,
};
use crate::build::{EventObservation, EventObserver};
use crate::capture::Storage;
use crate::events::EventIndex;
use crate::{CallSite, EventId, threads};

pub(crate) fn task_key(kind: EventKind, payload: seismograph::recorder::runtime::RuntimeEvent) -> Option<TaskKey> {
    task_id(kind, payload.subject_id, payload.related_id).map(|task_id| TaskKey::new(payload.runtime_id, task_id))
}

pub(crate) struct Builder {
    source: Option<Snapshot>,
    recording: Policies,
    runtime_event_indices: Vec<usize>,
    observed_events: usize,
}

impl Builder {
    pub(crate) fn new(source: Option<&Snapshot>, recording: Policies) -> Self {
        Self {
            source: source.cloned(),
            recording,
            runtime_event_indices: Vec::new(),
            observed_events: 0,
        }
    }

    pub(crate) fn finish(self, storage: &Arc<Storage>, threads: &threads::Model, expected_events: usize) -> Model {
        debug_assert_eq!(
            self.observed_events, expected_events,
            "the runtime builder must observe each event in its source collection exactly once"
        );
        Finalizer::new(self, storage, threads).finish()
    }
}

impl EventObserver for Builder {
    fn observe(&mut self, event: EventObservation) {
        self.observed_events = self.observed_events.saturating_add(1);
        // #[gamma::skip(cond.always_true, reason = "Non-runtime events are ignored by lifecycle decoding, so adding their indexes changes only sorting work.")]
        if event.is_runtime {
            self.runtime_event_indices.push(event.index);
        }
    }
}

enum ThreadEventIndices<'a> {
    Borrowed(&'a [EventIndex]),
    Owned(Vec<EventIndex>),
}

impl ThreadEventIndices<'_> {
    fn as_slice(&self) -> &[EventIndex] {
        match self {
            Self::Borrowed(slice) => slice,
            Self::Owned(vec) => vec,
        }
    }
}

type PollBoundary = (EventIndex, TaskKey, u64);

struct Finalizer<'a> {
    storage: &'a Arc<Storage>,
    recording: Policies,
    event_indices_by_thread: Vec<(ThreadId, ThreadEventIndices<'a>)>,
    runtime_event_indices: Vec<usize>,
    poll_boundaries_by_thread: Vec<(ThreadId, Vec<PollBoundary>)>,
    runtimes: BTreeMap<RuntimeId, RuntimeBuilder>,
    scheduling_by_start: HashMap<usize, u64>,
    diagnostics: Vec<Diagnostic>,
    skipped_polls: u64,
    skipped_executions: u64,
}

impl<'a> Finalizer<'a> {
    fn new(builder: Builder, storage: &'a Arc<Storage>, threads: &'a threads::Model) -> Self {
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
        let events = &storage.events;
        let event_indices_by_thread = threads
            .threads()
            .iter()
            .filter_map(|thread| {
                // #[gamma::skip(try.propagate_to_unwrap, tag = "unreachable", reason = "Thread collections are always constructed as Selected slices, never SourceOrder::All.")]
                let raw = thread.events().selected_indices()?;
                // #[gamma::skip(cond.always_false, tag = "equivalent", reason = "An empty thread index slice has no events and is never matched by any runtime poll or execution boundary.")]
                if raw.is_empty() {
                    return None;
                }
                // #[gamma::skip(cond.always_false, tag = "equivalent", reason = "is_sequence_sorted is a fast-path avoiding a no-op sort when thread events are already in sequence order.")]
                let indices = if thread.is_sequence_sorted() {
                    ThreadEventIndices::Borrowed(raw)
                } else {
                    let mut keyed = raw
                        .iter()
                        .map(|&index| (events[index.as_usize()].sequence, index))
                        .collect::<Vec<_>>();
                    keyed.sort_unstable();
                    ThreadEventIndices::Owned(keyed.into_iter().map(|(_, index)| index).collect())
                };
                Some((thread.id(), indices))
            })
            .collect::<Vec<_>>();
        Self {
            storage,
            recording: builder.recording,
            event_indices_by_thread,
            runtime_event_indices: builder.runtime_event_indices,
            poll_boundaries_by_thread: Vec::new(),
            runtimes,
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

        let total_tasks: usize = self.runtimes.values().map(|runtime| runtime.tasks.len()).sum();
        let mut task_index = HashMap::with_capacity(total_tasks);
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
        let mut by_thread = self
            .runtime_event_indices
            .iter()
            .map(|&index| {
                let event = &events[index];
                (event.thread_id, event.sequence, index)
            })
            .collect::<Vec<_>>();
        by_thread.sort_unstable();
        let mut ordered = Vec::with_capacity(by_thread.len());
        let mut poll_boundaries_by_thread = Vec::new();
        for recorder in by_thread.chunk_by(|a, b| a.0 == b.0) {
            let thread_id = recorder[0].0;
            let mut observed_at = EventTimestamp::from_ticks(0);
            let mut poll_boundaries = Vec::new();
            for &(thread_id, sequence, index) in recorder {
                let event = &events[index];
                if matches!(event.kind, EventKind::TaskPollStarted | EventKind::TaskPollFinished)
                    && let EventPayload::Runtime(payload) = event.payload
                    && let Some(task_id) = TaskId::from_raw(payload.subject_id)
                {
                    poll_boundaries.push((
                        EventIndex::from_usize(index).expect("event count was validated before runtime reconstruction"),
                        TaskKey::new(payload.runtime_id, task_id),
                        payload.value_1,
                    ));
                }
                // Ready records carry the wake time, not the time the recorder wrote them.
                observed_at = if event.kind == EventKind::TaskReady {
                    observed_at.max(event.timestamp)
                } else {
                    event.timestamp
                };
                ordered.push((observed_at, thread_id, sequence, index));
            }
            // #[gamma::skip(cond.always_true, tag = "equivalent", reason = "Pushing an empty poll_boundaries vector only runs zero iterations of collect_thread_polls.")]
            if !poll_boundaries.is_empty() {
                poll_boundaries_by_thread.push((thread_id, poll_boundaries));
            }
        }
        self.poll_boundaries_by_thread = poll_boundaries_by_thread;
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
        task.direct_event_indices.push(index);
        if let Some(worker_thread) = worker_thread
            && !task.workers.contains(&worker_thread)
        {
            task.workers.push(worker_thread);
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
        let poll_boundaries_by_thread = std::mem::take(&mut self.poll_boundaries_by_thread);
        for (thread_id, boundaries) in &poll_boundaries_by_thread {
            let Ok(thread_slot) = threads.binary_search_by_key(thread_id, |(tid, _)| *tid) else {
                continue;
            };
            self.collect_thread_polls(
                *thread_id,
                boundaries,
                threads[thread_slot].1.as_slice(),
                policy_rejection.as_ref(),
                &mut candidates,
            );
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

    fn collect_thread_polls(
        &mut self,
        thread_id: ThreadId,
        boundaries: &[PollBoundary],
        indices: &[EventIndex],
        policy_rejection: Option<&DiagnosticKind>,
        candidates: &mut Vec<(TaskKey, PollDraft)>,
    ) {
        let mut open = Vec::<OpenPoll>::new();
        let mut cursor = 0_usize;
        for &(raw_index, ref key, value_1) in boundaries {
            let index = raw_index.as_usize();
            let event = &self.storage.events[index];
            let target_key = (event.sequence, raw_index);
            let offset = indices[cursor..]
                .binary_search_by_key(&target_key, |&idx| (self.storage.events[idx.as_usize()].sequence, idx))
                .expect("poll boundary came from this thread's sorted event indices");
            let position = cursor + offset;
            // #[gamma::skip(stmt.delete_assign, arith.add_to_mul, literal.int_decrement, tag = "equivalent", reason = "Advancing cursor only narrows the sorted binary_search slice; searching from an earlier cursor finds the exact same boundary position.")]
            cursor = position + 1;
            let key = key.clone();
            if event.kind == EventKind::TaskPollStarted {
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
            } else {
                let Some(start) = self.take_poll_start(&mut open, &key, index) else {
                    continue;
                };
                let event_indices = indices[start.position..=position]
                    .iter()
                    .map(|idx| idx.as_usize())
                    .collect::<Vec<_>>();
                let mut rejection = policy_rejection.cloned();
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
                        outcome: poll_outcome(value_1).or_else(|| {
                            let next = &self.storage.events[indices.get(position + 1)?.as_usize()];
                            adjacent_poll_outcome(event, next)
                        }),
                        rejection,
                    },
                ));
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
        let slot = self
            .event_indices_by_thread
            .binary_search_by_key(&thread, |(thread_id, _)| *thread_id)
            .ok()?;
        let indices = self.event_indices_by_thread[slot].1.as_slice();
        let start_key = (self.storage.events[start].sequence, start);
        let finish_key = (self.storage.events[finish].sequence, finish);
        let start = indices
            .binary_search_by_key(&start_key, |&index| {
                let raw = index.as_usize();
                (self.storage.events[raw].sequence, raw)
            })
            .expect("the start event came from this thread's event index and remains present");
        let finish = indices
            .binary_search_by_key(&finish_key, |&index| {
                let raw = index.as_usize();
                (self.storage.events[raw].sequence, raw)
            })
            .ok()?;
        // #[gamma::skip(relational.le_to_lt, reason = "A complete execution has distinct start and finish events, so the two positions cannot be equal.")]
        (start <= finish).then(|| indices[start..=finish].iter().map(|idx| idx.as_usize()).collect())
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
                            build_task_group(kind.task_kind(), location, group_tasks.into_boxed_slice(), worker_thread)
                        })
                        .collect()
                })
                .unwrap_or_default();
            workers.push(build_worker(runtime_id, worker_thread, worker_builder, groups));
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
        let events = event_collection(self.storage, task_event_indices);
        let mut workers = builder.workers;
        workers.sort_unstable();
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
            workers: workers.into_boxed_slice(),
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

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::time::Duration;

    use seismograph::recorder::event::{Event, EventKind, EventPayload, EventSequence, EventTimestamp, Events, NumericEvent, ObjectId};
    use seismograph::recorder::runtime::{RuntimeEvent, RuntimeId, TaskId};
    use seismograph::recorder::thread::ThreadId;
    use seismograph::recorder::{Policies, Policy};
    use seismograph::snapshot::DecodedSnapshot;

    use super::super::{DiagnosticKind, TaskKey, WorkerKind};
    use super::Builder;
    use super::state::{PollDraft, WorkerBuilder};
    use super::validate::{divide_duration, outcome_from_kind, poll_outcome, reject_concurrent_polls, task_id, worker_kind};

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
    fn defensive_runtime_builder_paths_keep_invalid_internal_evidence_out() {
        let ordinary = Event::new(
            ThreadId::new(1),
            EventSequence::new(1),
            EventKind::CacheHit,
            EventPayload::Numeric(NumericEvent::new(ObjectId::new(1))),
        )
        .timestamp(EventTimestamp::from_ticks(1));
        let ordinary_storage = storage(vec![ordinary]);
        let empty_threads = crate::Model::from_snapshot(DecodedSnapshot::default()).unwrap();
        let builder = Builder {
            source: None,
            recording: Policies::default(),
            runtime_event_indices: vec![0],
            observed_events: 1,
        };
        assert!(builder.finish(&ordinary_storage, empty_threads.threads(), 1).runtimes().is_empty());

        let runtime_on = |thread, sequence, kind| {
            Event::new(
                ThreadId::new(thread),
                EventSequence::new(sequence),
                kind,
                EventPayload::Runtime(
                    RuntimeEvent::new(RuntimeId::from_raw(1).unwrap())
                        .subject_id(thread)
                        .value_0(if kind == EventKind::BlockingTaskCompleted { 10 } else { 0 }),
                ),
            )
            .timestamp(EventTimestamp::from_ticks(sequence * 10))
        };
        let storage = storage(vec![
            runtime_on(1, 1, EventKind::BlockingTaskStarted),
            runtime_on(1, 2, EventKind::BlockingTaskCompleted),
            runtime_on(1, 3, EventKind::TaskPollStarted),
            runtime_on(1, 4, EventKind::TaskPollFinished),
            runtime_on(2, 1, EventKind::TaskPollStarted),
            runtime_on(2, 2, EventKind::TaskPollFinished),
        ]);
        let threads_with_two = crate::Model::from_snapshot({
            let mut value = DecodedSnapshot::new();
            value.events = {
                let mut value = Events::new();
                value.events = vec![
                    runtime_on(3, 1, EventKind::TaskPollStarted),
                    runtime_on(3, 2, EventKind::TaskPollFinished),
                    runtime_on(3, 3, EventKind::TaskPollStarted),
                    runtime_on(3, 4, EventKind::TaskPollFinished),
                    runtime_on(2, 1, EventKind::TaskPollStarted),
                    runtime_on(2, 2, EventKind::TaskPollFinished),
                ];
                value
            };
            value
        })
        .unwrap();
        let builder = Builder {
            source: None,
            recording: Policies::new().runtime_tasks(Policy::enabled()),
            runtime_event_indices: vec![0, 1, 2, 3, 4, 5],
            observed_events: 0,
        };
        let model = builder.finish(&storage, threads_with_two.threads(), 0);
        assert_eq!(model.diagnostics().entries()[0].kind(), &DiagnosticKind::ConflictingExecution);
        assert!(
            model.runtimes()[0]
                .tasks()
                .find(|task| task.key().task_id().get() == 1)
                .unwrap()
                .polls()
                .is_empty()
        );
        assert_eq!(
            model.runtimes()[0]
                .tasks()
                .find(|task| task.key().task_id().get() == 2)
                .unwrap()
                .polls()
                .len(),
            1
        );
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
