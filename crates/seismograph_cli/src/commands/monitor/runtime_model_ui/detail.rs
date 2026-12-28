// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Worker, group, and task detail projections and task lookup for the runtime monitor.

use std::collections::BTreeSet;
use std::sync::Arc;
use std::time::Duration;

use seismograph::recorder::runtime::TaskId;
use seismograph::recorder::thread::ThreadId;
use seismograph_model::runtime::{Runtime, Task, TaskGroup, TaskKind, TaskState, Worker};

use super::super::app::{RuntimeDetailMode, RuntimeSectionFocus, RuntimeViewState, RuntimeWorkersFocus};
use super::super::data::CapturedSnapshot;
use super::super::runtime::{
    AsynchronousTaskGroupSummary, BlockingTaskGroupSummary, BlockingTaskSummary, BlockingWorkerSummary, DurationSummary, RuntimeTaskKind,
    RuntimeTaskSummary, RuntimeWorkerSummary, TaskOutcomeSummary,
};
use super::super::runtime_timeline::{ExecutionMetrics, Interval, PollExecution, PollIdentity, TimeWindow, union};
use super::{
    GroupDetail, Queries, SelectedDetail, Selection, compare_tasks, group_selected, load_groups, load_tasks, load_workers,
    selected_runtime, sorted_groups, sorted_workers, task_row, worker_selected,
};

pub(in super::super) fn detail_task(snapshot: &CapturedSnapshot, view: RuntimeViewState) -> Option<Arc<SelectedDetail>> {
    detail_task_visible(snapshot, view, true, true)
}

pub(in super::super) fn detail_task_visible(
    snapshot: &CapturedSnapshot,
    view: RuntimeViewState,
    metrics: bool,
    hierarchy: bool,
) -> Option<Arc<SelectedDetail>> {
    if !view.task_selected_explicitly {
        return None;
    }
    let runtime = selected_runtime(snapshot, view)?;
    let mut queries = snapshot.ui.runtime.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let selection = selected(&mut queries, snapshot, view)?;
    // #[gamma::skip(try.propagate_to_unwrap, reason = "A retained task group is constructed from at least one task, so its selected page cannot be empty.")]
    let key = selection.task?;
    let worker = runtime.workers()[selection.worker_index].key().thread_id();
    let cache_key = (
        key.runtime_id().get(),
        key.task_id().get(),
        worker.map(ThreadId::get),
        metrics,
        hierarchy,
    );
    if queries.task_detail.as_ref().is_none_or(|(selected, _)| *selected != cache_key) {
        // #[gamma::skip(try.propagate_to_unwrap, reason = "The selected TaskKey came from a row built from this same runtime task collection.")]
        let task = runtime.tasks().find(|task| task.key() == &key)?;
        let task = task_summary(snapshot, task, worker, metrics, hierarchy);
        let ancestors = if hierarchy {
            let mut ancestors = Vec::new();
            let mut parent = task.parent_id;
            let mut visited = BTreeSet::from([task.task_id]);
            // #[gamma::skip(literal.int_increment, range.exclusive_to_inclusive, reason = "At most task_count - 1 distinct ancestors exist; one fewer or one extra bounded iteration reaches the same terminating condition.")]
            for _ in 0..runtime.tasks().count() {
                let Some(parent_id) = parent else {
                    // #[gamma::skip(loop.break_to_continue, reason = "Parent remains None, so bounded remaining iterations cannot change the ancestor list.")]
                    break;
                };
                if !visited.insert(parent_id) {
                    // #[gamma::skip(loop.break_to_continue, reason = "The repeated parent remains in visited, so bounded remaining iterations cannot change the ancestor list.")]
                    break;
                }
                let Some(parent_task) = runtime.tasks().find(|candidate| candidate.key().task_id().get() == parent_id) else {
                    // #[gamma::skip(loop.break_to_continue, reason = "The missing parent id remains unchanged, so bounded remaining iterations cannot change the ancestor list.")]
                    break;
                };
                let summary = task_summary(
                    snapshot,
                    parent_task,
                    None,
                    // #[gamma::skip(literal.bool_flip, tag = "equivalent", reason = "With worker set to None, task_metrics filters every queue_time and poll against Some(_) == None and always returns ExecutionMetrics::default().")]
                    false,
                    parent_task.call_site().location().is_none(),
                );
                parent = summary.parent_id;
                ancestors.push(summary);
            }
            ancestors
        } else {
            Vec::new()
        };
        queries.task_detail = Some((cache_key, Arc::new(SelectedDetail { task, ancestors })));
    }
    queries.task_detail.as_ref().map(|(_, detail)| Arc::clone(detail))
}

pub(super) fn selected(queries: &mut Queries, snapshot: &CapturedSnapshot, view: RuntimeViewState) -> Option<Selection> {
    let runtime = selected_runtime(snapshot, view)?;
    let worker_index = load_workers(&mut queries.workers, snapshot, runtime, view)
        .selected(worker_selected(view))?
        .worker_index;
    let worker = &runtime.workers()[worker_index];
    let group_index = load_groups(&mut queries.groups, runtime, worker, view)
        .selected(group_selected(view))?
        .group_index;
    let group = &worker.task_groups()[group_index];
    let task = load_tasks(&mut queries.tasks, snapshot, runtime, worker, group, view)
        .selected(view.task_selected)
        .map(|row| row.key.clone());
    Some(Selection { worker_index, task })
}

pub(in super::super) fn find_task(
    snapshot: &CapturedSnapshot,
    mut view: RuntimeViewState,
    task_id: u64,
) -> Result<RuntimeViewState, String> {
    let model = snapshot.model().runtime();
    let mut found = None;
    let mut unknown = false;
    for (runtime_index, runtime) in model.runtimes().iter().enumerate() {
        for task in runtime.tasks().filter(|task| task.key().task_id().get() == task_id) {
            if matches!(task.kind(), TaskKind::Asynchronous | TaskKind::Blocking) {
                found.get_or_insert((runtime_index, runtime, task));
            } else {
                unknown = true;
            }
        }
    }
    let Some((runtime_index, runtime, task)) = found else {
        return Err(if unknown {
            format!("Task #{task_id} has no retained async or blocking category.")
        } else {
            format!("Task #{task_id} is not retained in this snapshot.")
        });
    };
    let focus = if task.kind() == &TaskKind::Blocking {
        RuntimeWorkersFocus::Blocking
    } else {
        RuntimeWorkersFocus::Asynchronous
    };
    let worker_id = task.workers().first().copied();
    view.runtime_selected = runtime_index;
    view.focus = focus;
    let workers = sorted_workers(snapshot, runtime, view);
    // #[gamma::skip(try.propagate_to_unwrap, reason = "The runtime model retains a worker entry for every task worker or unassigned origin returned above.")]
    let worker_position = workers
        .iter()
        .position(|worker| worker.key().thread_id() == worker_id)
        .ok_or_else(|| {
            worker_id.map_or_else(
                || format!("The unassigned worker for task #{task_id} is not retained."),
                |worker| format!("Worker #{} for task #{task_id} is not retained.", worker.get()),
            )
        })?;
    match focus {
        RuntimeWorkersFocus::Asynchronous => view.asynchronous_selected = worker_position,
        RuntimeWorkersFocus::Blocking => view.blocking_selected = worker_position,
    }
    let worker = workers[worker_position];
    let groups = sorted_groups(worker, view);
    // #[gamma::skip(try.propagate_to_unwrap, reason = "The selected worker's groups are built from these same retained tasks, kinds, and locations.")]
    let group_position = groups
        .iter()
        // #[gamma::skip(logical.and_remove_right, reason = "sorted_groups already filters every candidate to the task kind selected by focus.")]
        .position(|group| group.location() == task.call_site().location() && group.kind() == task.kind())
        .ok_or_else(|| format!("Task type for task #{task_id} is not retained."))?;
    match focus {
        RuntimeWorkersFocus::Asynchronous => view.asynchronous_task_selected = group_position,
        RuntimeWorkersFocus::Blocking => view.blocking_task_selected = group_position,
    }
    let group = groups[group_position];
    let mut tasks = group.tasks().collect::<Vec<_>>();
    tasks.sort_unstable_by(|left, right| {
        compare_tasks(
            &task_row(snapshot, left, worker_id),
            &task_row(snapshot, right, worker_id),
            view.task_sort,
            view.task_sort_descending,
        )
    });
    // #[gamma::skip(try.propagate_to_unwrap, reason = "The selected group was found from this task's exact kind and descriptor and therefore contains the task.")]
    view.task_selected = tasks
        .iter()
        .position(|candidate| candidate.key() == task.key())
        .ok_or_else(|| format!("Task #{task_id} is not in its retained task group."))?;
    view.selected_poll = None;
    view.section = RuntimeSectionFocus::GroupTasks;
    view.group_selected_explicitly = true;
    view.task_selected_explicitly = true;
    view.detail_mode = RuntimeDetailMode::Task;
    view.activity_scroll = 0;
    view.events.reset();
    Ok(view)
}

pub(super) fn worker_detail(snapshot: &CapturedSnapshot, runtime: &Runtime, worker: &Worker) -> RuntimeWorkerSummary {
    let mut metrics = ExecutionMetrics::default();
    let mut ready = Vec::new();
    let mut scheduling = Vec::new();
    let mut blocking = BlockingWorkerSummary::default();
    let mut window: Option<TimeWindow> = None;
    let mut outcomes = TaskOutcomeSummary::default();
    for group in worker.task_groups() {
        for task in group.tasks() {
            append_async_metrics(task, worker.key().thread_id(), &mut metrics, &mut ready, &mut scheduling);
            if let Some(execution) = task
                .execution()
                .filter(|execution| Some(execution.worker()) == worker.key().thread_id())
            {
                blocking.executions = blocking.executions.saturating_add(1);
                observe_outcome(&mut outcomes, task.state());
                extend_window(
                    &mut window,
                    Interval {
                        start: execution.started_at().ticks(),
                        end: execution.finished_at().ticks(),
                    },
                );
            }
        }
    }
    for &interval in metrics.polls.iter().chain(&ready) {
        extend_window(&mut window, interval);
    }
    metrics.ready = union(&ready).into();
    metrics.ready_samples = scheduling.clone().into();
    metrics.finish(window);
    blocking.succeeded = outcomes.completed;
    blocking.canceled = outcomes.canceled;
    blocking.panicked = outcomes.panicked;
    blocking.queue_time = duration_summary(worker.task_groups().iter().flat_map(TaskGroup::queue_times).copied());
    blocking.execution_time = duration_summary(worker.task_groups().iter().flat_map(TaskGroup::execution_durations).copied());
    let thread_name = worker
        .thread_id()
        .and_then(|thread| snapshot.model().threads().get(thread))
        .and_then(seismograph_model::threads::Thread::name)
        .unwrap_or_default()
        .to_owned();
    // #[gamma::skip(expr.decrement, reason = "The task count comes from an in-memory collection and therefore cannot exceed usize::MAX.")]
    let observed_tasks = usize::try_from(worker.summary().tasks).unwrap_or(usize::MAX);
    RuntimeWorkerSummary {
        runtime_id: runtime.id().get(),
        runtime_name: runtime.name().into(),
        role: format!("{:?}", worker.kind()),
        state: worker.state().map_or_else(|| "Unknown".into(), |state| format!("{state:?}")),
        thread_id: worker.thread_id().map(ThreadId::get),
        thread_name,
        current_task: worker.current_task().map(TaskId::get),
        park_events: worker.summary().parks,
        unpark_events: worker.summary().unparks,
        observed_tasks,
        metrics,
        blocking,
        poll_delay: duration_summary(worker.task_groups().iter().flat_map(TaskGroup::poll_delays).copied()),
        poll_delay_samples: scheduling,
        ready_time: duration_summary(worker.task_groups().iter().flat_map(TaskGroup::poll_delays).copied()),
        cycles: worker.summary().cycles.clone(),
        busy_periods: worker.summary().busy_periods.clone(),
        window,
    }
}

pub(super) fn task_summary(
    snapshot: &CapturedSnapshot,
    task: &Task,
    worker: Option<ThreadId>,
    metrics: bool,
    hierarchy: bool,
) -> RuntimeTaskSummary {
    let execution = task.execution().filter(|execution| Some(execution.worker()) == worker);
    RuntimeTaskSummary {
        task_id: task.key().task_id().get(),
        runtime_id: task.key().runtime_id().get(),
        parent_id: task.parent().map(TaskId::get),
        future_size_bytes: task.body_size(),
        operations: snapshot
            .model()
            .task_history()
            .task(task.key())
            .map_or(0, seismograph_model::task_history::TaskHistory::events),
        state: task_state(task.state()).into(),
        kind: task_kind(task.kind()),
        blocking: BlockingTaskSummary {
            started: execution.is_some(),
            queue_time: execution.and_then(seismograph_model::runtime::Execution::queue_time),
            execution_duration: execution.map(seismograph_model::runtime::Execution::duration),
        },
        location: task.call_site().location().map(ToString::to_string),
        spawn_stack: if hierarchy {
            task.call_site()
                .stack_id()
                .map(|stack| {
                    super::super::data::format_captured_frames(snapshot, snapshot.model().capture().stack(&stack).unwrap_or_default())
                })
                .unwrap_or_default()
        } else {
            Vec::new()
        },
        metrics: if metrics {
            task_metrics(task, worker)
        } else {
            ExecutionMetrics::default()
        },
    }
}

pub(super) fn task_metrics(task: &Task, worker: Option<ThreadId>) -> ExecutionMetrics {
    let mut metrics = ExecutionMetrics::default();
    let mut ready = Vec::new();
    let mut ready_samples = Vec::new();
    append_async_metrics(task, worker, &mut metrics, &mut ready, &mut ready_samples);
    metrics.ready = union(&ready).into();
    metrics.ready_samples = ready_samples.into();
    metrics.finish(None);
    metrics
}

fn append_async_metrics(
    task: &Task,
    worker: Option<ThreadId>,
    metrics: &mut ExecutionMetrics,
    ready: &mut Vec<Interval>,
    ready_samples: &mut Vec<u64>,
) {
    let mut record_delay = |end: u64, delay: u64| {
        ready_samples.push(delay);
        if let Some(start) = end.checked_sub(delay) {
            ready.push(Interval { start, end });
        }
    };
    if let Some(queue_time) = task.queue_time().filter(|wait| Some(wait.worker) == worker) {
        record_delay(queue_time.started_at.ticks(), duration_nanos(queue_time.duration));
    }
    for poll in task.polls().iter().filter(|poll| Some(poll.worker()) == worker) {
        let interval = Interval {
            start: poll.started_at().ticks(),
            end: poll.finished_at().ticks(),
        };
        let poll_delay = poll.poll_delay();
        metrics.polls.push(interval);
        metrics.poll_samples.push(duration_nanos(poll.duration()));
        metrics.poll_executions.push(PollExecution {
            interval,
            poll_delay,
            identity: Some(PollIdentity {
                thread_id: poll.id().thread_id().get(),
                finish_sequence: poll.id().finish_sequence().get(),
            }),
        });
        if let Some(delay) = poll_delay {
            record_delay(interval.start, duration_nanos(delay));
        }
    }
}

pub(super) fn group_detail(group: &TaskGroup) -> GroupDetail {
    let summary = group.summary();
    // #[gamma::skip(expr.decrement, reason = "The distinct-worker BTreeSet length always fits in u64 on every supported Rust target.")]
    let workers = u64::try_from(
        group
            .tasks()
            .flat_map(|task| task.workers().iter().copied())
            .collect::<BTreeSet<_>>()
            .len(),
    )
    .unwrap_or(u64::MAX);
    let outcomes = TaskOutcomeSummary {
        tasks: summary.tasks,
        active: summary.outcomes.active,
        completed: summary.outcomes.completed,
        canceled: summary.outcomes.cancelled,
        panicked: summary.outcomes.panicked,
        workers,
    };
    if group.kind() == &TaskKind::Blocking {
        GroupDetail::Blocking(BlockingTaskGroupSummary {
            location: group.location().map(ToString::to_string),
            body_size_bytes: group.body_size(),
            outcomes,
            executions: summary.executions,
            queue_time: duration_summary(group.queue_times().iter().copied()),
            execution_time: duration_summary(group.execution_durations().iter().copied()),
            queue_samples: group.queue_times().iter().copied().map(duration_nanos).collect(),
            execution_samples: group.execution_durations().iter().copied().map(duration_nanos).collect(),
        })
    } else {
        GroupDetail::Asynchronous(AsynchronousTaskGroupSummary {
            location: group.location().map(ToString::to_string),
            body_size_bytes: group.body_size(),
            outcomes,
            polls: summary.polls,
            ready_time: duration_summary(group.poll_delays().iter().copied()),
            poll_time: duration_summary(group.poll_durations().iter().copied()),
            ready_samples: group.poll_delays().iter().copied().map(duration_nanos).collect(),
            poll_samples: group.poll_durations().iter().copied().map(duration_nanos).collect(),
        })
    }
}

pub(super) fn duration_summary(samples: impl IntoIterator<Item = Duration>) -> DurationSummary {
    let samples = samples.into_iter().map(duration_nanos).collect::<Vec<_>>();
    // #[gamma::skip(expr.decrement, reason = "A Vec length always fits in u64 on every supported Rust target, so this fallback is unreachable.")]
    let sample_count = u64::try_from(samples.len()).unwrap_or(u64::MAX);
    DurationSummary {
        samples: sample_count,
        total_nanos: samples.iter().copied().fold(0, u64::saturating_add),
        max_nanos: samples.iter().copied().max(),
    }
}

pub(super) fn observe_outcome(summary: &mut TaskOutcomeSummary, state: &TaskState) {
    summary.tasks = summary.tasks.saturating_add(1);
    match state {
        TaskState::Queued | TaskState::Running | TaskState::Waiting => summary.active = summary.active.saturating_add(1),
        TaskState::Completed => summary.completed = summary.completed.saturating_add(1),
        TaskState::Cancelled => summary.canceled = summary.canceled.saturating_add(1),
        TaskState::Panicked => summary.panicked = summary.panicked.saturating_add(1),
        _ => {}
    }
}

pub(super) fn task_kind(kind: &TaskKind) -> RuntimeTaskKind {
    match kind {
        TaskKind::Asynchronous => RuntimeTaskKind::Asynchronous,
        TaskKind::Blocking => RuntimeTaskKind::Blocking,
        _ => RuntimeTaskKind::Unknown,
    }
}

pub(super) fn task_state(state: &TaskState) -> &'static str {
    state.label()
}

pub(super) fn extend_window(window: &mut Option<TimeWindow>, interval: Interval) {
    *window = Some(window.map_or(
        TimeWindow {
            start: interval.start,
            end: interval.end,
        },
        |window| TimeWindow {
            start: window.start.min(interval.start),
            end: window.end.max(interval.end),
        },
    ));
}

pub(super) fn duration_nanos(duration: Duration) -> u64 {
    u64::try_from(duration.as_nanos()).unwrap_or(u64::MAX)
}
