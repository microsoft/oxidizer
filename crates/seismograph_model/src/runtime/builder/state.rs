// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use seismograph::Location;
use seismograph::recorder::event::{BacktraceCapture, EventKind, EventTimestamp};
use seismograph::recorder::runtime::{RuntimeEvent, RuntimeId, TaskId};
use seismograph::recorder::thread::ThreadId;
use seismograph_runtime::TaskOutcome;
use seismograph_runtime::snapshot::RuntimeState;

use super::super::{
    BusyPeriod, BusyPeriodSummary, CountSummary, CycleSummary, DiagnosticKind, DurationSummary, ExecutorCycle, Task, TaskGroup,
    TaskGroupSummary, TaskKey, TaskKind, TaskOutcomeSummary, TaskState, Worker, WorkerKey, WorkerKind, WorkerState, WorkerSummary,
};
use super::validate::{count, duration_summary, duration_summary_slice, outcome_from_kind, poll_outcome, state_from_outcome};
use crate::capture::CompactEvent;

pub(super) struct RuntimeBuilder {
    pub(super) id: RuntimeId,
    pub(super) name: String,
    pub(super) lifecycle_backtraces: Option<BacktraceCapture>,
    pub(super) state: RuntimeState,
    pub(super) created_at: Option<EventTimestamp>,
    pub(super) retired_at: Option<EventTimestamp>,
    pub(super) state_from_source: bool,
    pub(super) workers: BTreeMap<Option<ThreadId>, WorkerBuilder>,
    pub(super) tasks: BTreeMap<TaskId, TaskBuilder>,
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
    new_tasks: CountAccumulator,
    woken_tasks: CountAccumulator,
}

impl BusyPeriodBuilder {
    fn started(started_at: EventTimestamp) -> Self {
        Self {
            started_at: Some(started_at),
            cycles: Vec::new(),
            new_tasks: CountAccumulator::default(),
            woken_tasks: CountAccumulator::default(),
        }
    }

    fn truncated() -> Self {
        Self {
            started_at: None,
            cycles: Vec::new(),
            new_tasks: CountAccumulator::default(),
            woken_tasks: CountAccumulator::default(),
        }
    }

    fn push_cycle(&mut self, cycle: ExecutorCycle) {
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
        // #[gamma::skip(match_arm.never_matches, tag = "equivalent", reason = "Empty and single-element arms are zero-allocation fast-paths; duration_summary computes the exact same summary.")]
        let cycle_duration = match self.cycles.as_slice() {
            [] => DurationSummary::default(),
            [only] => DurationSummary {
                samples: 1,
                total: only.duration,
                minimum: Some(only.duration),
                mean: Some(only.duration),
                median: Some(only.duration),
                maximum: Some(only.duration),
            },
            cycles => duration_summary(cycles.iter().map(|cycle| cycle.duration).collect()),
        };
        let summary = CycleSummary {
            cycles: count(self.cycles.len()),
            duration: cycle_duration,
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

pub(super) struct WorkerBuilder {
    saw_asynchronous: bool,
    saw_blocking: bool,
    pub(super) state: Option<WorkerState>,
    pub(super) current_task: Option<TaskId>,
    pub(super) parks: u64,
    pub(super) unparks: u64,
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
pub(super) enum FirstPoll {
    Unseen,
    Found { worker: ThreadId, at: EventTimestamp },
    Unavailable,
}

pub(super) struct TaskBuilder {
    pub(super) key: TaskKey,
    pub(super) parent: Option<TaskId>,
    pub(super) location: Option<Location>,
    pub(super) body_size: Option<u64>,
    pub(super) workers: Vec<ThreadId>,
    pub(super) state: TaskState,
    pub(super) kind: TaskKind,
    pub(super) spawn_event_index: Option<usize>,
    pub(super) spawned_at: Option<EventTimestamp>,
    pub(super) direct_event_indices: Vec<usize>,
    pub(super) polls: Vec<PollDraft>,
    pub(super) execution: Option<ExecutionDraft>,
    pub(super) blocking_start: Option<BlockingStart>,
    pub(super) first_poll: FirstPoll,
    ready_at: Option<EventTimestamp>,
    last_poll_finish: Option<EventTimestamp>,
}

pub(super) struct BlockingStart {
    pub(super) index: usize,
    pub(super) thread: ThreadId,
    pub(super) timestamp: EventTimestamp,
}

pub(super) struct PollDraft {
    pub(super) thread: ThreadId,
    pub(super) start_index: usize,
    pub(super) finish_index: usize,
    pub(super) event_indices: Vec<usize>,
    pub(super) started_at: EventTimestamp,
    pub(super) finished_at: EventTimestamp,
    pub(super) duration_nanos: u64,
    pub(super) poll_delay_nanos: Option<u64>,
    pub(super) outcome: Option<TaskOutcome>,
    pub(super) rejection: Option<DiagnosticKind>,
}

pub(super) struct ExecutionDraft {
    pub(super) worker: ThreadId,
    pub(super) event_indices: Vec<usize>,
    pub(super) started_at: EventTimestamp,
    pub(super) finished_at: EventTimestamp,
    pub(super) duration_nanos: u64,
    pub(super) outcome: TaskOutcome,
}

pub(super) struct OpenPoll {
    pub(super) key: TaskKey,
    pub(super) position: usize,
    pub(super) index: usize,
    pub(super) nested: bool,
}

impl WorkerBuilder {
    pub(super) fn unknown() -> Self {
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

    pub(super) fn worker_kind(&self) -> WorkerKind {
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

    pub(super) fn observe(&mut self, event: EventKind, timestamp: EventTimestamp, payload: RuntimeEvent, kind: Option<&WorkerKind>) {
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
    pub(super) fn new(runtime_id: RuntimeId, task_id: TaskId) -> Self {
        Self {
            key: TaskKey::new(runtime_id, task_id),
            parent: None,
            location: None,
            body_size: None,
            workers: Vec::new(),
            state: TaskState::Unknown,
            kind: TaskKind::Unknown,
            spawn_event_index: None,
            spawned_at: None,
            direct_event_indices: Vec::new(),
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

    pub(super) fn observe(&mut self, index: usize, event: &CompactEvent, payload: RuntimeEvent) -> Option<u64> {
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

pub(super) fn build_worker(
    runtime_id: RuntimeId,
    worker_thread: Option<ThreadId>,
    mut builder: WorkerBuilder,
    task_groups: Vec<TaskGroup>,
) -> Worker {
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
    let mut poll_durations = Vec::with_capacity(task_groups.iter().map(|group| group.poll_durations.len()).sum());
    let mut poll_delays = Vec::with_capacity(task_groups.iter().map(|group| group.poll_delays.len()).sum());
    let mut queue_times = Vec::with_capacity(task_groups.iter().map(|group| group.queue_times.len()).sum());
    let mut execution_durations = Vec::with_capacity(task_groups.iter().map(|group| group.execution_durations.len()).sum());
    for group in &task_groups {
        poll_durations.extend_from_slice(&group.poll_durations);
        poll_delays.extend_from_slice(&group.poll_delays);
        queue_times.extend_from_slice(&group.queue_times);
        execution_durations.extend_from_slice(&group.execution_durations);
    }
    let summary = WorkerSummary {
        task_groups: count(task_groups.len()),
        tasks: task_groups.iter().map(|group| group.summary.tasks).sum(),
        polls: task_groups.iter().map(|group| group.summary.polls).sum(),
        executions: task_groups.iter().map(|group| group.summary.executions).sum(),
        parks: builder.parks,
        unparks: builder.unparks,
        poll_time: duration_summary(poll_durations),
        poll_delay: duration_summary(poll_delays),
        queue_time: duration_summary(queue_times),
        execution_time: duration_summary(execution_durations),
        cycles,
        busy_periods: busy_period_summary,
    };
    Worker {
        key: WorkerKey::new(runtime_id, worker_thread),
        kind,
        state: builder.state,
        current_task: builder.current_task,
        summary,
        busy_periods: busy_periods.into_boxed_slice(),
        task_groups: task_groups.into_boxed_slice(),
    }
}

pub(super) fn build_task_group(kind: TaskKind, location: Option<Location>, tasks: Box<[Arc<Task>]>, worker: Option<ThreadId>) -> TaskGroup {
    let mut poll_durations = Vec::new();
    let mut poll_delays = Vec::new();
    let mut queue_times = Vec::new();
    let mut execution_durations = Vec::new();
    let mut body_size = None;
    for task in &tasks {
        if body_size.is_none() {
            body_size = task.body_size;
        }
        if let Some(wait) = task.queue_time
            && Some(wait.worker) == worker
        {
            poll_delays.push(wait.duration);
        }
    }
    for task in &tasks {
        for poll in &task.polls {
            if Some(poll.worker) == worker {
                poll_durations.push(poll.duration);
                if let Some(delay) = poll.delay {
                    poll_delays.push(delay);
                }
            }
        }
        if let Some(execution) = task.execution.as_ref()
            && Some(execution.worker) == worker
        {
            if let Some(wait) = execution.queue_time {
                queue_times.push(wait);
            }
            execution_durations.push(execution.duration);
        }
    }
    let summary = TaskGroupSummary {
        tasks: count(tasks.len()),
        polls: count(poll_durations.len()),
        executions: count(execution_durations.len()),
        outcomes: task_outcomes(&tasks),
        poll_time: duration_summary_slice(&poll_durations),
        poll_delay: duration_summary_slice(&poll_delays),
        queue_time: duration_summary_slice(&queue_times),
        execution_time: duration_summary_slice(&execution_durations),
    };
    TaskGroup {
        kind,
        summary,
        location,
        body_size,
        tasks,
        poll_durations: poll_durations.into_boxed_slice(),
        poll_delays: poll_delays.into_boxed_slice(),
        queue_times: queue_times.into_boxed_slice(),
        execution_durations: execution_durations.into_boxed_slice(),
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
pub(super) enum TaskKindKey {
    Asynchronous,
    Blocking,
    Unknown,
}

impl TaskKindKey {
    pub(super) fn task_kind(&self) -> TaskKind {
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
