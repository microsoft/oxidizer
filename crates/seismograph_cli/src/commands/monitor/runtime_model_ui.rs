// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Runtime monitor presentation over the pure in-memory model.

use std::cmp::Ordering;
use std::collections::BTreeSet;
use std::sync::Arc;
use std::time::Duration;

use ratatui::layout::{Alignment, Constraint, Layout, Rect};
use ratatui::style::{Color, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;
use seismograph::recorder::runtime::{TaskId, TypeDescriptorId};
use seismograph::recorder::thread::ThreadId;
use seismograph_model::runtime::{Task, TaskGroup, TaskKey, TaskKind, TaskState, Worker, WorkerKind};

use super::app::{
    RuntimeDetailMode, RuntimeSectionFocus, RuntimeTaskRowSort, RuntimeTaskTypeSort, RuntimeViewState, RuntimeWorkerSort,
    RuntimeWorkersFocus,
};
use super::data::CapturedSnapshot;
use super::formatting::{format_count, format_runtime_duration};
use super::grid::{self, Column, Grid, Page, Presentation, Source};
use super::mouse::{ListTarget, MouseRows};
use super::runtime::{
    AsynchronousTaskGroupSummary, BlockingTaskGroupSummary, BlockingTaskSummary, BlockingWorkerSummary, DurationSummary, RuntimeTaskKind,
    RuntimeTaskSummary, RuntimeWorkerSummary, TaskOutcomeSummary,
};
use super::runtime_timeline::{ExecutionMetrics, Interval, PollExecution, PollIdentity, TimeWindow, union};
use super::table_ui;

#[derive(Default)]
pub(super) struct Queries {
    workers: Grid<WorkerRow>,
    groups: Grid<GroupRow>,
    tasks: Grid<TaskRow>,
    worker_detail: Option<((u64, usize), RuntimeWorkerSummary)>,
    group_detail: Option<((u64, usize, usize), GroupDetail)>,
    task_detail: Option<(DetailKey, Arc<SelectedDetail>)>,
}

type DetailKey = (u64, u64, Option<u64>, bool, bool);

pub(super) struct SelectedDetail {
    pub(super) task: RuntimeTaskSummary,
    pub(super) ancestors: Vec<RuntimeTaskSummary>,
}

#[derive(Clone, Default)]
struct WorkerRow {
    worker_index: usize,
    thread_id: Option<u64>,
    display_name: String,
    state: String,
    task_types: u64,
    tasks: u64,
    polls: u64,
    parks: u64,
    unparks: u64,
    median_poll: Option<u64>,
    maximum_poll: Option<u64>,
    average_scheduling: Option<u64>,
    maximum_scheduling: Option<u64>,
    scheduling_samples: u64,
    runs: u64,
    succeeded: u64,
    canceled: u64,
    panicked: u64,
    average_queue: Option<u64>,
    maximum_queue: Option<u64>,
    average_execution: Option<u64>,
    maximum_execution: Option<u64>,
}

#[derive(Clone, Default)]
struct GroupRow {
    group_index: usize,
    descriptor: Option<u64>,
    location: Option<String>,
    body_size: Option<u64>,
    tasks: u64,
    active: u64,
    polls_or_runs: u64,
    average_wait: Option<u64>,
    maximum_wait: Option<u64>,
    wait_samples: u64,
    average_duration: Option<u64>,
    maximum_duration: Option<u64>,
}

#[derive(Clone)]
struct TaskRow {
    key: TaskKey,
    state: String,
    operations: u64,
    polls: u64,
    maximum_poll: Option<u64>,
    queue: Option<u64>,
    execution: Option<u64>,
}

#[derive(Clone)]
struct Selection {
    worker_index: usize,
    task: Option<TaskKey>,
}

#[derive(Clone)]
enum GroupDetail {
    Asynchronous(AsynchronousTaskGroupSummary),
    Blocking(BlockingTaskGroupSummary),
}

pub(super) fn runtime_count(snapshot: &CapturedSnapshot) -> usize {
    snapshot.model().runtime().runtimes().len()
}

pub(super) fn total(snapshot: &CapturedSnapshot, view: RuntimeViewState, section: RuntimeSectionFocus) -> usize {
    let Some(runtime) = selected_runtime(snapshot, view) else {
        return 0;
    };
    let workers = workers(runtime, view.focus);
    if section == RuntimeSectionFocus::Workers {
        return workers.count();
    }
    let Some(worker) = sorted_workers(snapshot, runtime, view).get(worker_selected(view)).copied() else {
        return 0;
    };
    let groups = groups(worker, view.focus);
    if section == RuntimeSectionFocus::TaskTypes {
        return groups.count();
    }
    sorted_groups(worker, view)
        .get(group_selected(view))
        .map_or(0, |group| group.tasks().len())
}

#[expect(
    clippy::too_many_lines,
    clippy::collapsible_if,
    reason = "one render transaction keeps five panels and their caches consistent; the separate empty-area gate has a precise Gamma equivalence"
)]
pub(super) fn draw(
    frame: &mut ratatui::Frame<'_>,
    mouse: &MouseRows,
    areas: [Rect; 5],
    snapshot: Option<&CapturedSnapshot>,
    unavailable: Option<&str>,
    view: RuntimeViewState,
) {
    // #[gamma::skip(cond.always_false, reason = "All downstream Ratatui widgets and mouse registrations are no-ops when every rectangle is empty.")]
    if areas.iter().all(|area| area.is_empty()) {
        return;
    }
    let Some(snapshot) = snapshot else {
        for area in areas {
            grid::draw_message(frame, area, " Runtime ".into(), unavailable.unwrap_or("Capture a snapshot."), false);
        }
        return;
    };
    let Some(runtime) = selected_runtime(snapshot, view) else {
        for area in areas {
            grid::draw_message(frame, area, " Runtime ".into(), "No runtimes are retained in this capture.", false);
        }
        return;
    };
    let runtime_id = runtime.id().get();
    let mut queries = snapshot.ui.runtime.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let worker_index = {
        let page = load_workers(&mut queries.workers, snapshot, runtime, view);
        let selected = page.selected(worker_selected(view)).map(|row| row.worker_index);
        // #[gamma::skip(cond.always_true, reason = "Rendering the workers panel into an empty rectangle has no visible or mouse-routing effect.")]
        if !areas[0].is_empty() {
            let [tabs, table] = Layout::vertical([
                Constraint::Length(1),
                // #[gamma::skip(literal.int_increment, reason = "The sole Min constraint receives all remaining vertical space for either lower bound.")]
                Constraint::Min(0),
            ])
            .areas(areas[0]);
            let runtimes = snapshot.model().runtime().runtimes();
            let label = if runtimes.len() > 1 {
                format!(
                    "Runtime: {} (#{}) [{}/{}] · [/] select",
                    runtime.name(),
                    runtime.id().get(),
                    view.runtime_selected.min(runtimes.len() - 1) + 1,
                    runtimes.len()
                )
            } else {
                format!("Runtime: {} (#{})", runtime.name(), runtime.id().get())
            };
            // #[gamma::skip(expr.decrement, reason = "Either overflow fallback lies outside the u16 terminal rectangle and is clipped identically.")]
            let offset = u16::try_from(label.chars().count() + 3).unwrap_or(u16::MAX);
            frame.render_widget(
                Paragraph::new(Line::from(vec![
                    Span::raw(label),
                    Span::raw(" | "),
                    Span::styled(
                        "Async workers",
                        table_ui::selection_style(view.focus == RuntimeWorkersFocus::Asynchronous),
                    ),
                    Span::raw(" | "),
                    Span::styled(
                        "Blocking workers",
                        table_ui::selection_style(view.focus == RuntimeWorkersFocus::Blocking),
                    ),
                ])),
                tabs,
            );
            mouse.register_tab(
                Rect::new(tabs.x.saturating_add(offset), tabs.y, 13, tabs.height).intersection(tabs),
                ListTarget::AsynchronousWorkersTab,
            );
            mouse.register_tab(
                Rect::new(tabs.x.saturating_add(offset).saturating_add(16), tabs.y, 16, tabs.height).intersection(tabs),
                ListTarget::BlockingWorkersTab,
            );
            let columns = worker_columns(view.focus, table.width >= 145, table.width);
            let (sort, descending) = match view.focus {
                RuntimeWorkersFocus::Asynchronous => (view.asynchronous_worker_sort, view.asynchronous_worker_descending),
                RuntimeWorkersFocus::Blocking => (view.blocking_worker_sort, view.blocking_worker_descending),
            };
            let sort_index = columns
                .iter()
                .position(|column| column.target == ListTarget::RuntimeWorkerHeader(view.focus, sort))
                .unwrap_or(0);
            let live = runtime
                .workers()
                .iter()
                .flat_map(seismograph_model::runtime::Worker::task_groups)
                .filter(|group| match view.focus {
                    RuntimeWorkersFocus::Asynchronous => group.kind() == &TaskKind::Asynchronous,
                    RuntimeWorkersFocus::Blocking => group.kind() == &TaskKind::Blocking,
                })
                .fold(0_u64, |total, group| total.saturating_add(group.summary().outcomes.active));
            grid::draw(
                frame,
                mouse,
                table,
                &page,
                Presentation {
                    title: match view.focus {
                        RuntimeWorkersFocus::Asynchronous => " Async Workers ",
                        RuntimeWorkersFocus::Blocking => " Blocking Workers ",
                    }
                    .into(),
                    context: format!(" · {} live tasks", format_count(live)),
                    detail: None,
                    empty: "No workers are present in this capture.",
                    columns: &columns,
                    sort: sort_index,
                    descending,
                    selected: worker_selected(view),
                    focused: view.section == RuntimeSectionFocus::Workers,
                    target: match view.focus {
                        RuntimeWorkersFocus::Asynchronous => ListTarget::AsynchronousWorkers,
                        RuntimeWorkersFocus::Blocking => ListTarget::BlockingWorkers,
                    },
                    style: worker_style(view.focus, table.width),
                },
            );
        }
        selected
    };
    // #[gamma::skip(cond.always_true, reason = "Eagerly refreshing the hidden worker-detail cache produces the same later visible summary.")]
    if !areas[1].is_empty() {
        let selected = worker_index.map(|index| (runtime_id, index));
        if queries.worker_detail.as_ref().map(|(key, _)| *key) != selected {
            queries.worker_detail = selected.map(|key| {
                let worker = &runtime.workers()[key.1];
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
                blocking.queue_time = duration_summary(worker.task_groups().iter().flat_map(TaskGroup::queue_delays).copied());
                blocking.execution_time = duration_summary(worker.task_groups().iter().flat_map(TaskGroup::execution_durations).copied());
                let thread_name = worker
                    .thread_id()
                    .and_then(|thread| snapshot.model().threads().get(thread))
                    .and_then(seismograph_model::threads::Thread::name)
                    .unwrap_or_default()
                    .to_owned();
                // #[gamma::skip(expr.decrement, reason = "The task count comes from an in-memory collection and therefore cannot exceed usize::MAX.")]
                let observed_tasks = usize::try_from(worker.summary().tasks).unwrap_or(usize::MAX);
                (
                    key,
                    RuntimeWorkerSummary {
                        runtime_id: runtime.id().get(),
                        runtime_name: runtime.name().into(),
                        role: format!("{:?}", worker.kind()),
                        state: worker.state().map_or_else(|| "Unknown".into(), |state| format!("{state:?}")),
                        thread_id: worker.thread_id().map(seismograph::recorder::thread::ThreadId::get),
                        thread_name,
                        current_task: worker.current_task().map(TaskId::get),
                        park_events: worker.summary().parks,
                        unpark_events: worker.summary().unparks,
                        observed_tasks,
                        task_types: worker.task_groups().len(),
                        metrics,
                        blocking,
                        scheduling_time: duration_summary(worker.task_groups().iter().flat_map(TaskGroup::scheduling_delays).copied()),
                        scheduling_samples: scheduling,
                        ready_time: duration_summary(worker.task_groups().iter().flat_map(TaskGroup::scheduling_delays).copied()),
                        window,
                    },
                )
            });
        }
        super::ui::runtime_ui::draw_worker_activity(
            frame,
            areas[1],
            queries.worker_detail.as_ref().map(|(_, worker)| worker),
            view.focus,
        );
    }
    let Some(worker_index) = worker_index else {
        for area in areas.into_iter().skip(2) {
            grid::draw_message(frame, area, " Runtime ".into(), "Select a worker.", false);
        }
        return;
    };
    let worker = &runtime.workers()[worker_index];
    let group_index = {
        let page = load_groups(&mut queries.groups, runtime, worker, view);
        let selected = page.selected(group_selected(view)).map(|row| row.group_index);
        // #[gamma::skip(cond.always_true, reason = "Rendering the task-type panel into an empty rectangle has no visible or mouse-routing effect.")]
        if !areas[2].is_empty() {
            let area = areas[2];
            let blocking = view.focus == RuntimeWorkersFocus::Blocking;
            let columns = group_columns(blocking, area.width >= 145);
            let sort = columns
                .iter()
                .position(|column| column.target == ListTarget::RuntimeTaskTypeHeader(view.task_type_sort))
                .unwrap_or(0);
            let total = worker
                .task_groups()
                .iter()
                .filter(|group| group.kind() == if blocking { &TaskKind::Blocking } else { &TaskKind::Asynchronous })
                .fold(0_u64, |value, group| value.saturating_add(group.summary().tasks));
            grid::draw(
                frame,
                mouse,
                area,
                &page,
                Presentation {
                    title: format!(
                        " {} Task Types · {} ",
                        if blocking { "Blocking" } else { "Async" },
                        worker
                            .key()
                            .thread_id()
                            .map_or_else(|| "unassigned".into(), |_| worker_display_name(snapshot, worker))
                    ),
                    context: format!(
                        " · {} spawned{}",
                        format_count(total),
                        if blocking {
                            format!(" · {} unclassified", format_count(runtime.summary().unknown_tasks))
                        } else {
                            String::new()
                        }
                    ),
                    detail: None,
                    empty: "No task types are retained in this capture.",
                    columns: &columns,
                    sort,
                    descending: view.task_type_sort_descending,
                    selected: group_selected(view),
                    focused: view.section == RuntimeSectionFocus::TaskTypes,
                    target: if blocking {
                        ListTarget::BlockingTaskGroups
                    } else {
                        ListTarget::AsynchronousTaskGroups
                    },
                    style: group_style(blocking, area.width >= 145),
                },
            );
        }
        selected
    };
    let Some(group_index) = group_index else {
        // #[gamma::skip(cond.always_true, reason = "Rendering this selection message into an empty rectangle is a no-op.")]
        if !areas[3].is_empty() {
            grid::draw_message(frame, areas[3], " Tasks ".into(), "Select a task type.", false);
        }
        // #[gamma::skip(cond.always_true, reason = "Rendering this selection message into an empty rectangle is a no-op.")]
        if !areas[4].is_empty() {
            grid::draw_message(frame, areas[4], " Task Type Details ".into(), "Select a task type.", false);
        }
        return;
    };
    let group = &worker.task_groups()[group_index];
    // #[gamma::skip(cond.always_true, reason = "Rendering the task panel into an empty rectangle has no visible or mouse-routing effect.")]
    if !areas[3].is_empty() {
        let page = load_tasks(&mut queries.tasks, snapshot, runtime, worker, group, view);
        let area = areas[3];
        let blocking = view.focus == RuntimeWorkersFocus::Blocking;
        let columns = vec![
            task_column(
                "Task",
                if area.width >= 100 { 21 } else { 8 },
                RuntimeTaskRowSort::Task,
                task_id,
                Alignment::Left,
            ),
            task_column("State", 11, RuntimeTaskRowSort::State, task_state_row, Alignment::Left),
            task_column("Ops", 7, RuntimeTaskRowSort::Operations, task_operations, Alignment::Right),
            task_column(
                if blocking { "Queue" } else { "Polls" },
                12,
                if blocking {
                    RuntimeTaskRowSort::Queue
                } else {
                    RuntimeTaskRowSort::Polls
                },
                if blocking { task_queue } else { task_polls },
                Alignment::Right,
            ),
            task_column(
                if blocking { "Execution" } else { "Max poll" },
                12,
                if blocking {
                    RuntimeTaskRowSort::Execution
                } else {
                    RuntimeTaskRowSort::MaximumPoll
                },
                if blocking { task_execution } else { task_maximum_poll },
                Alignment::Right,
            ),
        ];
        let sort = columns
            .iter()
            .position(|column| column.target == ListTarget::RuntimeTaskHeader(view.task_sort))
            .unwrap_or_default();
        grid::draw(
            frame,
            mouse,
            area,
            &page,
            Presentation {
                title: " Tasks ".into(),
                context: String::new(),
                detail: None,
                // #[gamma::skip(literal.str_to_empty, literal.str_to_xyzzy, reason = "A retained TaskGroup is constructed from at least one task, so this empty-state text is unreachable.")]
                empty: "No tasks are retained in this group.",
                columns: &columns,
                sort,
                descending: view.task_sort_descending,
                selected: view.task_selected,
                focused: view.section == RuntimeSectionFocus::GroupTasks,
                target: ListTarget::RuntimeGroupTasks,
                style: task_style,
            },
        );
    }
    // #[gamma::skip(cond.always_true, reason = "Eagerly preparing a hidden immutable group detail changes neither later output nor cache identity.")]
    if !areas[4].is_empty() {
        if view.group_selected_explicitly && view.detail_mode == RuntimeDetailMode::Group {
            let key = (runtime_id, worker_index, group_index);
            // #[gamma::skip(cond.always_true, reason = "Recomputing the same immutable group summary changes neither rendered output nor cache identity.")]
            if queries.group_detail.as_ref().is_none_or(|(selected, _)| *selected != key) {
                queries.group_detail = Some((key, group_detail(group)));
            }
            match &queries.group_detail.as_ref().expect("selected group detail was stored").1 {
                GroupDetail::Asynchronous(group) => {
                    super::ui::runtime_group_ui::draw_async_statistics(frame, areas[4], Some(group), true, view.activity_scroll);
                }
                GroupDetail::Blocking(group) => super::ui::runtime_group_ui::draw_blocking_statistics(
                    frame,
                    areas[4],
                    Some(group),
                    view.group_histogram,
                    true,
                    view.activity_scroll,
                ),
            }
        }
    }
}

fn selected_runtime(snapshot: &CapturedSnapshot, view: RuntimeViewState) -> Option<&seismograph_model::runtime::Runtime> {
    let runtimes = snapshot.model().runtime().runtimes();
    runtimes.get(view.runtime_selected.min(runtimes.len().saturating_sub(1)))
}

fn workers(runtime: &seismograph_model::runtime::Runtime, focus: RuntimeWorkersFocus) -> impl DoubleEndedIterator<Item = &Worker> {
    runtime.workers().iter().filter(move |worker| match focus {
        RuntimeWorkersFocus::Asynchronous => !is_blocking(worker),
        RuntimeWorkersFocus::Blocking => is_blocking(worker),
    })
}

fn is_blocking(worker: &Worker) -> bool {
    worker.kind() == &WorkerKind::Blocking || worker.summary().executions != 0
}

fn groups(worker: &Worker, focus: RuntimeWorkersFocus) -> impl DoubleEndedIterator<Item = &TaskGroup> {
    worker.task_groups().iter().filter(move |group| match focus {
        RuntimeWorkersFocus::Asynchronous => group.kind() == &TaskKind::Asynchronous,
        RuntimeWorkersFocus::Blocking => group.kind() == &TaskKind::Blocking,
    })
}

fn worker_selected(view: RuntimeViewState) -> usize {
    match view.focus {
        RuntimeWorkersFocus::Asynchronous => view.asynchronous_selected,
        RuntimeWorkersFocus::Blocking => view.blocking_selected,
    }
}

fn group_selected(view: RuntimeViewState) -> usize {
    match view.focus {
        RuntimeWorkersFocus::Asynchronous => view.asynchronous_task_selected,
        RuntimeWorkersFocus::Blocking => view.blocking_task_selected,
    }
}

fn load_workers<'a>(
    grid: &'a mut Grid<WorkerRow>,
    snapshot: &CapturedSnapshot,
    runtime: &seismograph_model::runtime::Runtime,
    view: RuntimeViewState,
) -> Page<'a, WorkerRow> {
    // #[gamma::skip(expr.increment, relational.eq_to_ne, reason = "Both encodings remain a one-to-one cache identity for the two worker-focus variants.")]
    let focus_key = u64::from(view.focus == RuntimeWorkersFocus::Blocking);
    let source = Source::pair(runtime.id().get(), focus_key);
    let (sort, descending) = match view.focus {
        RuntimeWorkersFocus::Asynchronous => (view.asynchronous_worker_sort, view.asynchronous_worker_descending),
        RuntimeWorkersFocus::Blocking => (view.blocking_worker_sort, view.blocking_worker_descending),
    };
    let sort_key = worker_sort_index(sort);
    grid.load(
        source,
        // #[gamma::skip(expr.increment, reason = "Adding one to every dense sort discriminant preserves all cache-key equality distinctions.")]
        sort_key,
        descending,
        || {
            runtime
                .workers()
                .iter()
                .enumerate()
                .filter(|(_, worker)| match view.focus {
                    RuntimeWorkersFocus::Asynchronous => !is_blocking(worker),
                    RuntimeWorkersFocus::Blocking => is_blocking(worker),
                })
                .map(|(worker_index, worker)| worker_row_with_snapshot(snapshot, worker_index, worker))
                .collect()
        },
        |left, right| compare_workers(left, right, sort, descending),
        worker_selected(view),
    )
}

fn worker_row(worker_index: usize, worker: &Worker) -> WorkerRow {
    let summary = worker.summary();
    let outcomes = worker
        .task_groups()
        .iter()
        .flat_map(|group| group.tasks())
        .filter(|task| {
            task.execution()
                .is_some_and(|execution| Some(execution.worker()) == worker.key().thread_id())
        })
        .fold(TaskOutcomeSummary::default(), |mut outcomes, task| {
            observe_outcome(&mut outcomes, task.state());
            outcomes
        });
    WorkerRow {
        worker_index,
        thread_id: worker.key().thread_id().map(ThreadId::get),
        display_name: worker
            .key()
            .thread_id()
            .map_or_else(String::new, |thread| format!("#{}", thread.get())),
        state: worker.state().map_or_else(|| "Unknown".into(), |state| format!("{state:?}")),
        task_types: summary.task_groups,
        tasks: summary.tasks,
        polls: summary.polls,
        parks: summary.parks,
        unparks: summary.unparks,
        median_poll: summary.poll_time.median.map(duration_nanos),
        maximum_poll: summary.poll_time.maximum.map(duration_nanos),
        average_scheduling: summary.scheduling_time.mean.map(duration_nanos),
        maximum_scheduling: summary.scheduling_time.maximum.map(duration_nanos),
        scheduling_samples: summary.scheduling_time.samples,
        runs: summary.executions,
        succeeded: outcomes.completed,
        canceled: outcomes.canceled,
        panicked: outcomes.panicked,
        average_queue: summary.queue_time.mean.map(duration_nanos),
        maximum_queue: summary.queue_time.maximum.map(duration_nanos),
        average_execution: summary.execution_time.mean.map(duration_nanos),
        maximum_execution: summary.execution_time.maximum.map(duration_nanos),
    }
}

fn worker_row_with_snapshot(snapshot: &CapturedSnapshot, worker_index: usize, worker: &Worker) -> WorkerRow {
    let mut row = worker_row(worker_index, worker);
    row.display_name = worker_display_name(snapshot, worker);
    row
}

fn worker_display_name(snapshot: &CapturedSnapshot, worker: &Worker) -> String {
    worker
        .thread_id()
        .and_then(|thread| snapshot.model().threads().get(thread))
        .and_then(seismograph_model::threads::Thread::name)
        .map_or_else(
            || {
                worker
                    .thread_id()
                    .map_or_else(|| "unassigned".into(), |thread| format!("#{}", thread.get()))
            },
            str::to_owned,
        )
}

fn trim_leading_zeros(digits: &[u8]) -> &[u8] {
    digits
        .iter()
        .position(|&byte| byte != b'0')
        .map_or(&[][..], |index| &digits[index..])
}

fn compare_natural(left: &str, right: &str) -> Ordering {
    let left_chunks = left
        .as_bytes()
        .chunk_by(|first, second| first.is_ascii_digit() && second.is_ascii_digit());
    let right_chunks = right
        .as_bytes()
        .chunk_by(|first, second| first.is_ascii_digit() && second.is_ascii_digit());

    for (left_chunk, right_chunk) in left_chunks.zip(right_chunks) {
        let ordering = if left_chunk[0].is_ascii_digit() && right_chunk[0].is_ascii_digit() {
            let left_trimmed = trim_leading_zeros(left_chunk);
            let right_trimmed = trim_leading_zeros(right_chunk);
            left_trimmed
                .len()
                .cmp(&right_trimmed.len())
                .then_with(|| left_trimmed.cmp(right_trimmed))
                .then_with(|| left_chunk.len().cmp(&right_chunk.len()))
        } else {
            left_chunk.cmp(right_chunk)
        };
        if ordering != Ordering::Equal {
            return ordering;
        }
    }

    left.len().cmp(&right.len())
}

fn compare_workers(left: &WorkerRow, right: &WorkerRow, sort: RuntimeWorkerSort, descending: bool) -> Ordering {
    let ordering = match sort {
        RuntimeWorkerSort::ThreadId => compare_natural(&left.display_name, &right.display_name),
        RuntimeWorkerSort::State => left.state.cmp(&right.state),
        RuntimeWorkerSort::Types => left.task_types.cmp(&right.task_types),
        RuntimeWorkerSort::Tasks => left.tasks.cmp(&right.tasks),
        RuntimeWorkerSort::Polls => left.polls.cmp(&right.polls),
        RuntimeWorkerSort::Parks => left.parks.cmp(&right.parks),
        RuntimeWorkerSort::Unparks => left.unparks.cmp(&right.unparks),
        RuntimeWorkerSort::MedianPoll => optional(left.median_poll, right.median_poll),
        RuntimeWorkerSort::MaxPoll => optional(left.maximum_poll, right.maximum_poll),
        RuntimeWorkerSort::AverageScheduling => optional(left.average_scheduling, right.average_scheduling),
        RuntimeWorkerSort::MaximumScheduling => optional(left.maximum_scheduling, right.maximum_scheduling),
        RuntimeWorkerSort::Runs => left.runs.cmp(&right.runs),
        RuntimeWorkerSort::Succeeded => left.succeeded.cmp(&right.succeeded),
        RuntimeWorkerSort::Canceled => left.canceled.cmp(&right.canceled),
        RuntimeWorkerSort::Panicked => left.panicked.cmp(&right.panicked),
        RuntimeWorkerSort::AverageQueue => optional(left.average_queue, right.average_queue),
        RuntimeWorkerSort::MaximumQueue => optional(left.maximum_queue, right.maximum_queue),
        RuntimeWorkerSort::AverageExecution => optional(left.average_execution, right.average_execution),
        RuntimeWorkerSort::MaximumExecution => optional(left.maximum_execution, right.maximum_execution),
    };
    directed(ordering, descending).then_with(|| left.thread_id.cmp(&right.thread_id))
}

fn sorted_workers<'a>(
    snapshot: &CapturedSnapshot,
    runtime: &'a seismograph_model::runtime::Runtime,
    view: RuntimeViewState,
) -> Vec<&'a Worker> {
    let mut keyed = workers(runtime, view.focus)
        // #[gamma::skip(literal.int_increment, reason = "compare_workers does not inspect worker_index, so either placeholder has identical ordering.")]
        .map(|worker| (worker_row_with_snapshot(snapshot, 0, worker), worker))
        .collect::<Vec<_>>();
    let (sort, descending) = match view.focus {
        RuntimeWorkersFocus::Asynchronous => (view.asynchronous_worker_sort, view.asynchronous_worker_descending),
        RuntimeWorkersFocus::Blocking => (view.blocking_worker_sort, view.blocking_worker_descending),
    };
    keyed.sort_unstable_by(|(left, _), (right, _)| compare_workers(left, right, sort, descending));
    keyed.into_iter().map(|(_, worker)| worker).collect()
}

fn load_groups<'a>(
    grid: &'a mut Grid<GroupRow>,
    runtime: &seismograph_model::runtime::Runtime,
    worker: &Worker,
    view: RuntimeViewState,
) -> Page<'a, GroupRow> {
    let source = Source::with_options(runtime.id().get(), worker.key().thread_id().map(ThreadId::get), None, {
        // #[gamma::skip(expr.increment, relational.eq_to_ne, reason = "Both encodings remain a one-to-one cache identity for the two task-kind focus variants.")]
        u64::from(view.focus == RuntimeWorkersFocus::Blocking)
    });
    let sort_key = task_type_sort_index(view.task_type_sort);
    grid.load(
        source,
        // #[gamma::skip(expr.decrement, expr.increment, reason = "A uniform offset of the dense sort discriminants preserves every cache-key equality distinction.")]
        sort_key,
        view.task_type_sort_descending,
        || {
            worker
                .task_groups()
                .iter()
                .enumerate()
                .filter(|(_, group)| match view.focus {
                    RuntimeWorkersFocus::Asynchronous => group.kind() == &TaskKind::Asynchronous,
                    RuntimeWorkersFocus::Blocking => group.kind() == &TaskKind::Blocking,
                })
                .map(|(group_index, group)| group_row(group_index, group))
                .collect()
        },
        |left, right| compare_groups(left, right, view.task_type_sort, view.task_type_sort_descending),
        group_selected(view),
    )
}

fn group_row(group_index: usize, group: &TaskGroup) -> GroupRow {
    let summary = group.summary();
    let (wait, duration) = if group.kind() == &TaskKind::Blocking {
        (&summary.queue_time, &summary.execution_time)
    } else {
        (&summary.scheduling_time, &summary.poll_time)
    };
    GroupRow {
        group_index,
        descriptor: group.type_descriptor().map(TypeDescriptorId::get),
        location: group.location().map(location),
        body_size: group.body_size(),
        tasks: summary.tasks,
        active: summary.outcomes.active,
        polls_or_runs: if group.kind() == &TaskKind::Blocking {
            summary.executions
        } else {
            summary.polls
        },
        average_wait: wait.mean.map(duration_nanos),
        maximum_wait: wait.maximum.map(duration_nanos),
        wait_samples: wait.samples,
        average_duration: duration.mean.map(duration_nanos),
        maximum_duration: duration.maximum.map(duration_nanos),
    }
}

fn compare_groups(left: &GroupRow, right: &GroupRow, sort: RuntimeTaskTypeSort, descending: bool) -> Ordering {
    let ordering = match sort {
        RuntimeTaskTypeSort::SpawnedAt => left.location.cmp(&right.location),
        RuntimeTaskTypeSort::BodySize => optional(left.body_size, right.body_size),
        RuntimeTaskTypeSort::Total => left.tasks.cmp(&right.tasks),
        RuntimeTaskTypeSort::Live => left.active.cmp(&right.active),
        RuntimeTaskTypeSort::PollsOrRuns => left.polls_or_runs.cmp(&right.polls_or_runs),
        RuntimeTaskTypeSort::AverageReadyOrQueue => optional(left.average_wait, right.average_wait),
        RuntimeTaskTypeSort::MaximumReadyOrQueue => optional(left.maximum_wait, right.maximum_wait),
        RuntimeTaskTypeSort::AverageDuration => optional(left.average_duration, right.average_duration),
        RuntimeTaskTypeSort::MaximumDuration => optional(left.maximum_duration, right.maximum_duration),
    };
    directed(ordering, descending).then_with(|| left.descriptor.cmp(&right.descriptor))
}

fn sorted_groups(worker: &Worker, view: RuntimeViewState) -> Vec<&TaskGroup> {
    let mut groups = groups(worker, view.focus).collect::<Vec<_>>();
    groups.sort_unstable_by(|left, right| {
        // #[gamma::skip(literal.int_increment, reason = "compare_groups does not inspect group_index, so either placeholder has identical ordering.")]
        let left = group_row(0, left);
        // #[gamma::skip(literal.int_increment, reason = "compare_groups does not inspect group_index, so either placeholder has identical ordering.")]
        let right = group_row(0, right);
        compare_groups(&left, &right, view.task_type_sort, view.task_type_sort_descending)
    });
    groups
}

fn load_tasks<'a>(
    grid: &'a mut Grid<TaskRow>,
    snapshot: &CapturedSnapshot,
    runtime: &seismograph_model::runtime::Runtime,
    worker: &Worker,
    group: &TaskGroup,
    view: RuntimeViewState,
) -> Page<'a, TaskRow> {
    let source = Source::with_options(
        runtime.id().get(),
        worker.key().thread_id().map(ThreadId::get),
        group.type_descriptor().map(TypeDescriptorId::get),
        {
            // #[gamma::skip(expr.increment, relational.eq_to_ne, reason = "Both encodings remain a one-to-one cache identity for the two task kinds.")]
            u64::from(group.kind() == &TaskKind::Blocking)
        },
    );
    let sort_key = task_sort_index(view.task_sort);
    grid.load(
        source,
        // #[gamma::skip(expr.increment, reason = "Adding one to every dense sort discriminant preserves all cache-key equality distinctions.")]
        sort_key,
        view.task_sort_descending,
        || {
            group
                .tasks()
                .map(|task| task_row(snapshot, task, worker.key().thread_id()))
                .collect()
        },
        |left, right| compare_tasks(left, right, view.task_sort, view.task_sort_descending),
        view.task_selected,
    )
}

fn task_row(snapshot: &CapturedSnapshot, task: &Task, worker: Option<ThreadId>) -> TaskRow {
    let local_polls = task.polls().iter().filter(|poll| Some(poll.worker()) == worker).collect::<Vec<_>>();
    let execution = task.execution().filter(|execution| Some(execution.worker()) == worker);
    // #[gamma::skip(expr.decrement, reason = "A Vec length always fits in u64 on every supported Rust target, so this fallback is unreachable.")]
    let polls = u64::try_from(local_polls.len()).unwrap_or(u64::MAX);
    TaskRow {
        key: task.key().clone(),
        state: task_state(task.state()).into(),
        operations: snapshot
            .model()
            .task_history()
            .task(task.key())
            .map_or(0, seismograph_model::task_history::TaskHistory::events),
        polls,
        maximum_poll: local_polls.iter().map(|poll| duration_nanos(poll.duration())).max(),
        queue: execution.map(|execution| duration_nanos(execution.queue_delay())),
        execution: execution.map(|execution| duration_nanos(execution.duration())),
    }
}

fn compare_tasks(left: &TaskRow, right: &TaskRow, sort: RuntimeTaskRowSort, descending: bool) -> Ordering {
    let ordering = match sort {
        RuntimeTaskRowSort::Task => left.key.task_id().cmp(&right.key.task_id()),
        RuntimeTaskRowSort::State => left.state.cmp(&right.state),
        RuntimeTaskRowSort::Operations => left.operations.cmp(&right.operations),
        RuntimeTaskRowSort::Polls => left.polls.cmp(&right.polls),
        RuntimeTaskRowSort::MaximumPoll => optional(left.maximum_poll, right.maximum_poll),
        RuntimeTaskRowSort::Queue => optional(left.queue, right.queue),
        RuntimeTaskRowSort::Execution => optional(left.execution, right.execution),
    };
    directed(ordering, descending).then_with(|| left.key.task_id().cmp(&right.key.task_id()))
}

fn worker_columns(focus: RuntimeWorkersFocus, wide: bool, width: u16) -> Vec<Column<WorkerRow>> {
    let mut definition = match (focus, wide, width >= 95) {
        (RuntimeWorkersFocus::Asynchronous, true, _) => vec![
            worker_column("Thread", 18, RuntimeWorkerSort::ThreadId, worker_display_name_row),
            worker_column("State", 9, RuntimeWorkerSort::State, worker_state),
            worker_column("Types", 5, RuntimeWorkerSort::Types, worker_types),
            worker_column("Tasks", 6, RuntimeWorkerSort::Tasks, worker_tasks),
            worker_column("Polls", 8, RuntimeWorkerSort::Polls, worker_polls),
            worker_column("Parks", 7, RuntimeWorkerSort::Parks, worker_parks),
            worker_column("Unparks", 9, RuntimeWorkerSort::Unparks, worker_unparks),
            worker_column("Median poll", 12, RuntimeWorkerSort::MedianPoll, worker_median_poll),
            worker_column("Max poll", 12, RuntimeWorkerSort::MaxPoll, worker_maximum_poll),
            worker_column("Avg sched", 12, RuntimeWorkerSort::AverageScheduling, worker_average_scheduling),
            worker_column("Max sched", 12, RuntimeWorkerSort::MaximumScheduling, worker_maximum_scheduling),
        ],
        (RuntimeWorkersFocus::Asynchronous, false, true) => vec![
            worker_column("Thread", 18, RuntimeWorkerSort::ThreadId, worker_display_name_row),
            worker_column("State", 8, RuntimeWorkerSort::State, worker_state),
            worker_column("Types", 4, RuntimeWorkerSort::Types, worker_types),
            worker_column("Tasks", 5, RuntimeWorkerSort::Tasks, worker_tasks),
            worker_column("Polls", 6, RuntimeWorkerSort::Polls, worker_polls),
            worker_column("Max poll", 10, RuntimeWorkerSort::MaxPoll, worker_maximum_poll),
            worker_column("Avg sched", 10, RuntimeWorkerSort::AverageScheduling, worker_average_scheduling),
            worker_column("Max sched", 10, RuntimeWorkerSort::MaximumScheduling, worker_maximum_scheduling),
        ],
        (RuntimeWorkersFocus::Asynchronous, false, false) => vec![
            worker_column("Thread", 18, RuntimeWorkerSort::ThreadId, worker_display_name_row),
            worker_column("Polls", 6, RuntimeWorkerSort::Polls, worker_polls),
            worker_column("Avg sched", 10, RuntimeWorkerSort::AverageScheduling, worker_average_scheduling),
            worker_column("Max sched", 10, RuntimeWorkerSort::MaximumScheduling, worker_maximum_scheduling),
        ],
        (RuntimeWorkersFocus::Blocking, true, _) => vec![
            worker_column("Thread", 18, RuntimeWorkerSort::ThreadId, worker_display_name_row),
            worker_column("State", 9, RuntimeWorkerSort::State, worker_state),
            worker_column("Types", 5, RuntimeWorkerSort::Types, worker_types),
            worker_column("Runs", 6, RuntimeWorkerSort::Runs, worker_runs),
            worker_column("Succeeded", 9, RuntimeWorkerSort::Succeeded, worker_succeeded),
            worker_column("Canceled", 8, RuntimeWorkerSort::Canceled, worker_canceled),
            worker_column("Panicked", 8, RuntimeWorkerSort::Panicked, worker_panicked),
            worker_column("Parks", 7, RuntimeWorkerSort::Parks, worker_parks),
            worker_column("Unparks", 9, RuntimeWorkerSort::Unparks, worker_unparks),
            worker_column("Avg queue", 12, RuntimeWorkerSort::AverageQueue, worker_average_queue),
            worker_column("Max queue", 12, RuntimeWorkerSort::MaximumQueue, worker_maximum_queue),
            worker_column("Avg exec", 12, RuntimeWorkerSort::AverageExecution, worker_average_execution),
            worker_column("Max exec", 12, RuntimeWorkerSort::MaximumExecution, worker_maximum_execution),
        ],
        (RuntimeWorkersFocus::Blocking, false, _) => vec![
            worker_column("Thread", 18, RuntimeWorkerSort::ThreadId, worker_display_name_row),
            worker_column("Types", 7, RuntimeWorkerSort::Types, worker_types),
            worker_column("Runs", 8, RuntimeWorkerSort::Runs, worker_runs),
            worker_column("Succeeded", 10, RuntimeWorkerSort::Succeeded, worker_succeeded),
            worker_column("Max queue", 12, RuntimeWorkerSort::MaximumQueue, worker_maximum_queue),
            worker_column("Max exec", 12, RuntimeWorkerSort::MaximumExecution, worker_maximum_execution),
        ],
    };
    for column in &mut definition {
        if let ListTarget::RuntimeWorkerHeader(_, sort) = column.target {
            column.target = ListTarget::RuntimeWorkerHeader(focus, sort);
        }
    }
    definition
}

fn worker_column(heading: &'static str, width: u16, sort: RuntimeWorkerSort, format: fn(&WorkerRow) -> String) -> Column<WorkerRow> {
    Column {
        heading,
        width,
        alignment: if sort == RuntimeWorkerSort::ThreadId || sort == RuntimeWorkerSort::State {
            Alignment::Left
        } else {
            Alignment::Right
        },
        sortable: true,
        format,
        target: ListTarget::RuntimeWorkerHeader(RuntimeWorkersFocus::Asynchronous, sort),
    }
}

fn group_columns(blocking: bool, wide: bool) -> Vec<Column<GroupRow>> {
    let mut columns = vec![
        group_column("Spawned at", 42, RuntimeTaskTypeSort::SpawnedAt, group_location, Alignment::Left),
        group_column(
            if blocking { "Closure B" } else { "Future B" },
            10,
            RuntimeTaskTypeSort::BodySize,
            group_body,
            Alignment::Right,
        ),
        group_column("Total", 8, RuntimeTaskTypeSort::Total, group_tasks, Alignment::Right),
        group_column("Live", 8, RuntimeTaskTypeSort::Live, group_active, Alignment::Right),
        group_column(
            if blocking { "Runs" } else { "Polls" },
            10,
            RuntimeTaskTypeSort::PollsOrRuns,
            group_polls,
            Alignment::Right,
        ),
    ];
    if wide {
        columns.extend([
            group_column(
                if blocking { "Avg queue" } else { "Avg sched" },
                12,
                RuntimeTaskTypeSort::AverageReadyOrQueue,
                group_average_wait,
                Alignment::Right,
            ),
            group_column(
                if blocking { "Max queue" } else { "Max sched" },
                12,
                RuntimeTaskTypeSort::MaximumReadyOrQueue,
                group_maximum_wait,
                Alignment::Right,
            ),
            group_column(
                if blocking { "Avg exec" } else { "Avg poll" },
                12,
                RuntimeTaskTypeSort::AverageDuration,
                group_average_duration,
                Alignment::Right,
            ),
        ]);
    } else if blocking {
        columns.push(group_column(
            "Max queue",
            12,
            RuntimeTaskTypeSort::MaximumReadyOrQueue,
            group_maximum_wait,
            Alignment::Right,
        ));
    }
    columns.push(group_column(
        if blocking { "Max exec" } else { "Max poll" },
        12,
        RuntimeTaskTypeSort::MaximumDuration,
        group_maximum_duration,
        Alignment::Right,
    ));
    columns
}

fn group_column(
    heading: &'static str,
    width: u16,
    sort: RuntimeTaskTypeSort,
    format: fn(&GroupRow) -> String,
    alignment: Alignment,
) -> Column<GroupRow> {
    Column {
        heading,
        width,
        alignment,
        sortable: true,
        format,
        target: ListTarget::RuntimeTaskTypeHeader(sort),
    }
}

fn task_column(
    heading: &'static str,
    width: u16,
    sort: RuntimeTaskRowSort,
    format: fn(&TaskRow) -> String,
    alignment: Alignment,
) -> Column<TaskRow> {
    Column {
        heading,
        width,
        alignment,
        sortable: true,
        format,
        target: ListTarget::RuntimeTaskHeader(sort),
    }
}

pub(super) fn detail_task(snapshot: &CapturedSnapshot, view: RuntimeViewState) -> Option<Arc<SelectedDetail>> {
    detail_task_visible(snapshot, view, true, true)
}

pub(super) fn detail_task_visible(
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
                let summary = task_summary(snapshot, parent_task, None, bool::default(), parent_task.location().is_none());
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

fn selected(queries: &mut Queries, snapshot: &CapturedSnapshot, view: RuntimeViewState) -> Option<Selection> {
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

pub(super) fn find_task(snapshot: &CapturedSnapshot, mut view: RuntimeViewState, task_id: u64) -> Result<RuntimeViewState, String> {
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
    // #[gamma::skip(try.propagate_to_unwrap, reason = "The selected worker's groups are built from these same retained tasks, kinds, and descriptors.")]
    let group_position = groups
        .iter()
        // #[gamma::skip(logical.and_remove_right, reason = "sorted_groups already filters every candidate to the task kind selected by focus.")]
        .position(|group| group.type_descriptor() == task.type_descriptor() && group.kind() == task.kind())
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

fn task_summary(snapshot: &CapturedSnapshot, task: &Task, worker: Option<ThreadId>, metrics: bool, hierarchy: bool) -> RuntimeTaskSummary {
    let execution = task.execution().filter(|execution| Some(execution.worker()) == worker);
    RuntimeTaskSummary {
        task_id: task.key().task_id().get(),
        runtime_id: task.key().runtime_id().get(),
        parent_id: task.parent().map(TaskId::get),
        type_descriptor_id: task.type_descriptor().map(TypeDescriptorId::get),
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
            queue_duration_nanos: execution.map(|execution| duration_nanos(execution.queue_delay())),
            execution_duration_nanos: execution.map(|execution| duration_nanos(execution.duration())),
        },
        spawned_at: task.location().map(location),
        spawn_stack: if hierarchy {
            task.spawn_stack()
                .map(|stack| format_stack(snapshot.model().capture(), &stack))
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

fn task_metrics(task: &Task, worker: Option<ThreadId>) -> ExecutionMetrics {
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
    if let Some(wait) = task.initial_queue_wait().filter(|wait| Some(wait.worker) == worker) {
        record_delay(wait.activated_at.ticks(), duration_nanos(wait.duration));
    }
    for poll in task.polls().iter().filter(|poll| Some(poll.worker()) == worker) {
        let interval = Interval {
            start: poll.started_at().ticks(),
            end: poll.finished_at().ticks(),
        };
        let scheduling = poll.scheduling_delay().map(duration_nanos);
        metrics.polls.push(interval);
        metrics.poll_samples.push(duration_nanos(poll.duration()));
        metrics.poll_executions.push(PollExecution {
            interval,
            scheduling_delay_nanos: scheduling,
            identity: Some(PollIdentity {
                thread_id: poll.id().thread_id().get(),
                finish_sequence: poll.id().finish_sequence().get(),
            }),
        });
        if let Some(delay) = scheduling {
            record_delay(interval.start, delay);
        }
    }
}

fn group_detail(group: &TaskGroup) -> GroupDetail {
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
            type_descriptor_id: group.type_descriptor().map(TypeDescriptorId::get),
            spawned_at: group.location().map(location),
            body_size_bytes: group.body_size(),
            outcomes,
            executions: summary.executions,
            queue_time: duration_summary(group.queue_delays().iter().copied()),
            execution_time: duration_summary(group.execution_durations().iter().copied()),
            queue_samples: group.queue_delays().iter().copied().map(duration_nanos).collect(),
            execution_samples: group.execution_durations().iter().copied().map(duration_nanos).collect(),
        })
    } else {
        GroupDetail::Asynchronous(AsynchronousTaskGroupSummary {
            type_descriptor_id: group.type_descriptor().map(TypeDescriptorId::get),
            spawned_at: group.location().map(location),
            body_size_bytes: group.body_size(),
            outcomes,
            polls: summary.polls,
            ready_time: duration_summary(group.scheduling_delays().iter().copied()),
            poll_time: duration_summary(group.poll_durations().iter().copied()),
            ready_samples: group.scheduling_delays().iter().copied().map(duration_nanos).collect(),
            poll_samples: group.poll_durations().iter().copied().map(duration_nanos).collect(),
        })
    }
}

fn duration_summary(samples: impl IntoIterator<Item = Duration>) -> DurationSummary {
    let samples = samples.into_iter().map(duration_nanos).collect::<Vec<_>>();
    // #[gamma::skip(expr.decrement, reason = "A Vec length always fits in u64 on every supported Rust target, so this fallback is unreachable.")]
    let sample_count = u64::try_from(samples.len()).unwrap_or(u64::MAX);
    DurationSummary {
        samples: sample_count,
        total_nanos: samples.iter().copied().fold(0, u64::saturating_add),
        max_nanos: samples.iter().copied().max(),
    }
}

fn observe_outcome(summary: &mut TaskOutcomeSummary, state: &TaskState) {
    summary.tasks = summary.tasks.saturating_add(1);
    match state {
        TaskState::Queued | TaskState::Running | TaskState::Waiting => summary.active = summary.active.saturating_add(1),
        TaskState::Completed => summary.completed = summary.completed.saturating_add(1),
        TaskState::Cancelled => summary.canceled = summary.canceled.saturating_add(1),
        TaskState::Panicked => summary.panicked = summary.panicked.saturating_add(1),
        _ => {}
    }
}

fn task_kind(kind: &TaskKind) -> RuntimeTaskKind {
    match kind {
        TaskKind::Asynchronous => RuntimeTaskKind::Asynchronous,
        TaskKind::Blocking => RuntimeTaskKind::Blocking,
        _ => RuntimeTaskKind::Unknown,
    }
}

fn task_state(state: &TaskState) -> &'static str {
    state.label()
}

fn location(location: &seismograph_model::runtime::TaskLocation) -> String {
    format!("{}:{}:{}", location.file(), location.line(), location.column())
}

fn format_stack(capture: &seismograph_model::Capture, stack: &seismograph_model::StackId) -> Vec<String> {
    capture
        .stack(stack)
        .unwrap_or_default()
        .iter()
        .map(|address| {
            capture.symbols().iter().find(|symbol| symbol.address == *address).map_or_else(
                || format!("0x{:x}", address.get()),
                |symbol| {
                    let name = symbol.name.as_deref().unwrap_or("<unknown>");
                    match (&symbol.filename, symbol.line, symbol.column) {
                        (Some(file), Some(line), Some(column)) => format!("{name} ({file}:{line}:{column})"),
                        (Some(file), Some(line), None) => format!("{name} ({file}:{line})"),
                        _ => name.to_owned(),
                    }
                },
            )
        })
        .collect()
}

fn extend_window(window: &mut Option<TimeWindow>, interval: Interval) {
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

fn duration_nanos(duration: Duration) -> u64 {
    u64::try_from(duration.as_nanos()).unwrap_or(u64::MAX)
}

fn directed(ordering: Ordering, descending: bool) -> Ordering {
    if descending { ordering.reverse() } else { ordering }
}

fn optional<T: Ord>(left: Option<T>, right: Option<T>) -> Ordering {
    match (left, right) {
        (Some(left), Some(right)) => left.cmp(&right),
        (Some(_), None) => Ordering::Less,
        (None, Some(_)) => Ordering::Greater,
        (None, None) => Ordering::Equal,
    }
}

fn number(value: u64) -> String {
    format_count(value)
}

fn optional_duration(value: Option<u64>) -> String {
    value.map_or_else(|| "-".into(), format_runtime_duration)
}

fn worker_display_name_row(row: &WorkerRow) -> String {
    if row.display_name.is_empty() {
        "unassigned".into()
    } else {
        row.display_name.clone()
    }
}
fn worker_state(row: &WorkerRow) -> String {
    row.state.clone()
}
fn worker_types(row: &WorkerRow) -> String {
    number(row.task_types)
}
fn worker_tasks(row: &WorkerRow) -> String {
    number(row.tasks)
}
fn worker_polls(row: &WorkerRow) -> String {
    number(row.polls)
}
fn worker_parks(row: &WorkerRow) -> String {
    number(row.parks)
}
fn worker_unparks(row: &WorkerRow) -> String {
    number(row.unparks)
}
fn worker_median_poll(row: &WorkerRow) -> String {
    optional_duration(row.median_poll)
}
fn worker_maximum_poll(row: &WorkerRow) -> String {
    optional_duration(row.maximum_poll)
}
fn worker_average_scheduling(row: &WorkerRow) -> String {
    optional_duration(row.average_scheduling)
}
fn worker_maximum_scheduling(row: &WorkerRow) -> String {
    optional_duration(row.maximum_scheduling)
}
fn worker_runs(row: &WorkerRow) -> String {
    number(row.runs)
}
fn worker_succeeded(row: &WorkerRow) -> String {
    number(row.succeeded)
}
fn worker_canceled(row: &WorkerRow) -> String {
    number(row.canceled)
}
fn worker_panicked(row: &WorkerRow) -> String {
    number(row.panicked)
}
fn worker_average_queue(row: &WorkerRow) -> String {
    optional_duration(row.average_queue)
}
fn worker_maximum_queue(row: &WorkerRow) -> String {
    optional_duration(row.maximum_queue)
}
fn worker_average_execution(row: &WorkerRow) -> String {
    optional_duration(row.average_execution)
}
fn worker_maximum_execution(row: &WorkerRow) -> String {
    optional_duration(row.maximum_execution)
}
fn worker_style(focus: RuntimeWorkersFocus, width: u16) -> fn(&WorkerRow, usize) -> Style {
    match (focus, width >= 145, width >= 95) {
        (RuntimeWorkersFocus::Asynchronous, true, _) => async_worker_style_wide,
        (RuntimeWorkersFocus::Asynchronous, false, true) => async_worker_style_medium,
        (RuntimeWorkersFocus::Asynchronous, false, false) => async_worker_style_narrow,
        (RuntimeWorkersFocus::Blocking, true, _) => blocking_worker_style_wide,
        (RuntimeWorkersFocus::Blocking, false, _) => blocking_worker_style_narrow,
    }
}

fn async_worker_style_wide(row: &WorkerRow, column: usize) -> Style {
    // #[gamma::skip(literal.int_increment, reason = "Any width at or above 145 selects the same asynchronous wide-column mapping.")]
    worker_hotspot_style(row, column, RuntimeWorkersFocus::Asynchronous, 145)
}

fn async_worker_style_medium(row: &WorkerRow, column: usize) -> Style {
    // #[gamma::skip(literal.int_increment, reason = "Widths 95 and 96 select the same asynchronous medium-column mapping.")]
    worker_hotspot_style(row, column, RuntimeWorkersFocus::Asynchronous, 95)
}

fn async_worker_style_narrow(row: &WorkerRow, column: usize) -> Style {
    // #[gamma::skip(literal.int_increment, reason = "Widths zero and one select the same asynchronous narrow-column mapping.")]
    worker_hotspot_style(row, column, RuntimeWorkersFocus::Asynchronous, 0)
}

fn blocking_worker_style_wide(row: &WorkerRow, column: usize) -> Style {
    // #[gamma::skip(literal.int_increment, reason = "Any width at or above 145 selects the same blocking wide-column mapping.")]
    worker_hotspot_style(row, column, RuntimeWorkersFocus::Blocking, 145)
}

fn blocking_worker_style_narrow(row: &WorkerRow, column: usize) -> Style {
    // #[gamma::skip(literal.int_increment, reason = "Widths zero and one select the same blocking narrow-column mapping.")]
    worker_hotspot_style(row, column, RuntimeWorkersFocus::Blocking, 0)
}

fn worker_hotspot_style(row: &WorkerRow, column: usize, focus: RuntimeWorkersFocus, width: u16) -> Style {
    let hot = worker_hotspot_columns(row, focus, width)
        .into_iter()
        .any(|(hotspot_column, active)| active && column == hotspot_column);
    if hot {
        Style::default().fg(Color::Yellow)
    } else {
        Style::default()
    }
}

fn worker_hotspot_columns(row: &WorkerRow, focus: RuntimeWorkersFocus, width: u16) -> [(usize, bool); 2] {
    let config = seismograph_model::hotspot::Config::default();
    let async_poll = row
        .maximum_poll
        .is_some_and(|value| config.is_long_async_poll(signed_duration(value), row.polls));
    let scheduling = row
        .maximum_scheduling
        .is_some_and(|value| config.is_long_async_poll(signed_duration(value), row.scheduling_samples));
    let blocking_queue = row
        .maximum_queue
        .is_some_and(|value| config.is_long_blocking_queue(signed_duration(value), row.runs));
    let blocking_execution = row
        .maximum_execution
        .is_some_and(|value| config.is_long_blocking_execution(signed_duration(value)));
    match (focus, width >= 145, width >= 95) {
        (RuntimeWorkersFocus::Asynchronous, true, _) => [(8, async_poll), (10, scheduling)],
        (RuntimeWorkersFocus::Asynchronous, false, true) => [(5, async_poll), (7, scheduling)],
        (RuntimeWorkersFocus::Asynchronous, false, false) => [(3, scheduling), (usize::MAX, false)],
        (RuntimeWorkersFocus::Blocking, true, _) => [(10, blocking_queue), (12, blocking_execution)],
        (RuntimeWorkersFocus::Blocking, false, _) => [(4, blocking_queue), (5, blocking_execution)],
    }
}

fn group_location(row: &GroupRow) -> String {
    row.location
        .clone()
        .unwrap_or_else(|| row.descriptor.map_or_else(|| "not retained".into(), |id| format!("#{id}")))
}
fn group_body(row: &GroupRow) -> String {
    row.body_size.map_or_else(|| "-".into(), |value| value.to_string())
}
fn group_tasks(row: &GroupRow) -> String {
    number(row.tasks)
}
fn group_active(row: &GroupRow) -> String {
    number(row.active)
}
fn group_polls(row: &GroupRow) -> String {
    number(row.polls_or_runs)
}
fn group_average_wait(row: &GroupRow) -> String {
    optional_duration(row.average_wait)
}
fn group_maximum_wait(row: &GroupRow) -> String {
    optional_duration(row.maximum_wait)
}
fn group_average_duration(row: &GroupRow) -> String {
    optional_duration(row.average_duration)
}
fn group_maximum_duration(row: &GroupRow) -> String {
    optional_duration(row.maximum_duration)
}
fn group_style(blocking: bool, wide: bool) -> fn(&GroupRow, usize) -> Style {
    match (blocking, wide) {
        (false, true) => async_group_style_wide,
        (false, false) => async_group_style_narrow,
        (true, true) => blocking_group_style_wide,
        (true, false) => blocking_group_style_narrow,
    }
}

fn async_group_style_wide(row: &GroupRow, column: usize) -> Style {
    group_hotspot_style(row, column, false, true)
}

fn async_group_style_narrow(row: &GroupRow, column: usize) -> Style {
    group_hotspot_style(row, column, false, false)
}

fn blocking_group_style_wide(row: &GroupRow, column: usize) -> Style {
    group_hotspot_style(row, column, true, true)
}

fn blocking_group_style_narrow(row: &GroupRow, column: usize) -> Style {
    group_hotspot_style(row, column, true, false)
}

fn group_hotspot_style(row: &GroupRow, column: usize, blocking: bool, wide: bool) -> Style {
    let hot = group_hotspot_columns(row, blocking, wide)
        .into_iter()
        .any(|(hotspot_column, active)| active && column == hotspot_column);
    if hot {
        Style::default().fg(Color::Yellow)
    } else {
        Style::default()
    }
}

fn group_hotspot_columns(row: &GroupRow, blocking: bool, wide: bool) -> [(usize, bool); 2] {
    let config = seismograph_model::hotspot::Config::default();
    let wait = row.maximum_wait.is_some_and(|value| {
        let duration = signed_duration(value);
        if blocking {
            config.is_long_blocking_queue(duration, row.polls_or_runs)
        } else {
            config.is_long_async_poll(duration, row.wait_samples)
        }
    });
    let duration = row.maximum_duration.is_some_and(|value| {
        let duration = signed_duration(value);
        if blocking {
            config.is_long_blocking_execution(duration)
        } else {
            config.is_long_async_poll(duration, row.polls_or_runs)
        }
    });
    match (blocking, wide) {
        (_, true) => [(6, wait), (8, duration)],
        (false, false) => [(usize::MAX, false), (5, duration)],
        (true, false) => [(5, wait), (6, duration)],
    }
}

fn task_id(row: &TaskRow) -> String {
    format!("#{}", row.key.task_id().get())
}
fn task_state_row(row: &TaskRow) -> String {
    row.state.clone()
}
fn task_operations(row: &TaskRow) -> String {
    number(row.operations)
}
fn task_polls(row: &TaskRow) -> String {
    number(row.polls)
}
fn task_maximum_poll(row: &TaskRow) -> String {
    optional_duration(row.maximum_poll)
}
fn task_queue(row: &TaskRow) -> String {
    optional_duration(row.queue)
}
fn task_execution(row: &TaskRow) -> String {
    optional_duration(row.execution)
}
fn task_style(row: &TaskRow, column: usize) -> Style {
    let config = seismograph_model::hotspot::Config::default();
    // #[gamma::skip(literal.int_increment, reason = "The policy only tests executions >= 3, so three and four are behaviorally identical.")]
    let representative_executions = 3;
    let hot = (column == 4
        && row
            .maximum_poll
            .is_some_and(|value| config.is_long_async_poll(signed_duration(value), row.polls)))
        || (column == 3
            && row
                .queue
                .is_some_and(|value| config.is_long_blocking_queue(signed_duration(value), representative_executions)))
        || (column == 4
            && row
                .execution
                .is_some_and(|value| config.is_long_blocking_execution(signed_duration(value))));
    if hot {
        Style::default().fg(Color::Yellow)
    } else {
        Style::default()
    }
}

fn signed_duration(nanos: u64) -> jiff::SignedDuration {
    jiff::SignedDuration::from_nanos_i128(i128::from(nanos))
}

fn worker_sort_index(sort: RuntimeWorkerSort) -> usize {
    match sort {
        RuntimeWorkerSort::ThreadId => 0,
        RuntimeWorkerSort::State => 1,
        RuntimeWorkerSort::Types => 2,
        RuntimeWorkerSort::Tasks => 3,
        RuntimeWorkerSort::Polls => 4,
        RuntimeWorkerSort::Parks => 5,
        RuntimeWorkerSort::Unparks => 6,
        RuntimeWorkerSort::MedianPoll => 7,
        RuntimeWorkerSort::MaxPoll => 8,
        RuntimeWorkerSort::AverageScheduling => 9,
        RuntimeWorkerSort::MaximumScheduling => 10,
        RuntimeWorkerSort::Runs => 11,
        RuntimeWorkerSort::Succeeded => 12,
        RuntimeWorkerSort::Canceled => 13,
        RuntimeWorkerSort::Panicked => 14,
        RuntimeWorkerSort::AverageQueue => 15,
        RuntimeWorkerSort::MaximumQueue => 16,
        RuntimeWorkerSort::AverageExecution => 17,
        RuntimeWorkerSort::MaximumExecution => 18,
    }
}

fn task_type_sort_index(sort: RuntimeTaskTypeSort) -> usize {
    match sort {
        RuntimeTaskTypeSort::SpawnedAt => 0,
        RuntimeTaskTypeSort::BodySize => 1,
        RuntimeTaskTypeSort::Total => 2,
        RuntimeTaskTypeSort::Live => 3,
        RuntimeTaskTypeSort::PollsOrRuns => 4,
        RuntimeTaskTypeSort::AverageReadyOrQueue => 5,
        RuntimeTaskTypeSort::MaximumReadyOrQueue => 6,
        RuntimeTaskTypeSort::AverageDuration => 7,
        RuntimeTaskTypeSort::MaximumDuration => 8,
    }
}

fn task_sort_index(sort: RuntimeTaskRowSort) -> usize {
    match sort {
        RuntimeTaskRowSort::Task => 0,
        RuntimeTaskRowSort::State => 1,
        RuntimeTaskRowSort::Operations => 2,
        RuntimeTaskRowSort::Polls => 3,
        RuntimeTaskRowSort::MaximumPoll => 4,
        RuntimeTaskRowSort::Queue => 5,
        RuntimeTaskRowSort::Execution => 6,
    }
}

#[cfg(test)]
mod tests {
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    use seismograph::recorder::event::{Address, Event, EventClock, EventKind, EventPayload, EventSequence, EventTimestamp, Events};
    use seismograph::recorder::runtime::{RuntimeEvent, RuntimeId};
    use seismograph::recorder::thread::ThreadLog;
    use seismograph::recorder::{Policies, Policy};
    use seismograph::snapshot::{DecodedSnapshot, SourceSnapshot, Symbol};

    use super::*;

    fn event(sequence: u64, kind: EventKind, task: u64, worker: Option<u64>, value_0: u64) -> Event {
        Event::new(
            ThreadId::new(worker.unwrap_or(1)),
            EventSequence::new(sequence),
            kind,
            EventPayload::Runtime(
                RuntimeEvent::new(RuntimeId::from_raw(1).unwrap())
                    .subject_id(task)
                    .related_id(17)
                    .value_0(value_0),
            ),
        )
        .timestamp(EventTimestamp::from_ticks(sequence))
    }

    fn capture() -> Box<CapturedSnapshot> {
        let mut events = vec![event(1, EventKind::WorkerStarted, 1, Some(1), 1)];
        let mut sequence = 2;
        for task in 1..=29 {
            events.push(event(sequence, EventKind::TaskSpawned, task, None, 17));
            events.push(event(sequence + 1, EventKind::TaskPollStarted, task, Some(1), 0));
            events.push(event(sequence + 2, EventKind::TaskPollFinished, task, Some(1), 1));
            sequence += 3;
        }
        let full_width = u64::MAX - 1;
        events.push(event(sequence, EventKind::TaskSpawned, full_width, None, 17));
        events.push(event(sequence + 1, EventKind::TaskPollStarted, full_width, Some(1), 0));
        events.push(event(sequence + 2, EventKind::TaskPollFinished, full_width, Some(1), 1));
        super::super::snapshot::prepare({
            let mut value = seismograph::snapshot::DecodedSnapshot::default();
            value.events = {
                let mut value = Events::new();
                value.clock = EventClock::ProcessMonotonic;
                value.total_events = u64::try_from(events.len()).unwrap();
                value.recording = Policies::new().runtime_tasks(Policy::enabled());
                value.threads = vec![ThreadLog::new(ThreadId::new(1)).total_events(u64::try_from(events.len()).unwrap())];
                value.events = events;
                value
            };
            value
        })
        .unwrap()
    }

    #[expect(clippy::too_many_arguments, reason = "test events expose the fixed runtime payload")]
    fn runtime_event(
        sequence: u64,
        timestamp: u64,
        kind: EventKind,
        task: u64,
        worker: Option<u64>,
        related: u64,
        value_0: u64,
        value_1: u64,
    ) -> Event {
        runtime_event_for(1, 1, sequence, timestamp, kind, task, worker, related, value_0, value_1)
    }

    #[expect(clippy::too_many_arguments, reason = "test events expose the fixed runtime payload")]
    fn runtime_event_for(
        runtime: u64,
        thread: u64,
        sequence: u64,
        timestamp: u64,
        kind: EventKind,
        task: u64,
        _worker: Option<u64>,
        related: u64,
        value_0: u64,
        value_1: u64,
    ) -> Event {
        let type_id = match kind {
            EventKind::TaskSpawned | EventKind::TaskEnqueued => TypeDescriptorId::from_raw(value_0),
            EventKind::TaskMaterialized
            | EventKind::TaskReady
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
            | EventKind::BlockingTaskPanicked => TypeDescriptorId::from_raw(related),
            _ => None,
        };
        let (related_id, value_0, value_1) = match kind {
            EventKind::TaskSpawned | EventKind::BlockingTaskSpawned => (related, value_1.saturating_sub(1), 0),
            EventKind::TaskEnqueued | EventKind::BlockingTaskEnqueued => (0, 0, 0),
            EventKind::TaskMaterialized | EventKind::BlockingTaskStarted => (0, value_0, value_1.saturating_sub(1)),
            EventKind::TaskReady
            | EventKind::TaskPollStarted
            | EventKind::TaskPollFinished
            | EventKind::TaskCompleted
            | EventKind::TaskCanceled
            | EventKind::TaskPanicked
            | EventKind::BlockingTaskCompleted
            | EventKind::BlockingTaskCanceled
            | EventKind::BlockingTaskPanicked => (0, value_0, value_1),
            _ => (related, value_0, value_1),
        };
        Event::new(
            ThreadId::new(thread),
            EventSequence::new(sequence),
            kind,
            EventPayload::Runtime({
                let mut value = RuntimeEvent::new(RuntimeId::from_raw(runtime).unwrap());
                value.type_id = type_id;
                value.subject_id = task;
                value.related_id = related_id;
                value.value_0 = value_0;
                value.value_1 = value_1;
                value
            }),
        )
        .timestamp(EventTimestamp::from_ticks(timestamp))
    }

    fn prepare(events: Vec<Event>) -> Box<CapturedSnapshot> {
        super::super::snapshot::prepare({
            let mut value = DecodedSnapshot::new();
            value.events = {
                let mut value = Events::new();
                value.clock = EventClock::ProcessMonotonic;
                value.total_events = u64::try_from(events.len()).unwrap();
                value.recording = Policies::new().runtime_tasks(Policy::enabled());
                value.events = events;
                value
            };
            value
        })
        .unwrap()
    }

    fn runtime_location_source(type_descriptor: u64, file: &str, line: u32, column: u32) -> SourceSnapshot {
        let mut data = b"SEISRUNT".to_vec();
        data.extend(1_u16.to_le_bytes());
        data.extend(seismograph_runtime::snapshot::source::SCHEMA_VERSION.to_le_bytes());
        data.extend(0_u32.to_le_bytes());
        data.extend(1_u32.to_le_bytes());
        data.extend(type_descriptor.to_le_bytes());
        data.extend(u32::try_from(file.len()).unwrap().to_le_bytes());
        data.extend(line.to_le_bytes());
        data.extend(column.to_le_bytes());
        data.extend(file.as_bytes());
        SourceSnapshot::new(
            seismograph_runtime::snapshot::source::ID,
            "runtime",
            seismograph_runtime::snapshot::source::SCHEMA_VERSION,
        )
        .data(data)
    }

    fn blocking_capture() -> Box<CapturedSnapshot> {
        prepare(vec![
            runtime_event(1, 1, EventKind::WorkerStarted, 3, Some(3), 0, 2, 0),
            runtime_event(2, 2, EventKind::BlockingTaskSpawned, 8, None, 18, 0, 0),
            runtime_event(3, 3, EventKind::BlockingTaskEnqueued, 8, None, 18, 0, 0),
            runtime_event(4, 10, EventKind::BlockingTaskStarted, 8, Some(3), 18, 7, 65),
            runtime_event(5, 20, EventKind::BlockingTaskCompleted, 8, Some(3), 18, 10, 0),
        ])
    }

    fn multi_runtime_capture() -> Box<CapturedSnapshot> {
        prepare(vec![
            runtime_event_for(1, 1, 1, 1, EventKind::WorkerStarted, 1, Some(1), 0, 1, 0),
            runtime_event_for(1, 1, 2, 2, EventKind::TaskSpawned, 1, None, 0, 17, 33),
            runtime_event_for(1, 1, 3, 3, EventKind::TaskPollStarted, 1, Some(1), 17, 0, 0),
            runtime_event_for(1, 1, 4, 4, EventKind::TaskPollFinished, 1, Some(1), 17, 1, 0),
            runtime_event_for(1, 1, 5, 5, EventKind::TaskSpawned, 3, None, 0, 19, 17),
            runtime_event_for(1, 1, 6, 6, EventKind::TaskPollStarted, 3, Some(1), 19, 0, 0),
            runtime_event_for(1, 1, 7, 8, EventKind::TaskPollFinished, 3, Some(1), 19, 2, 0),
            runtime_event_for(1, 1, 8, 9, EventKind::TaskSpawned, 4, None, 0, 17, 33),
            runtime_event_for(1, 1, 9, 10, EventKind::TaskPollStarted, 4, Some(1), 17, 0, 0),
            runtime_event_for(1, 1, 10, 10, EventKind::TaskPollFinished, 4, Some(1), 17, 0, 0),
            runtime_event_for(1, 2, 1, 1, EventKind::WorkerStarted, 2, Some(2), 0, 1, 0),
            runtime_event_for(1, 2, 2, 2, EventKind::TaskSpawned, 2, None, 0, 18, 65),
            runtime_event_for(1, 2, 3, 3, EventKind::TaskPollStarted, 2, Some(2), 18, 0, 0),
            runtime_event_for(1, 2, 4, 8, EventKind::TaskPollFinished, 2, Some(2), 18, 5, 0),
            runtime_event_for(1, 2, 5, 9, EventKind::TaskCompleted, 2, Some(2), 18, 0, 0),
            runtime_event_for(2, 3, 1, 1, EventKind::WorkerStarted, 5, Some(5), 0, 1, 0),
            runtime_event_for(2, 3, 2, 2, EventKind::TaskSpawned, 5, None, 0, 25, 17),
            runtime_event_for(2, 3, 3, 3, EventKind::TaskPollStarted, 5, Some(5), 25, 0, 0),
            runtime_event_for(2, 3, 4, 6, EventKind::TaskPollFinished, 5, Some(5), 25, 3, 0),
        ])
    }

    fn active_worker_capture() -> Box<CapturedSnapshot> {
        prepare(vec![
            runtime_event(1, 1, EventKind::WorkerStarted, 1, Some(1), 0, 1, 0),
            runtime_event(2, 2, EventKind::WorkerParked, 1, Some(1), 0, 0, 0),
            runtime_event(3, 3, EventKind::WorkerUnparked, 1, Some(1), 0, 0, 0),
            runtime_event(4, 4, EventKind::TaskSpawned, 7, None, 0, 17, 0),
            runtime_event(5, 5, EventKind::TaskPollStarted, 7, Some(1), 17, 0, 0),
        ])
    }

    fn mixed_worker_capture() -> Box<CapturedSnapshot> {
        prepare(vec![
            runtime_event(1, 1, EventKind::WorkerStarted, 1, Some(1), 0, 1, 0),
            runtime_event(2, 2, EventKind::TaskSpawned, 1, None, 0, 17, 0),
            runtime_event(3, 3, EventKind::TaskPollStarted, 1, Some(1), 17, 0, 0),
            runtime_event(4, 4, EventKind::TaskPollFinished, 1, Some(1), 17, 1, 0),
            runtime_event(5, 5, EventKind::TaskSpawned, 3, None, 0, 17, 0),
            runtime_event(6, 6, EventKind::TaskPollStarted, 3, Some(1), 17, 0, 0),
            runtime_event(7, 7, EventKind::TaskPollFinished, 3, Some(1), 17, 1, 0),
            runtime_event(8, 8, EventKind::BlockingTaskStarted, 2, Some(1), 17, 1, 0),
            runtime_event(9, 9, EventKind::BlockingTaskCompleted, 2, Some(1), 17, 1, 0),
        ])
    }

    fn blocking_outcome_capture() -> Box<CapturedSnapshot> {
        prepare(vec![
            runtime_event(1, 1, EventKind::WorkerStarted, 3, Some(3), 0, 2, 0),
            runtime_event(2, 50_000_010, EventKind::BlockingTaskStarted, 8, Some(3), 18, 50_000_000, 0),
            runtime_event(3, 300_000_010, EventKind::BlockingTaskCompleted, 8, Some(3), 18, 250_000_000, 0),
            runtime_event(4, 350_000_010, EventKind::BlockingTaskStarted, 9, Some(3), 18, 50_000_000, 0),
            runtime_event(5, 600_000_010, EventKind::BlockingTaskCanceled, 9, Some(3), 18, 250_000_000, 0),
            runtime_event(6, 650_000_010, EventKind::BlockingTaskStarted, 10, Some(3), 18, 50_000_000, 0),
            runtime_event(7, 900_000_010, EventKind::BlockingTaskPanicked, 10, Some(3), 18, 250_000_000, 0),
        ])
    }

    fn many_workers_capture() -> Box<CapturedSnapshot> {
        prepare(
            (1_u64..=30)
                .map(|worker| runtime_event_for(1, worker, 1, worker, EventKind::WorkerStarted, worker, Some(worker), 0, 1, 0))
                .collect(),
        )
    }

    fn many_groups_capture() -> Box<CapturedSnapshot> {
        let mut events = vec![runtime_event(1, 1, EventKind::WorkerStarted, 1, Some(1), 0, 1, 0)];
        let mut sequence = 2;
        for task in 1_u64..=30 {
            let descriptor = 100 + task;
            events.push(runtime_event(
                sequence,
                sequence,
                EventKind::TaskSpawned,
                task,
                None,
                0,
                descriptor,
                0,
            ));
            events.push(runtime_event(
                sequence + 1,
                sequence + 1,
                EventKind::TaskPollStarted,
                task,
                Some(1),
                descriptor,
                0,
                0,
            ));
            events.push(runtime_event(
                sequence + 2,
                sequence + 2,
                EventKind::TaskPollFinished,
                task,
                Some(1),
                descriptor,
                1,
                0,
            ));
            sequence += 3;
        }
        prepare(events)
    }

    fn buffer_text(terminal: &Terminal<TestBackend>) -> String {
        terminal
            .backend()
            .buffer()
            .content()
            .iter()
            .map(ratatui::buffer::Cell::symbol)
            .collect()
    }

    fn area_lines(terminal: &Terminal<TestBackend>, area: Rect) -> Vec<String> {
        (area.y..area.bottom())
            .map(|y| {
                (area.x..area.right())
                    .map(|x| terminal.backend().buffer()[(x, y)].symbol())
                    .collect::<String>()
            })
            .collect()
    }

    fn trimmed_area_lines(terminal: &Terminal<TestBackend>, area: Rect) -> Vec<String> {
        area_lines(terminal, area)
            .into_iter()
            .map(|line| line.trim_end().to_owned())
            .collect()
    }

    fn worker_detail(
        snapshot: &CapturedSnapshot,
        runtime: &seismograph_model::runtime::Runtime,
        worker_index: usize,
    ) -> RuntimeWorkerSummary {
        let worker = &runtime.workers()[worker_index];
        let mut view = RuntimeViewState::new();
        view.focus = if is_blocking(worker) {
            RuntimeWorkersFocus::Blocking
        } else {
            RuntimeWorkersFocus::Asynchronous
        };
        let selected = sorted_workers(snapshot, runtime, view)
            .iter()
            .position(|candidate| candidate.key() == worker.key())
            .unwrap();
        match view.focus {
            RuntimeWorkersFocus::Asynchronous => view.asynchronous_selected = selected,
            RuntimeWorkersFocus::Blocking => view.blocking_selected = selected,
        }
        let mut terminal = Terminal::new(TestBackend::new(120, 10)).unwrap();
        terminal
            .draw(|frame| {
                draw(
                    frame,
                    &MouseRows::default(),
                    [Rect::default(), frame.area(), Rect::default(), Rect::default(), Rect::default()],
                    Some(snapshot),
                    None,
                    view,
                );
            })
            .unwrap();
        snapshot
            .ui
            .runtime
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .worker_detail
            .as_ref()
            .map(|(_, detail)| detail.clone())
            .unwrap()
    }

    #[test]
    fn runtime_totals_and_detail_cache_follow_visible_selection() {
        let snapshot = capture();
        assert_eq!(runtime_count(&prepare(Vec::new())), 0);
        let mut view = RuntimeViewState::new();
        assert_eq!(runtime_count(&snapshot), 1);
        assert_eq!(total(&snapshot, view, RuntimeSectionFocus::Workers), 1);
        assert_eq!(total(&snapshot, view, RuntimeSectionFocus::TaskTypes), 1);
        assert_eq!(total(&snapshot, view, RuntimeSectionFocus::GroupTasks), 30);

        view.focus = RuntimeWorkersFocus::Blocking;
        assert_eq!(total(&snapshot, view, RuntimeSectionFocus::Workers), 0);
        assert_eq!(total(&snapshot, view, RuntimeSectionFocus::TaskTypes), 0);
        assert_eq!(total(&snapshot, view, RuntimeSectionFocus::GroupTasks), 0);

        view = RuntimeViewState::new();
        view.runtime_selected = usize::MAX;
        view.group_selected_explicitly = true;
        view.task_selected_explicitly = true;
        view.task_selected = 29;
        let first = detail_task_visible(&snapshot, view, true, true).unwrap();
        let public_detail = detail_task(&snapshot, view).unwrap();
        assert_eq!(public_detail.task.task_id, first.task.task_id);
        assert_eq!(public_detail.task.metrics, first.task.metrics);
        let cached = detail_task_visible(&snapshot, view, true, true).unwrap();
        assert!(Arc::ptr_eq(&first, &cached));
        assert_eq!(first.task.task_id, u64::MAX - 1);
        assert_eq!(first.task.metrics.poll_count, 1);

        let without_metrics = detail_task_visible(&snapshot, view, false, true).unwrap();
        assert!(!Arc::ptr_eq(&first, &without_metrics));
        assert_eq!(without_metrics.task.metrics, ExecutionMetrics::default());
        let without_hierarchy = detail_task_visible(&snapshot, view, false, false).unwrap();
        assert!(!Arc::ptr_eq(&without_metrics, &without_hierarchy));
        assert!(without_hierarchy.ancestors.is_empty());

        view.task_selected_explicitly = false;
        assert!(detail_task(&snapshot, view).is_none());

        view.asynchronous_selected = 7;
        view.blocking_selected = 8;
        view.asynchronous_task_selected = 9;
        view.blocking_task_selected = 10;
        view.focus = RuntimeWorkersFocus::Asynchronous;
        assert_eq!(worker_selected(view), 7);
        assert_eq!(group_selected(view), 9);
        view.focus = RuntimeWorkersFocus::Blocking;
        assert_eq!(worker_selected(view), 8);
        assert_eq!(group_selected(view), 10);

        view.task_selected_explicitly = true;
        let empty = prepare(Vec::new());
        assert!(detail_task_visible(&empty, view, true, true).is_none());
        assert!(selected(&mut Queries::default(), &empty, view).is_none());
    }

    #[test]
    #[expect(
        clippy::too_many_lines,
        reason = "one scenario exercises cache identity, sorting, paging, and selection together"
    )]
    fn multi_runtime_queries_honor_selected_runtime_worker_group_and_sort() {
        let snapshot = multi_runtime_capture();
        assert_eq!(runtime_count(&snapshot), 2);
        assert_eq!(
            total(&prepare(Vec::new()), RuntimeViewState::new(), RuntimeSectionFocus::Workers),
            0
        );

        let mut view = RuntimeViewState::new();
        let first = selected_runtime(&snapshot, view).unwrap();
        assert_eq!(first.id().get(), 1);
        assert_eq!(total(&snapshot, view, RuntimeSectionFocus::Workers), 2);

        view.asynchronous_worker_sort = RuntimeWorkerSort::ThreadId;
        view.asynchronous_worker_descending = true;
        view.asynchronous_selected = 0;
        assert_eq!(
            sorted_workers(&snapshot, first, view)[0].key().thread_id().map(ThreadId::get),
            Some(2)
        );
        assert_eq!(total(&snapshot, view, RuntimeSectionFocus::TaskTypes), 1);
        assert_eq!(total(&snapshot, view, RuntimeSectionFocus::GroupTasks), 1);

        let mut workers_grid = Grid::default();
        let workers_page = load_workers(&mut workers_grid, &snapshot, first, view);
        assert_eq!(
            workers_page.rows().iter().map(|row| row.thread_id).collect::<Vec<_>>(),
            [Some(2), Some(1)]
        );
        assert_eq!(workers_page.selected(0).unwrap().worker_index, 1);

        view.asynchronous_worker_descending = false;
        let workers_page = load_workers(&mut workers_grid, &snapshot, first, view);
        assert_eq!(
            workers_page.rows().iter().map(|row| row.thread_id).collect::<Vec<_>>(),
            [Some(1), Some(2)]
        );
        view.asynchronous_worker_sort = RuntimeWorkerSort::Types;
        let workers_page = load_workers(&mut workers_grid, &snapshot, first, view);
        assert_eq!(
            workers_page.rows().iter().map(|row| row.thread_id).collect::<Vec<_>>(),
            [Some(2), Some(1)]
        );
        view.asynchronous_worker_sort = RuntimeWorkerSort::ThreadId;

        view.asynchronous_selected = 1;
        assert_eq!(total(&snapshot, view, RuntimeSectionFocus::TaskTypes), 1);
        let worker = sorted_workers(&snapshot, first, view)[1];
        assert_eq!(worker.key().thread_id().map(ThreadId::get), Some(2));
        let worker_index = first
            .workers()
            .iter()
            .position(|candidate| candidate.key() == worker.key())
            .unwrap();
        let worker_summary = worker_detail(&snapshot, first, worker_index);
        assert_eq!(worker_summary.thread_id, Some(2));
        assert_eq!(worker_summary.metrics.poll_count, 1);
        assert_eq!(worker_summary.metrics.max_poll_nanos, Some(5));
        let mut groups_grid = Grid::default();
        let groups_page = load_groups(&mut groups_grid, first, worker, view);
        assert_eq!(groups_page.rows().len(), 1);
        assert_eq!(groups_page.rows()[0].descriptor, Some(18));
        assert_eq!(groups_page.rows()[0].group_index, 0);

        let group = &worker.task_groups()[0];
        let mut tasks_grid = Grid::default();
        let tasks_page = load_tasks(&mut tasks_grid, &snapshot, first, worker, group, view);
        assert_eq!(tasks_page.rows().len(), 1);
        assert_eq!(tasks_page.rows()[0].key.task_id().get(), 2);

        view.group_selected_explicitly = true;
        view.task_selected_explicitly = true;
        let mut queries = Queries::default();
        let selection = selected(&mut queries, &snapshot, view).unwrap();
        assert_eq!(selection.worker_index, worker_index);
        assert_eq!(selection.task.unwrap().task_id().get(), 2);

        view.asynchronous_selected = 0;
        view.task_type_sort = RuntimeTaskTypeSort::Total;
        view.task_type_sort_descending = true;
        view.asynchronous_task_selected = 1;
        assert_eq!(total(&snapshot, view, RuntimeSectionFocus::TaskTypes), 2);
        assert_eq!(total(&snapshot, view, RuntimeSectionFocus::GroupTasks), 1);
        view.asynchronous_task_selected = usize::MAX;
        assert_eq!(total(&snapshot, view, RuntimeSectionFocus::GroupTasks), 0);
        view.asynchronous_task_selected = 1;
        let worker_one = sorted_workers(&snapshot, first, view)[0];
        assert_eq!(worker_one.key().thread_id().map(ThreadId::get), Some(1));
        let groups_page = load_groups(&mut groups_grid, first, worker_one, view);
        assert_eq!(
            groups_page.rows().iter().map(|row| row.descriptor).collect::<Vec<_>>(),
            [Some(17), Some(19)]
        );
        assert_eq!(groups_page.rows().iter().map(|row| row.group_index).collect::<Vec<_>>(), [0, 1]);
        view.task_type_sort_descending = false;
        let groups_page = load_groups(&mut groups_grid, first, worker_one, view);
        assert_eq!(
            groups_page.rows().iter().map(|row| row.descriptor).collect::<Vec<_>>(),
            [Some(19), Some(17)]
        );
        view.task_type_sort = RuntimeTaskTypeSort::SpawnedAt;
        let groups_page = load_groups(&mut groups_grid, first, worker_one, view);
        assert_eq!(
            groups_page.rows().iter().map(|row| row.descriptor).collect::<Vec<_>>(),
            [Some(17), Some(19)]
        );

        let group = worker_one
            .task_groups()
            .iter()
            .find(|group| group.type_descriptor().map(TypeDescriptorId::get) == Some(17))
            .unwrap();
        view.task_sort = RuntimeTaskRowSort::Task;
        view.task_sort_descending = true;
        let tasks_page = load_tasks(&mut tasks_grid, &snapshot, first, worker_one, group, view);
        assert_eq!(
            tasks_page.rows().iter().map(|row| row.key.task_id().get()).collect::<Vec<_>>(),
            [4, 1]
        );
        view.task_sort_descending = false;
        let tasks_page = load_tasks(&mut tasks_grid, &snapshot, first, worker_one, group, view);
        assert_eq!(
            tasks_page.rows().iter().map(|row| row.key.task_id().get()).collect::<Vec<_>>(),
            [1, 4]
        );
        view.task_sort = RuntimeTaskRowSort::MaximumPoll;
        let tasks_page = load_tasks(&mut tasks_grid, &snapshot, first, worker_one, group, view);
        assert_eq!(
            tasks_page.rows().iter().map(|row| row.key.task_id().get()).collect::<Vec<_>>(),
            [4, 1]
        );

        view.runtime_selected = 1;
        assert_eq!(selected_runtime(&snapshot, view).unwrap().id().get(), 2);
        view.runtime_selected = usize::MAX;
        assert_eq!(selected_runtime(&snapshot, view).unwrap().id().get(), 2);

        for task_id in [3, 4] {
            let found = find_task(&snapshot, RuntimeViewState::new(), task_id).unwrap();
            assert_eq!(detail_task(&snapshot, found).unwrap().task.task_id, task_id);
        }
        let mut sorted_view = RuntimeViewState::new();
        sorted_view.task_sort = RuntimeTaskRowSort::MaximumPoll;
        let found = find_task(&snapshot, sorted_view, 1).unwrap();
        assert_eq!(found.task_selected, 1);
        let mut group_sorted_view = RuntimeViewState::new();
        group_sorted_view.task_type_sort = RuntimeTaskTypeSort::Total;
        group_sorted_view.task_type_sort_descending = false;
        let found = find_task(&snapshot, group_sorted_view, 3).unwrap();
        assert_eq!(found.asynchronous_task_selected, 0);
    }

    #[test]
    fn worker_and_group_query_pages_follow_selection_boundaries() {
        let workers_snapshot = many_workers_capture();
        let runtime = &workers_snapshot.model().runtime().runtimes()[0];
        let mut grid = Grid::default();
        let mut view = RuntimeViewState::new();
        view.asynchronous_selected = 24;
        assert_eq!(
            load_workers(&mut grid, &workers_snapshot, runtime, view).count_label(),
            "1-25 of 30"
        );
        view.asynchronous_selected = 25;
        assert_eq!(
            load_workers(&mut grid, &workers_snapshot, runtime, view).count_label(),
            "26-30 of 30"
        );

        let groups_snapshot = many_groups_capture();
        let runtime = &groups_snapshot.model().runtime().runtimes()[0];
        let worker = &runtime.workers()[0];
        let mut grid = Grid::default();
        view = RuntimeViewState::new();
        view.asynchronous_task_selected = 24;
        assert_eq!(load_groups(&mut grid, runtime, worker, view).count_label(), "1-25 of 30");
        view.asynchronous_task_selected = 25;
        assert_eq!(load_groups(&mut grid, runtime, worker, view).count_label(), "26-30 of 30");
    }

    #[test]
    fn empty_runtime_rendering_reports_each_unavailable_state() {
        let areas = [
            Rect::new(0, 0, 48, 4),
            Rect::new(0, 4, 48, 4),
            Rect::new(0, 8, 48, 4),
            Rect::new(48, 0, 48, 6),
            Rect::new(48, 6, 48, 6),
        ];
        let mut terminal = Terminal::new(TestBackend::new(96, 12)).unwrap();
        terminal
            .draw(|frame| {
                draw(
                    frame,
                    &MouseRows::default(),
                    areas,
                    None,
                    Some("Runtime analysis unavailable."),
                    RuntimeViewState::new(),
                );
            })
            .unwrap();
        let text = buffer_text(&terminal);
        assert_eq!(text.matches("Runtime analysis unavailable.").count(), 5);
        assert!(trimmed_area_lines(&terminal, areas[0])[0].starts_with("┌ Runtime "));
        assert_eq!(terminal.backend().buffer()[(0, 0)].style().fg, Some(Color::DarkGray));

        terminal
            .draw(|frame| {
                draw(frame, &MouseRows::default(), areas, None, None, RuntimeViewState::new());
            })
            .unwrap();
        assert_eq!(buffer_text(&terminal).matches("Capture a snapshot.").count(), 5);

        let snapshot = prepare(Vec::new());
        terminal
            .draw(|frame| draw(frame, &MouseRows::default(), areas, Some(&snapshot), None, RuntimeViewState::new()))
            .unwrap();
        assert_eq!(
            buffer_text(&terminal).matches("No runtimes are retained in this capture.").count(),
            5
        );
        for area in areas {
            assert!(trimmed_area_lines(&terminal, area)[0].starts_with("┌ Runtime "));
            assert_eq!(terminal.backend().buffer()[(area.x, area.y)].style().fg, Some(Color::DarkGray));
        }

        terminal
            .draw(|frame| {
                draw(
                    frame,
                    &MouseRows::default(),
                    [Rect::default(); 5],
                    Some(&snapshot),
                    None,
                    RuntimeViewState::new(),
                );
            })
            .unwrap();
    }

    #[test]
    fn draw_capture_reports_missing_workers_groups_and_gated_details() {
        let areas = [
            Rect::new(0, 0, 60, 6),
            Rect::new(0, 6, 60, 6),
            Rect::new(60, 0, 60, 6),
            Rect::new(60, 6, 60, 6),
            Rect::new(0, 12, 120, 6),
        ];
        let mut terminal = Terminal::new(TestBackend::new(120, 18)).unwrap();

        let snapshot = capture();
        let mut view = RuntimeViewState::new();
        view.focus = RuntimeWorkersFocus::Blocking;
        terminal
            .draw(|frame| draw(frame, &MouseRows::default(), areas, Some(&snapshot), None, view))
            .unwrap();
        let text = buffer_text(&terminal);
        assert!(text.contains("No workers are present in this capture."), "{text}");
        assert_eq!(text.matches("Select a worker.").count(), 4, "{text}");
        assert!(trimmed_area_lines(&terminal, areas[1])[0].starts_with("┌ Blocking Worker Activity "));
        assert!(trimmed_area_lines(&terminal, areas[2])[0].starts_with("┌ Runtime "));
        assert!(trimmed_area_lines(&terminal, areas[3])[0].starts_with("┌ Runtime "));
        assert!(trimmed_area_lines(&terminal, areas[4])[0].starts_with("┌ Runtime "));
        for area in areas.into_iter().skip(2) {
            assert_eq!(terminal.backend().buffer()[(area.x, area.y)].style().fg, Some(Color::DarkGray));
        }

        for index in [3, 4] {
            let mut terminal = Terminal::new(TestBackend::new(80, 8)).unwrap();
            terminal
                .draw(|frame| {
                    let mut only = [Rect::default(); 5];
                    only[index] = frame.area();
                    draw(frame, &MouseRows::default(), only, Some(&snapshot), None, view);
                })
                .unwrap();
            assert!(buffer_text(&terminal).contains("Select a worker."), "panel {index}");
        }

        let snapshot = capture();
        view = RuntimeViewState::new();
        terminal
            .draw(|frame| {
                draw(
                    frame,
                    &MouseRows::default(),
                    [Rect::default(), Rect::default(), Rect::default(), Rect::default(), frame.area()],
                    Some(&snapshot),
                    None,
                    view,
                );
            })
            .unwrap();
        assert!(buffer_text(&terminal).trim().is_empty());
        assert!(
            snapshot
                .ui
                .runtime
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .group_detail
                .is_none()
        );

        view.group_selected_explicitly = true;
        view.detail_mode = RuntimeDetailMode::Task;
        terminal
            .draw(|frame| {
                draw(
                    frame,
                    &MouseRows::default(),
                    [Rect::default(), Rect::default(), Rect::default(), Rect::default(), frame.area()],
                    Some(&snapshot),
                    None,
                    view,
                );
            })
            .unwrap();
        assert!(buffer_text(&terminal).trim().is_empty());
        assert!(
            snapshot
                .ui
                .runtime
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .group_detail
                .is_none()
        );
    }

    #[test]
    fn sort_cache_identifiers_are_dense_and_unique() {
        let worker_sorts = [
            RuntimeWorkerSort::ThreadId,
            RuntimeWorkerSort::State,
            RuntimeWorkerSort::Types,
            RuntimeWorkerSort::Tasks,
            RuntimeWorkerSort::Polls,
            RuntimeWorkerSort::Parks,
            RuntimeWorkerSort::Unparks,
            RuntimeWorkerSort::MedianPoll,
            RuntimeWorkerSort::MaxPoll,
            RuntimeWorkerSort::AverageScheduling,
            RuntimeWorkerSort::MaximumScheduling,
            RuntimeWorkerSort::Runs,
            RuntimeWorkerSort::Succeeded,
            RuntimeWorkerSort::Canceled,
            RuntimeWorkerSort::Panicked,
            RuntimeWorkerSort::AverageQueue,
            RuntimeWorkerSort::MaximumQueue,
            RuntimeWorkerSort::AverageExecution,
            RuntimeWorkerSort::MaximumExecution,
        ];
        let type_sorts = [
            RuntimeTaskTypeSort::SpawnedAt,
            RuntimeTaskTypeSort::BodySize,
            RuntimeTaskTypeSort::Total,
            RuntimeTaskTypeSort::Live,
            RuntimeTaskTypeSort::PollsOrRuns,
            RuntimeTaskTypeSort::AverageReadyOrQueue,
            RuntimeTaskTypeSort::MaximumReadyOrQueue,
            RuntimeTaskTypeSort::AverageDuration,
            RuntimeTaskTypeSort::MaximumDuration,
        ];
        let task_sorts = [
            RuntimeTaskRowSort::Task,
            RuntimeTaskRowSort::State,
            RuntimeTaskRowSort::Operations,
            RuntimeTaskRowSort::Polls,
            RuntimeTaskRowSort::MaximumPoll,
            RuntimeTaskRowSort::Queue,
            RuntimeTaskRowSort::Execution,
        ];
        let mut worker_indices = worker_sorts.map(worker_sort_index);
        let mut type_indices = type_sorts.map(task_type_sort_index);
        let mut task_indices = task_sorts.map(task_sort_index);
        worker_indices.sort_unstable();
        type_indices.sort_unstable();
        task_indices.sort_unstable();
        assert!(worker_indices.into_iter().eq(0..19));
        assert!(type_indices.into_iter().eq(0..9));
        assert!(task_indices.into_iter().eq(0..7));
    }

    #[test]
    #[expect(
        clippy::too_many_lines,
        reason = "the table-driven cases cover every task sort and identity tiebreaker"
    )]
    fn row_sorting_uses_direction_and_stable_identity_tiebreakers() {
        let worker_left = WorkerRow {
            thread_id: Some(2),
            polls: 1,
            ..WorkerRow::default()
        };
        let worker_right = WorkerRow {
            thread_id: Some(1),
            polls: 2,
            ..WorkerRow::default()
        };
        assert_eq!(
            compare_workers(&worker_left, &worker_right, RuntimeWorkerSort::Polls, false),
            Ordering::Less
        );
        assert_eq!(
            compare_workers(&worker_left, &worker_right, RuntimeWorkerSort::Polls, true),
            Ordering::Greater
        );
        let tied = WorkerRow { polls: 1, ..worker_right };
        assert_eq!(
            compare_workers(&worker_left, &tied, RuntimeWorkerSort::Polls, true),
            Ordering::Greater
        );

        let group_left = GroupRow {
            descriptor: Some(2),
            tasks: 1,
            ..GroupRow::default()
        };
        let group_right = GroupRow {
            descriptor: Some(1),
            tasks: 2,
            ..GroupRow::default()
        };
        assert_eq!(
            compare_groups(&group_left, &group_right, RuntimeTaskTypeSort::Total, false),
            Ordering::Less
        );
        assert_eq!(
            compare_groups(&group_left, &group_right, RuntimeTaskTypeSort::Total, true),
            Ordering::Greater
        );

        assert_eq!(optional(Some(1), Some(2)), Ordering::Less);
        assert_eq!(optional(Some(1), None), Ordering::Less);
        assert_eq!(optional(None, Some(1)), Ordering::Greater);
        assert_eq!(optional::<u8>(None, None), Ordering::Equal);

        let task_key = |id| TaskKey::new(RuntimeId::from_raw(1).unwrap(), TaskId::from_raw(id).unwrap());
        let base = TaskRow {
            key: task_key(1),
            state: "same".into(),
            operations: 1,
            polls: 1,
            maximum_poll: Some(1),
            queue: Some(1),
            execution: Some(1),
        };
        let cases = [
            (
                RuntimeTaskRowSort::Task,
                TaskRow {
                    key: task_key(2),
                    ..base.clone()
                },
            ),
            (
                RuntimeTaskRowSort::State,
                TaskRow {
                    state: "z".into(),
                    ..base.clone()
                },
            ),
            (
                RuntimeTaskRowSort::Operations,
                TaskRow {
                    operations: 2,
                    ..base.clone()
                },
            ),
            (RuntimeTaskRowSort::Polls, TaskRow { polls: 2, ..base.clone() }),
            (
                RuntimeTaskRowSort::MaximumPoll,
                TaskRow {
                    maximum_poll: Some(2),
                    ..base.clone()
                },
            ),
            (
                RuntimeTaskRowSort::Queue,
                TaskRow {
                    queue: Some(2),
                    ..base.clone()
                },
            ),
            (
                RuntimeTaskRowSort::Execution,
                TaskRow {
                    execution: Some(2),
                    ..base.clone()
                },
            ),
        ];
        for (sort, right) in cases {
            assert_eq!(compare_tasks(&base, &right, sort, false), Ordering::Less, "{sort:?}");
            assert_eq!(compare_tasks(&base, &right, sort, true), Ordering::Greater, "{sort:?}");
        }
    }

    #[test]
    #[expect(
        clippy::too_many_lines,
        reason = "one table-contract test checks all responsive row formatters and hotspot columns together"
    )]
    fn row_formatting_and_hotspots_match_visible_columns() {
        let worker = WorkerRow {
            thread_id: Some(7),
            display_name: "arty-async-7".into(),
            state: "Running".into(),
            task_types: 2,
            tasks: 3,
            polls: 4,
            parks: 5,
            unparks: 6,
            median_poll: Some(1_000_000),
            maximum_poll: Some(10_000_000),
            average_scheduling: Some(2_000_000),
            maximum_scheduling: Some(10_000_000),
            scheduling_samples: 3,
            runs: 8,
            succeeded: 9,
            canceled: 10,
            panicked: 11,
            average_queue: Some(12_000_000),
            maximum_queue: Some(50_000_000),
            average_execution: Some(14_000_000),
            maximum_execution: Some(1_000_000_000),
            ..WorkerRow::default()
        };
        let async_values = worker_columns(RuntimeWorkersFocus::Asynchronous, true, 145)
            .iter()
            .map(|column| (column.format)(&worker))
            .collect::<Vec<_>>();
        assert_eq!(
            async_values,
            [
                "arty-async-7",
                "Running",
                "2",
                "3",
                "4",
                "5",
                "6",
                "1.00ms",
                "10.00ms",
                "2.00ms",
                "10.00ms",
            ]
        );
        let blocking_values = worker_columns(RuntimeWorkersFocus::Blocking, true, 145)
            .iter()
            .map(|column| (column.format)(&worker))
            .collect::<Vec<_>>();
        assert_eq!(
            blocking_values,
            [
                "arty-async-7",
                "Running",
                "2",
                "8",
                "9",
                "10",
                "11",
                "5",
                "6",
                "12.00ms",
                "50.00ms",
                "14.00ms",
                "1.00s",
            ]
        );
        assert_eq!(
            worker_style(RuntimeWorkersFocus::Asynchronous, 145)(&worker, 8).fg,
            Some(Color::Yellow)
        );
        assert_eq!(
            worker_style(RuntimeWorkersFocus::Asynchronous, 145)(&worker, 10).fg,
            Some(Color::Yellow)
        );
        assert_eq!(
            worker_style(RuntimeWorkersFocus::Blocking, 145)(&worker, 10).fg,
            Some(Color::Yellow)
        );
        assert_eq!(
            worker_style(RuntimeWorkersFocus::Blocking, 145)(&worker, 12).fg,
            Some(Color::Yellow)
        );
        assert_eq!(worker_style(RuntimeWorkersFocus::Blocking, 145)(&worker, 0), Style::default());

        let group = GroupRow {
            descriptor: Some(17),
            location: Some("src/task.rs:10:2".into()),
            body_size: Some(64),
            tasks: 20,
            active: 3,
            polls_or_runs: 3,
            average_wait: Some(2_000_000),
            maximum_wait: Some(50_000_000),
            wait_samples: 3,
            average_duration: Some(4_000_000),
            maximum_duration: Some(1_000_000_000),
            ..GroupRow::default()
        };
        let group_values = group_columns(true, true)
            .iter()
            .map(|column| (column.format)(&group))
            .collect::<Vec<_>>();
        assert_eq!(
            group_values,
            ["src/task.rs:10:2", "64", "20", "3", "3", "2.00ms", "50.00ms", "4.00ms", "1.00s"]
        );
        assert_eq!(group_style(true, true)(&group, 6).fg, Some(Color::Yellow));
        assert_eq!(group_style(true, true)(&group, 8).fg, Some(Color::Yellow));
        assert_eq!(group_style(true, true)(&group, 0), Style::default());

        let key = TaskKey::new(RuntimeId::from_raw(1).unwrap(), TaskId::from_raw(9).unwrap());
        let task = TaskRow {
            key,
            state: "Waiting".into(),
            operations: 12,
            polls: 3,
            maximum_poll: Some(10_000_000),
            queue: Some(50_000_000),
            execution: Some(1_000_000_000),
        };
        assert_eq!(task_id(&task), "#9");
        assert_eq!(task_state_row(&task), "Waiting");
        assert_eq!(task_operations(&task), "12");
        assert_eq!(task_polls(&task), "3");
        assert_eq!(task_maximum_poll(&task), "10.00ms");
        assert_eq!(task_queue(&task), "50.00ms");
        assert_eq!(task_execution(&task), "1.00s");
        assert_eq!(task_style(&task, 3).fg, Some(Color::Yellow));
        assert_eq!(task_style(&task, 4).fg, Some(Color::Yellow));
        assert_eq!(task_style(&task, 0), Style::default());
        let poll_only = TaskRow {
            queue: None,
            execution: None,
            ..task.clone()
        };
        assert_eq!(task_style(&poll_only, 4).fg, Some(Color::Yellow));
        assert_eq!(task_style(&poll_only, 3), Style::default());
        let queue_only = TaskRow {
            maximum_poll: None,
            execution: None,
            ..task.clone()
        };
        assert_eq!(task_style(&queue_only, 3).fg, Some(Color::Yellow));
        assert_eq!(task_style(&queue_only, 4), Style::default());
        let execution_only = TaskRow {
            maximum_poll: None,
            queue: None,
            ..task.clone()
        };
        assert_eq!(task_style(&execution_only, 4).fg, Some(Color::Yellow));
        assert_eq!(task_style(&execution_only, 3), Style::default());
        let below_thresholds = TaskRow {
            maximum_poll: Some(9_999_999),
            queue: Some(49_999_999),
            execution: Some(249_999_999),
            ..task.clone()
        };
        assert_eq!(task_style(&below_thresholds, 3), Style::default());
        assert_eq!(task_style(&below_thresholds, 4), Style::default());
        let exact_execution = TaskRow {
            maximum_poll: None,
            queue: None,
            execution: Some(250_000_000),
            ..task
        };
        assert_eq!(task_style(&exact_execution, 4).fg, Some(Color::Yellow));

        assert_eq!(worker_display_name_row(&WorkerRow::default()), "unassigned");
        assert_eq!(
            group_location(&GroupRow {
                descriptor: Some(19),
                ..GroupRow::default()
            }),
            "#19"
        );
        assert_eq!(group_location(&GroupRow::default()), "not retained");
        assert_eq!(group_body(&GroupRow::default()), "-");
        assert_eq!(group_tasks(&GroupRow::default()), "0");
        assert_eq!(group_active(&GroupRow::default()), "0");
        assert_eq!(group_polls(&GroupRow::default()), "0");
        assert_eq!(group_average_wait(&GroupRow::default()), "-");
        assert_eq!(group_maximum_wait(&GroupRow::default()), "-");
        assert_eq!(group_average_duration(&GroupRow::default()), "-");
        assert_eq!(group_maximum_duration(&GroupRow::default()), "-");
        assert_eq!(optional_duration(None), "-");

        let async_group = GroupRow {
            maximum_wait: Some(10_000_000),
            maximum_duration: Some(10_000_000),
            wait_samples: 3,
            polls_or_runs: 3,
            ..GroupRow::default()
        };
        assert_eq!(group_style(false, true)(&async_group, 6).fg, Some(Color::Yellow));
        assert_eq!(group_style(false, true)(&async_group, 8).fg, Some(Color::Yellow));
        assert_eq!(group_style(false, false)(&async_group, 5).fg, Some(Color::Yellow));
        assert_eq!(group_hotspot_columns(&async_group, false, false), [(usize::MAX, false), (5, true)]);
    }

    #[test]
    fn summaries_preserve_outcomes_durations_and_windows() {
        let summary = duration_summary([Duration::from_nanos(2), Duration::from_nanos(5)]);
        assert_eq!(
            summary,
            DurationSummary {
                samples: 2,
                total_nanos: 7,
                max_nanos: Some(5),
            }
        );
        assert_eq!(duration_summary([]), DurationSummary::default());

        let mut outcomes = TaskOutcomeSummary::default();
        for state in [
            TaskState::Unknown,
            TaskState::Queued,
            TaskState::Running,
            TaskState::Waiting,
            TaskState::Completed,
            TaskState::Cancelled,
            TaskState::Panicked,
        ] {
            observe_outcome(&mut outcomes, &state);
        }
        assert_eq!(
            outcomes,
            TaskOutcomeSummary {
                tasks: 7,
                active: 3,
                completed: 1,
                canceled: 1,
                panicked: 1,
                workers: 0,
            }
        );

        let mut window = None;
        extend_window(&mut window, Interval { start: 10, end: 20 });
        extend_window(&mut window, Interval { start: 5, end: 15 });
        extend_window(&mut window, Interval { start: 25, end: 30 });
        assert_eq!(window, Some(TimeWindow { start: 5, end: 30 }));
        assert_eq!(duration_nanos(Duration::from_nanos(17)), 17);
        assert_eq!(duration_nanos(Duration::MAX), u64::MAX);
        assert_eq!(signed_duration(0), jiff::SignedDuration::from_nanos_i128(0));
        assert_eq!(signed_duration(17), jiff::SignedDuration::from_nanos_i128(17));
        assert_eq!(directed(Ordering::Less, false), Ordering::Less);
        assert_eq!(directed(Ordering::Less, true), Ordering::Greater);
        assert_eq!(task_kind(&TaskKind::Asynchronous), RuntimeTaskKind::Asynchronous);
        assert_eq!(task_kind(&TaskKind::Blocking), RuntimeTaskKind::Blocking);
        assert_eq!(task_kind(&TaskKind::Unknown), RuntimeTaskKind::Unknown);
    }

    #[test]
    fn blocking_worker_group_and_task_summaries_keep_recorded_metrics() {
        let snapshot = blocking_capture();
        let runtime = &snapshot.model().runtime().runtimes()[0];
        let worker = runtime.workers().iter().find(|worker| is_blocking(worker)).unwrap();
        let group = worker
            .task_groups()
            .iter()
            .find(|group| group.kind() == &TaskKind::Blocking)
            .unwrap();
        let task = group.tasks().next().unwrap();

        let row = worker_row(0, worker);
        assert_eq!((row.runs, row.succeeded, row.canceled, row.panicked), (1, 1, 0, 0));
        assert_eq!((row.average_queue, row.maximum_queue), (Some(7), Some(7)));
        assert_eq!((row.average_execution, row.maximum_execution), (Some(10), Some(10)));
        let task_row = task_row(&snapshot, task, worker.key().thread_id());
        assert_eq!(task_row.state, "Completed");
        assert_eq!(task_row.operations, 0);
        assert_eq!(task_row.polls, 0);
        assert_eq!(task_row.queue, Some(7));
        assert_eq!(task_row.execution, Some(10));

        let GroupDetail::Blocking(group_summary) = group_detail(group) else {
            panic!("blocking group must produce blocking details");
        };
        let blocking_row = group_row(4, group);
        assert_eq!(blocking_row.group_index, 4);
        assert_eq!(blocking_row.polls_or_runs, 1);
        assert_eq!(blocking_row.average_wait, Some(7));
        assert_eq!(blocking_row.average_duration, Some(10));
        assert_eq!(group_summary.type_descriptor_id, Some(18));
        assert_eq!(group_summary.body_size_bytes, Some(64));
        assert_eq!(group_summary.outcomes.completed, 1);
        assert_eq!(group_summary.outcomes.workers, 1);
        assert_eq!(group_summary.executions, 1);
        assert_eq!(
            group_summary.queue_time,
            DurationSummary {
                samples: 1,
                total_nanos: 7,
                max_nanos: Some(7),
            }
        );
        assert_eq!(
            group_summary.execution_time,
            DurationSummary {
                samples: 1,
                total_nanos: 10,
                max_nanos: Some(10),
            }
        );
        assert_eq!(group_summary.queue_samples, [7]);
        assert_eq!(group_summary.execution_samples, [10]);

        let task_summary = task_summary(&snapshot, task, worker.key().thread_id(), true, true);
        assert_eq!(task_summary.kind, RuntimeTaskKind::Blocking);
        assert!(task_summary.blocking.started);
        assert_eq!(task_summary.blocking.queue_duration_nanos, Some(7));
        assert_eq!(task_summary.blocking.execution_duration_nanos, Some(10));

        let worker_index = runtime
            .workers()
            .iter()
            .position(|candidate| candidate.key() == worker.key())
            .unwrap();
        let worker_summary = worker_detail(&snapshot, runtime, worker_index);
        assert_eq!(worker_summary.runtime_id, runtime.id().get());
        assert_eq!(worker_summary.runtime_name, runtime.name());
        assert_eq!(worker_summary.thread_id, worker.key().thread_id().map(ThreadId::get));
        assert_eq!(worker_summary.role, format!("{:?}", worker.kind()));
        assert_eq!(
            worker_summary.state,
            worker.state().map_or_else(|| "Unknown".into(), |state| format!("{state:?}"))
        );
        assert_eq!(
            worker_summary.thread_id,
            worker.thread_id().map(seismograph::recorder::thread::ThreadId::get)
        );
        assert_eq!(worker_summary.current_task, worker.current_task().map(TaskId::get));
        assert_eq!(worker_summary.observed_tasks, 1);
        assert_eq!(worker_summary.task_types, 1);
        assert_eq!(worker_summary.blocking.executions, 1);
        assert_eq!(worker_summary.blocking.succeeded, 1);
        assert_eq!(worker_summary.window, Some(TimeWindow { start: 10, end: 20 }));
    }

    #[test]
    #[expect(
        clippy::too_many_lines,
        reason = "one mixed-worker scenario covers role, execution, cache, group, task, and rendered behavior"
    )]
    fn blocking_worker_classification_uses_recorded_execution() {
        let role_only = prepare(vec![runtime_event(1, 1, EventKind::WorkerStarted, 3, Some(3), 0, 2, 0)]);
        let role_worker = &role_only.model().runtime().runtimes()[0].workers()[0];
        assert_eq!(role_worker.kind(), &WorkerKind::Unknown);
        assert_eq!(role_worker.summary().executions, 0);
        assert!(!is_blocking(role_worker));

        let execution_only = prepare(vec![
            runtime_event(1, 1, EventKind::WorkerStarted, 3, Some(3), 0, 1, 0),
            runtime_event(2, 2, EventKind::BlockingTaskStarted, 8, Some(3), 18, 1, 0),
            runtime_event(3, 3, EventKind::BlockingTaskCompleted, 8, Some(3), 18, 1, 0),
        ]);
        let execution_worker = &execution_only.model().runtime().runtimes()[0].workers()[0];
        assert_eq!(execution_worker.kind(), &WorkerKind::Blocking);
        assert_eq!(execution_worker.summary().executions, 1);
        assert!(is_blocking(execution_worker));

        let blocking_found = find_task(&blocking_capture(), RuntimeViewState::new(), 8).unwrap();
        assert_eq!(blocking_found.focus, RuntimeWorkersFocus::Blocking);

        let mixed = mixed_worker_capture();
        let runtime = &mixed.model().runtime().runtimes()[0];
        let worker = runtime
            .workers()
            .iter()
            .find(|worker| worker.key().thread_id().is_some_and(|id| id.get() == 1))
            .unwrap();
        assert_eq!(groups(worker, RuntimeWorkersFocus::Asynchronous).count(), 1);
        assert_eq!(groups(worker, RuntimeWorkersFocus::Blocking).count(), 1);
        assert_eq!(workers(runtime, RuntimeWorkersFocus::Asynchronous).count(), 0);
        assert_eq!(workers(runtime, RuntimeWorkersFocus::Blocking).count(), 1);

        let mut grid = Grid::default();
        let mut view = RuntimeViewState::new();
        let mut workers_grid = Grid::default();
        assert!(load_workers(&mut workers_grid, &mixed, runtime, view).rows().is_empty());
        view.focus = RuntimeWorkersFocus::Blocking;
        assert_eq!(load_workers(&mut workers_grid, &mixed, runtime, view).rows()[0].thread_id, Some(1));
        view.focus = RuntimeWorkersFocus::Asynchronous;
        let async_page = load_groups(&mut grid, runtime, worker, view);
        assert_eq!(async_page.rows()[0].descriptor, Some(17));
        let async_group = worker
            .task_groups()
            .iter()
            .find(|group| group.kind() == &TaskKind::Asynchronous)
            .unwrap();
        view.focus = RuntimeWorkersFocus::Blocking;
        let blocking_page = load_groups(&mut grid, runtime, worker, view);
        assert_eq!(blocking_page.rows()[0].descriptor, Some(17));
        let blocking_group = worker
            .task_groups()
            .iter()
            .find(|group| group.kind() == &TaskKind::Blocking)
            .unwrap();
        let mut tasks_grid = Grid::default();
        view.focus = RuntimeWorkersFocus::Asynchronous;
        assert_eq!(
            load_tasks(&mut tasks_grid, &mixed, runtime, worker, async_group, view).rows()[0]
                .key
                .task_id()
                .get(),
            1
        );
        view.focus = RuntimeWorkersFocus::Blocking;
        assert_eq!(
            load_tasks(&mut tasks_grid, &mixed, runtime, worker, blocking_group, view).rows()[0]
                .key
                .task_id()
                .get(),
            2
        );

        let mut terminal = Terminal::new(TestBackend::new(120, 10)).unwrap();
        terminal
            .draw(|frame| {
                draw(
                    frame,
                    &MouseRows::default(),
                    [frame.area(), Rect::default(), Rect::default(), Rect::default(), Rect::default()],
                    Some(&mixed),
                    None,
                    view,
                );
            })
            .unwrap();
        assert!(buffer_text(&terminal).contains("0 live tasks"));

        let frame_area = Rect::new(0, 0, 120, 10);
        let mouse = MouseRows::default();
        mouse.begin(frame_area);
        let mut terminal = Terminal::new(TestBackend::new(120, 10)).unwrap();
        terminal
            .draw(|frame| {
                draw(
                    frame,
                    &mouse,
                    [Rect::default(), Rect::default(), frame.area(), Rect::default(), Rect::default()],
                    Some(&mixed),
                    None,
                    view,
                );
            })
            .unwrap();
        let text = buffer_text(&terminal);
        assert!(text.contains("1 spawned"), "{text}");
        assert!(!text.contains("2 spawned"), "{text}");
        assert_eq!(mouse.at(frame_area, 2, 2), Some((ListTarget::BlockingTaskGroups, 0)));

        let found = find_task(&mixed, RuntimeViewState::new(), 2).unwrap();
        assert_eq!(found.focus, RuntimeWorkersFocus::Blocking);
        assert_eq!(detail_task(&mixed, found).unwrap().task.task_id, 2);
    }

    #[test]
    fn worker_detail_preserves_active_task_and_park_activity() {
        let snapshot = active_worker_capture();
        let runtime = &snapshot.model().runtime().runtimes()[0];
        let detail = worker_detail(&snapshot, runtime, 0);
        let row = worker_row(7, &runtime.workers()[0]);
        assert_eq!(row.worker_index, 7);
        assert_eq!(row.state, "Running");
        assert_eq!(detail.thread_id, Some(1));
        assert_eq!(detail.current_task, Some(7));
        assert_eq!(detail.park_events, 1);
        assert_eq!(detail.unpark_events, 1);
        assert_eq!(detail.observed_tasks, 1);
        assert_eq!(detail.task_types, 1);
        assert_eq!(detail.metrics.poll_count, 0);
        assert_eq!(detail.blocking, BlockingWorkerSummary::default());

        let outcomes = blocking_outcome_capture();
        let runtime = &outcomes.model().runtime().runtimes()[0];
        let detail = worker_detail(&outcomes, runtime, 0);
        assert_eq!(detail.blocking.executions, 3);
        assert_eq!(detail.blocking.succeeded, 1);
        assert_eq!(detail.blocking.canceled, 1);
        assert_eq!(detail.blocking.panicked, 1);
        assert_eq!(detail.blocking.queue_time.samples, 3);
        assert_eq!(detail.blocking.execution_time.samples, 3);

        let unknown = prepare(vec![runtime_event(1, 1, EventKind::BlockingTaskStarted, 8, Some(7), 18, 0, 0)]);
        let runtime = &unknown.model().runtime().runtimes()[0];
        let worker = &runtime.workers()[0];
        assert_eq!(worker_row(0, worker).state, "Unknown");
        let detail = worker_detail(&unknown, runtime, 0);
        assert_eq!(detail.role, "Blocking");
        assert_eq!(detail.state, "Unknown");
    }

    #[test]
    fn task_rows_and_find_task_keep_first_execution_worker() {
        let snapshot = prepare(vec![
            runtime_event_for(1, 1, 1, 1, EventKind::WorkerStarted, 1, Some(1), 0, 1, 0),
            runtime_event_for(1, 2, 1, 2, EventKind::WorkerStarted, 2, Some(2), 0, 1, 0),
            runtime_event_for(1, 3, 1, 3, EventKind::WorkerStarted, 3, Some(3), 0, 1, 0),
            runtime_event_for(1, 1, 2, 4, EventKind::TaskSpawned, 8, Some(1), 0, 17, 0),
            runtime_event_for(1, 2, 2, 5, EventKind::TaskPollStarted, 8, Some(2), 17, 0, 0),
            runtime_event_for(1, 2, 3, 6, EventKind::TaskPollFinished, 8, Some(2), 17, 1, 0),
            runtime_event_for(1, 1, 3, 7, EventKind::TaskReady, 8, None, 17, 0, 0),
            runtime_event_for(1, 3, 2, 8, EventKind::TaskPollStarted, 8, Some(3), 17, 0, 0),
            runtime_event_for(1, 3, 3, 9, EventKind::TaskPollFinished, 8, Some(3), 17, 1, 0),
            runtime_event_for(1, 1, 4, 10, EventKind::TaskReady, 8, None, 17, 0, 0),
            runtime_event_for(1, 3, 4, 11, EventKind::TaskPollStarted, 8, Some(3), 17, 0, 0),
            runtime_event_for(1, 3, 5, 16, EventKind::TaskPollFinished, 8, Some(3), 17, 5, 0),
            runtime_event_for(1, 1, 5, 17, EventKind::TaskSpawned, 9, Some(1), 0, 18, 0),
            runtime_event_for(1, 1, 6, 18, EventKind::TaskSpawned, 10, Some(1), 0, 19, 0),
            runtime_event_for(1, 1, 7, 19, EventKind::TaskPollStarted, 10, Some(1), 19, 0, 0),
            runtime_event_for(1, 1, 8, 20, EventKind::TaskPollFinished, 10, Some(1), 19, 1, 0),
        ]);
        let runtime = &snapshot.model().runtime().runtimes()[0];
        let migrating = runtime.tasks().find(|task| task.key().task_id().get() == 8).unwrap();
        let local = task_row(&snapshot, migrating, Some(ThreadId::new(3)));
        assert_eq!(local.polls, 2);
        assert_eq!(local.maximum_poll, Some(5));

        let found = find_task(&snapshot, RuntimeViewState::new(), 8).unwrap();
        let workers = sorted_workers(&snapshot, runtime, found);
        assert_eq!(workers[found.asynchronous_selected].key().thread_id().map(ThreadId::get), Some(2));
    }

    #[test]
    fn stack_formatting_uses_symbols_and_falls_back_to_addresses() {
        let mut spawned = runtime_event(1, 1, EventKind::TaskSpawned, 8, None, 17, 17, 0);
        spawned.call_stack = vec![
            Address::new(0x1000),
            Address::new(0x2000),
            Address::new(0x3000),
            Address::new(0x4000),
        ];
        let snapshot = super::super::snapshot::prepare({
            let mut value = DecodedSnapshot::new();
            value.events = {
                let mut value = Events::new();
                value.recording = Policies::new().runtime_tasks(Policy::enabled());
                value.events = vec![spawned];
                value
            };
            value.symbols = vec![
                {
                    let mut value = Symbol::new(Address::new(0x1000));
                    value.name = Some("app::spawn".into());
                    value.filename = Some("src/task.rs".into());
                    value.line = Some(12);
                    value.column = Some(3);
                    value
                },
                {
                    let mut value = Symbol::new(Address::new(0x2000));
                    value.filename = Some("src/unknown.rs".into());
                    value.line = Some(20);
                    value
                },
                {
                    let mut value = Symbol::new(Address::new(0x4000));
                    value.name = Some("plain::symbol".into());
                    value
                },
            ];
            value
        })
        .unwrap();
        let runtime = &snapshot.model().runtime().runtimes()[0];
        let task = runtime.tasks().next().unwrap();
        let stack = task.spawn_stack().unwrap();
        let expected = [
            "app::spawn (src/task.rs:12:3)",
            "<unknown> (src/unknown.rs:20)",
            "0x3000",
            "plain::symbol",
        ];
        assert_eq!(format_stack(snapshot.model().capture(), &stack), expected);
        assert_eq!(task_summary(&snapshot, task, None, false, true).spawn_stack, expected);
        assert!(task_summary(&snapshot, task, None, false, false).spawn_stack.is_empty());
    }

    #[test]
    fn source_locations_format_exactly_and_prevent_redundant_ancestor_stacks() {
        let mut parent = runtime_event(2, 2, EventKind::TaskSpawned, 1, None, 0, 17, 0);
        parent.call_stack = vec![Address::new(0x1000)];
        let snapshot = super::super::snapshot::prepare({
            let mut value = DecodedSnapshot::new();
            value.events = {
                let mut value = Events::new();
                value.recording = Policies::new().runtime_tasks(Policy::enabled());
                value.events = vec![
                    runtime_event(1, 1, EventKind::WorkerStarted, 1, Some(1), 0, 1, 0),
                    parent,
                    runtime_event(3, 3, EventKind::TaskPollStarted, 1, None, 17, 0, 0),
                    runtime_event(4, 4, EventKind::TaskPollFinished, 1, None, 17, 1, 0),
                    runtime_event(5, 5, EventKind::TaskSpawned, 2, None, 1, 18, 0),
                    runtime_event(6, 6, EventKind::TaskPollStarted, 2, Some(1), 18, 0, 0),
                    runtime_event(7, 7, EventKind::TaskPollFinished, 2, Some(1), 18, 1, 0),
                ];
                value
            };
            value.sources = vec![runtime_location_source(17, "src/task.rs", 4, 5)];
            value.symbols = vec![{
                let mut value = Symbol::new(Address::new(0x1000));
                value.name = Some("app::parent".into());
                value.filename = Some("src/parent.rs".into());
                value.line = Some(12);
                value.column = Some(3);
                value
            }];
            value
        })
        .unwrap();
        let runtime = &snapshot.model().runtime().runtimes()[0];
        let parent = runtime.tasks().find(|task| task.key().task_id().get() == 1).unwrap();
        let task_location = parent.location().unwrap();
        assert_eq!(location(task_location), "src/task.rs:4:5");
        let parent_view = find_task(&snapshot, RuntimeViewState::new(), 1).unwrap();
        assert_eq!(
            detail_task_visible(&snapshot, parent_view, false, true).unwrap().task.spawn_stack,
            ["app::parent (src/parent.rs:12:3)"]
        );
        assert!(
            detail_task_visible(&snapshot, parent_view, false, false)
                .unwrap()
                .task
                .spawn_stack
                .is_empty()
        );
        let group = runtime.workers()[0]
            .task_groups()
            .iter()
            .find(|group| group.type_descriptor().map(TypeDescriptorId::get) == Some(17))
            .unwrap();
        assert_eq!(group_row(0, group).location.as_deref(), Some("src/task.rs:4:5"));

        let view = find_task(&snapshot, RuntimeViewState::new(), 2).unwrap();
        let detail = detail_task_visible(&snapshot, view, false, true).unwrap();
        assert_eq!(detail.ancestors.len(), 1);
        assert_eq!(detail.ancestors[0].spawned_at.as_deref(), Some("src/task.rs:4:5"));
        assert!(detail.ancestors[0].spawn_stack.is_empty());
        assert_eq!(detail.ancestors[0].metrics, ExecutionMetrics::default());

        let mut terminal = Terminal::new(TestBackend::new(120, 10)).unwrap();
        terminal
            .draw(|frame| {
                draw(
                    frame,
                    &MouseRows::default(),
                    [Rect::default(), Rect::default(), frame.area(), Rect::default(), Rect::default()],
                    Some(&snapshot),
                    None,
                    RuntimeViewState::new(),
                );
            })
            .unwrap();
        assert!(buffer_text(&terminal).contains("src/task.rs:4:5"));
    }

    #[test]
    fn column_layouts_preserve_responsive_labels_and_sort_targets() {
        let headings = |columns: Vec<Column<WorkerRow>>| columns.into_iter().map(|column| column.heading).collect::<Vec<_>>();
        assert_eq!(
            headings(worker_columns(RuntimeWorkersFocus::Asynchronous, true, 145)),
            [
                "Thread",
                "State",
                "Types",
                "Tasks",
                "Polls",
                "Parks",
                "Unparks",
                "Median poll",
                "Max poll",
                "Avg sched",
                "Max sched",
            ]
        );
        assert_eq!(
            headings(worker_columns(RuntimeWorkersFocus::Asynchronous, false, 100)),
            ["Thread", "State", "Types", "Tasks", "Polls", "Max poll", "Avg sched", "Max sched"]
        );
        assert_eq!(
            headings(worker_columns(RuntimeWorkersFocus::Asynchronous, false, 80)),
            ["Thread", "Polls", "Avg sched", "Max sched"]
        );
        assert_eq!(
            headings(worker_columns(RuntimeWorkersFocus::Blocking, true, 145)),
            [
                "Thread",
                "State",
                "Types",
                "Runs",
                "Succeeded",
                "Canceled",
                "Panicked",
                "Parks",
                "Unparks",
                "Avg queue",
                "Max queue",
                "Avg exec",
                "Max exec",
            ]
        );
        assert_eq!(
            headings(worker_columns(RuntimeWorkersFocus::Blocking, false, 100)),
            ["Thread", "Types", "Runs", "Succeeded", "Max queue", "Max exec"]
        );

        let group_headings = |blocking, wide| {
            group_columns(blocking, wide)
                .into_iter()
                .map(|column| column.heading)
                .collect::<Vec<_>>()
        };
        assert_eq!(
            group_headings(false, true),
            [
                "Spawned at",
                "Future B",
                "Total",
                "Live",
                "Polls",
                "Avg sched",
                "Max sched",
                "Avg poll",
                "Max poll"
            ]
        );
        assert_eq!(
            group_headings(false, false),
            ["Spawned at", "Future B", "Total", "Live", "Polls", "Max poll"]
        );
        assert_eq!(
            group_headings(true, true),
            [
                "Spawned at",
                "Closure B",
                "Total",
                "Live",
                "Runs",
                "Avg queue",
                "Max queue",
                "Avg exec",
                "Max exec"
            ]
        );
        assert_eq!(
            group_headings(true, false),
            ["Spawned at", "Closure B", "Total", "Live", "Runs", "Max queue", "Max exec"]
        );
        assert_eq!(
            group_columns(true, false)
                .into_iter()
                .map(|column| column.width)
                .collect::<Vec<_>>(),
            [42, 10, 8, 8, 10, 12, 12]
        );
    }

    #[test]
    fn find_task_resets_dependent_navigation_and_reports_missing_ids() {
        let snapshot = capture();
        let mut view = RuntimeViewState::new();
        view.runtime_selected = 7;
        view.focus = RuntimeWorkersFocus::Blocking;
        view.section = RuntimeSectionFocus::TaskTypes;
        view.asynchronous_selected = 4;
        view.blocking_selected = 5;
        view.asynchronous_task_selected = 6;
        view.blocking_task_selected = 7;
        view.task_selected = 8;
        view.selected_poll = Some((1, 2, 3));
        view.detail_mode = RuntimeDetailMode::Events;
        view.activity_scroll = 9;
        view.events.event_selected = 10;

        let found = find_task(&snapshot, view, u64::MAX - 1).unwrap();
        assert_eq!(found.runtime_selected, 0);
        assert_eq!(found.focus, RuntimeWorkersFocus::Asynchronous);
        assert_eq!(found.asynchronous_selected, 0);
        assert_eq!(found.asynchronous_task_selected, 0);
        assert_eq!(found.task_selected, 29);
        assert_eq!(found.selected_poll, None);
        assert_eq!(found.section, RuntimeSectionFocus::GroupTasks);
        assert!(found.group_selected_explicitly);
        assert!(found.task_selected_explicitly);
        assert_eq!(found.detail_mode, RuntimeDetailMode::Task);
        assert_eq!(found.activity_scroll, 0);
        assert_eq!(found.events.event_selected, 0);

        assert_eq!(
            find_task(&snapshot, RuntimeViewState::new(), 123_456).unwrap_err(),
            "Task #123456 is not retained in this snapshot."
        );

        let unknown = prepare(vec![event(1, EventKind::TaskReady, 42, None, 0)]);
        assert_eq!(
            find_task(&unknown, RuntimeViewState::new(), 42).unwrap_err(),
            "Task #42 has no retained async or blocking category."
        );
    }

    #[test]
    fn parent_hierarchy_and_async_group_details_use_retained_model_data() {
        let snapshot = prepare(vec![
            runtime_event(1, 1, EventKind::WorkerStarted, 1, Some(1), 0, 1, 0),
            runtime_event(2, 2, EventKind::TaskSpawned, 1, None, 0, 17, 33),
            runtime_event(3, 3, EventKind::TaskPollStarted, 1, Some(1), 17, 0, 0),
            runtime_event(4, 5, EventKind::TaskPollFinished, 1, Some(1), 17, 2, 0),
            runtime_event(5, 6, EventKind::TaskSpawned, 2, None, 1, 17, 33),
            runtime_event(6, 7, EventKind::TaskPollStarted, 2, Some(1), 17, 0, 0),
            runtime_event(7, 10, EventKind::TaskPollFinished, 2, Some(1), 17, 3, 0),
        ]);
        let runtime = &snapshot.model().runtime().runtimes()[0];
        let worker = &runtime.workers()[0];
        let group = worker
            .task_groups()
            .iter()
            .find(|group| group.kind() == &TaskKind::Asynchronous)
            .unwrap();
        let child = group.tasks().find(|task| task.key().task_id().get() == 2).unwrap();
        let worker_row = worker_row(0, worker);
        assert_eq!(worker_row.thread_id, Some(1));
        assert_eq!(worker_row.task_types, 1);
        assert_eq!(worker_row.tasks, 2);
        assert_eq!(worker_row.polls, 2);
        assert_eq!(worker_row.maximum_poll, Some(3));
        let group_row = group_row(0, group);
        assert_eq!(group_row.descriptor, Some(17));
        assert_eq!(group_row.body_size, Some(32));
        assert_eq!(group_row.tasks, 2);
        assert_eq!(group_row.active, 2);
        assert_eq!(group_row.polls_or_runs, 2);
        assert_eq!(group_row.maximum_duration, Some(3));
        let child_row = task_row(&snapshot, child, worker.key().thread_id());
        assert_eq!(child_row.state, "Waiting");
        assert_eq!(child_row.operations, 0);
        assert_eq!(child_row.polls, 1);
        assert_eq!(child_row.maximum_poll, Some(3));
        assert_eq!(child_row.queue, None);
        assert_eq!(child_row.execution, None);
        let child_summary = task_summary(&snapshot, child, worker.key().thread_id(), true, true);
        assert_eq!(child_summary.parent_id, Some(1));
        assert_eq!(child_summary.future_size_bytes, Some(32));
        assert_eq!(child_summary.operations, 0);
        assert_eq!(child_summary.metrics.poll_count, 1);
        assert_eq!(child_summary.metrics.max_poll_nanos, Some(3));
        let GroupDetail::Asynchronous(group_summary) = group_detail(group) else {
            panic!("asynchronous group must produce asynchronous details");
        };
        assert_eq!(group_summary.type_descriptor_id, Some(17));
        assert_eq!(group_summary.outcomes.tasks, 2);
        assert_eq!(group_summary.outcomes.active, 2);
        assert_eq!(group_summary.outcomes.workers, 1);
        assert_eq!(group_summary.polls, 2);
        assert_eq!(group_summary.ready_time, DurationSummary::default());
        assert_eq!(
            group_summary.poll_time,
            DurationSummary {
                samples: 2,
                total_nanos: 5,
                max_nanos: Some(3),
            }
        );
        assert_eq!(group_summary.poll_samples, [2, 3]);

        let view = find_task(&snapshot, RuntimeViewState::new(), 2).unwrap();
        let detail = detail_task_visible(&snapshot, view, true, true).unwrap();
        assert_eq!(detail.ancestors.len(), 1);
        assert_eq!(detail.ancestors[0].task_id, 1);
        assert_eq!(detail.ancestors[0].future_size_bytes, Some(32));
        assert_eq!(detail.ancestors[0].metrics, ExecutionMetrics::default());
        let without_hierarchy = detail_task_visible(&snapshot, view, true, false).unwrap();
        assert!(without_hierarchy.ancestors.is_empty());
    }

    #[test]
    fn ancestor_queries_stop_at_cycles_and_missing_parents() {
        let snapshot = prepare(vec![
            runtime_event(1, 1, EventKind::WorkerStarted, 1, Some(1), 0, 1, 0),
            runtime_event(2, 2, EventKind::TaskSpawned, 1, None, 2, 17, 0),
            runtime_event(3, 3, EventKind::TaskPollStarted, 1, Some(1), 17, 0, 0),
            runtime_event(4, 4, EventKind::TaskPollFinished, 1, Some(1), 17, 1, 0),
            runtime_event(5, 5, EventKind::TaskSpawned, 2, None, 1, 18, 0),
            runtime_event(6, 6, EventKind::TaskPollStarted, 2, Some(1), 18, 0, 0),
            runtime_event(7, 7, EventKind::TaskPollFinished, 2, Some(1), 18, 1, 0),
            runtime_event(8, 8, EventKind::TaskSpawned, 3, None, 99, 19, 0),
            runtime_event(9, 9, EventKind::TaskPollStarted, 3, Some(1), 19, 0, 0),
            runtime_event(10, 10, EventKind::TaskPollFinished, 3, Some(1), 19, 1, 0),
        ]);
        let cycle_view = find_task(&snapshot, RuntimeViewState::new(), 1).unwrap();
        let cycle = detail_task_visible(&snapshot, cycle_view, false, true).unwrap();
        assert_eq!(cycle.ancestors.len(), 1);
        assert_eq!(cycle.ancestors[0].task_id, 2);
        assert_eq!(cycle.ancestors[0].parent_id, Some(1));

        let missing_view = find_task(&snapshot, RuntimeViewState::new(), 3).unwrap();
        assert!(
            detail_task_visible(&snapshot, missing_view, false, true)
                .unwrap()
                .ancestors
                .is_empty()
        );

        let chain = prepare(vec![
            runtime_event(1, 1, EventKind::WorkerStarted, 1, Some(1), 0, 1, 0),
            runtime_event(2, 2, EventKind::TaskSpawned, 1, None, 2, 17, 0),
            runtime_event(3, 3, EventKind::TaskPollStarted, 1, Some(1), 17, 0, 0),
            runtime_event(4, 4, EventKind::TaskPollFinished, 1, Some(1), 17, 1, 0),
            runtime_event(5, 5, EventKind::TaskSpawned, 2, None, 3, 18, 0),
            runtime_event(6, 6, EventKind::TaskPollStarted, 2, Some(1), 18, 0, 0),
            runtime_event(7, 7, EventKind::TaskPollFinished, 2, Some(1), 18, 1, 0),
            runtime_event(8, 8, EventKind::TaskSpawned, 3, None, 0, 19, 0),
            runtime_event(9, 9, EventKind::TaskPollStarted, 3, Some(1), 19, 0, 0),
            runtime_event(10, 10, EventKind::TaskPollFinished, 3, Some(1), 19, 1, 0),
        ]);
        let view = find_task(&chain, RuntimeViewState::new(), 1).unwrap();
        let detail = detail_task_visible(&chain, view, false, true).unwrap();
        assert_eq!(detail.ancestors.iter().map(|ancestor| ancestor.task_id).collect::<Vec<_>>(), [2, 3]);
    }

    #[test]
    fn full_runtime_render_exposes_worker_group_task_and_detail_tables() {
        let snapshot = capture();
        let mut view = RuntimeViewState::new();
        view.group_selected_explicitly = true;
        let mut terminal = Terminal::new(TestBackend::new(180, 50)).unwrap();
        let mouse = MouseRows::default();
        mouse.begin(Rect::new(0, 0, 180, 50));
        terminal
            .draw(|frame| {
                let [workers, worker, groups, tasks, detail] = Layout::vertical([
                    Constraint::Length(10),
                    Constraint::Length(8),
                    Constraint::Length(10),
                    Constraint::Length(10),
                    Constraint::Min(0),
                ])
                .areas(frame.area());
                draw(frame, &mouse, [workers, worker, groups, tasks, detail], Some(&snapshot), None, view);
            })
            .unwrap();
        let text = buffer_text(&terminal);
        for expected in [
            "Runtime:",
            "Async workers",
            "Blocking workers",
            "Async Workers",
            "Task Types",
            "30 spawned",
            "Tasks",
            "1-25 of 30",
            "Task Type Details",
        ] {
            assert!(text.contains(expected), "missing {expected:?} in {text}");
        }
        assert_eq!(
            &trimmed_area_lines(&terminal, Rect::new(0, 0, 180, 10))[..4],
            [
                "Runtime: runtime #1 (#1) | Async workers | Blocking workers",
                "┌ Async Workers · 1-1 of 1 · 30 live tasks ────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────┐",
                "│Thread▲            State     Types  Tasks    Polls   Parks   Unparks  Median poll     Max poll    Avg sched    Max sched                                                          │",
                "│#1                 Running       1     30       30       0         0          1ns          1ns            -            -                                                          │",
            ]
        );
        assert_eq!(
            &trimmed_area_lines(&terminal, Rect::new(0, 10, 180, 8))[..6],
            [
                "┌ Async Worker Activity ───────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────┐",
                "│Thread       : -                                                                                                                                                                  │",
                "│Current task : -                                                                                                                                                                  │",
                "│Park events  : 0                                                                                                                                                                  │",
                "│Unpark events: 0                                                                                                                                                                  │",
                "└──────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────┘",
            ]
        );
        assert_eq!(
            &trimmed_area_lines(&terminal, Rect::new(0, 18, 180, 10))[..3],
            [
                "┌ Async Task Types · #1 · 1-1 of 1 · 30 spawned ───────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────┐",
                "│Spawned at                                   Future B    Total     Live     Polls▼    Avg sched    Max sched     Avg poll     Max poll                                            │",
                "│#17                                                 -       30       30         30            -            -          1ns          1ns                                            │",
            ]
        );
        assert_eq!(
            &trimmed_area_lines(&terminal, Rect::new(0, 28, 180, 10))[..3],
            [
                "┌ Tasks · 1-25 of 30 ──────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────┐",
                "│Task▲                 State           Ops        Polls     Max poll                                                                                                               │",
                "│#1                    Waiting           0            1          1ns                                                                                                               │",
            ]
        );
        assert_eq!(
            &trimmed_area_lines(&terminal, Rect::new(0, 38, 180, 12))[..8],
            [
                "┌ Task Type Details ───────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────┐",
                "│Identity                                                                                                                                                                          │",
                "│Spawned at: descriptor #17                                                                                                                                                        │",
                "│Outcomes                                                                                                                                                                          │",
                "│Succeeded : 0                                                                                                                                                                     │",
                "│Canceled  : 0                                                                                                                                                                     │",
                "│Panicked  : 0                                                                                                                                                                     │",
                "└──────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────┘",
            ]
        );
        assert_eq!(terminal.backend().buffer()[(0, 38)].style().fg, Some(Color::Cyan));
    }

    #[test]
    #[expect(
        clippy::too_many_lines,
        reason = "one chronological fixture verifies task, group, worker, interval, and histogram metrics"
    )]
    fn scheduling_metrics_include_activation_without_attaching_it_to_the_first_poll() {
        let timed = |sequence, ticks, kind, task, worker, value| {
            event(sequence, kind, task, worker, value).timestamp(EventTimestamp::from_ticks(ticks))
        };
        let snapshot = super::super::snapshot::prepare({
            let mut value = seismograph::snapshot::DecodedSnapshot::default();
            value.events = {
                let mut value = Events::new();
                value.recording = Policies::new().runtime_tasks(Policy::enabled());
                value.events = vec![
                    timed(1, 0, EventKind::WorkerStarted, 1, Some(1), 1),
                    timed(2, 20_000_000, EventKind::TaskMaterialized, 7, Some(1), 15_000_000),
                    timed(3, 24_000_000, EventKind::TaskPollStarted, 7, Some(1), 0),
                    timed(4, 25_000_000, EventKind::TaskPollFinished, 7, Some(1), 1_000_000),
                    timed(5, 27_000_000, EventKind::TaskReady, 7, None, 0),
                    timed(6, 28_000_000, EventKind::TaskPollStarted, 7, Some(1), 0),
                    timed(7, 29_000_000, EventKind::TaskPollFinished, 7, Some(1), 1_000_000),
                    timed(8, 30_000_000, EventKind::TaskMaterialized, 8, Some(1), 12_000_000),
                ];
                value
            };
            value
        })
        .unwrap();
        let runtime = &snapshot.model().runtime().runtimes()[0];
        let worker = &runtime.workers()[0];
        let group = &worker.task_groups()[0];
        let metrics = task_metrics(group.tasks().next().unwrap(), worker.key().thread_id());
        assert_eq!(&*metrics.ready_samples, &[15_000_000, 1_000_000]);
        assert_eq!(
            &*metrics.ready,
            &[
                Interval {
                    start: 5_000_000,
                    end: 20_000_000
                },
                Interval {
                    start: 27_000_000,
                    end: 28_000_000
                }
            ]
        );
        assert_eq!(metrics.poll_executions[0].scheduling_delay_nanos, None);
        assert_eq!(metrics.poll_executions[1].scheduling_delay_nanos, Some(1_000_000));
        assert_eq!(
            metrics.polls,
            [
                Interval {
                    start: 24_000_000,
                    end: 25_000_000,
                },
                Interval {
                    start: 28_000_000,
                    end: 29_000_000,
                },
            ]
        );
        assert_eq!(
            metrics.poll_executions.iter().map(|poll| poll.identity).collect::<Vec<_>>(),
            [
                Some(PollIdentity {
                    thread_id: 1,
                    finish_sequence: 4,
                }),
                Some(PollIdentity {
                    thread_id: 1,
                    finish_sequence: 7,
                }),
            ]
        );
        let detail = worker_detail(&snapshot, runtime, 0);
        assert_eq!(detail.scheduling_samples, [15_000_000, 1_000_000, 12_000_000]);
        assert_eq!(
            detail.scheduling_time,
            DurationSummary {
                samples: 3,
                total_nanos: 28_000_000,
                max_nanos: Some(15_000_000),
            }
        );
        assert_eq!(detail.ready_time, detail.scheduling_time);
        assert_eq!(detail.metrics.poll_count, 2);
        assert_eq!(detail.metrics.max_poll_nanos, Some(1_000_000));
        assert_eq!(detail.metrics.median_poll_nanos, Some(1_000_000));
        assert_eq!(detail.metrics.ready_samples.as_ref(), [15_000_000, 1_000_000, 12_000_000]);
        assert_eq!(
            detail.metrics.ready.as_ref(),
            [Interval {
                start: 5_000_000,
                end: 30_000_000,
            }]
        );
        let GroupDetail::Asynchronous(group_detail) = group_detail(group) else {
            panic!("asynchronous group must produce asynchronous details");
        };
        assert_eq!(
            group_detail.ready_time,
            DurationSummary {
                samples: 3,
                total_nanos: 28_000_000,
                max_nanos: Some(15_000_000),
            }
        );
        assert_eq!(
            detail.window,
            Some(TimeWindow {
                start: 5_000_000,
                end: 30_000_000
            })
        );
        // Three waits cross the highlight threshold even though only two polls finished.
        assert_eq!(
            worker_style(RuntimeWorkersFocus::Asynchronous, 145)(&worker_row(0, worker), 10).fg,
            Some(Color::Yellow)
        );
        assert_eq!(group_style(false, true)(&group_row(0, group), 6).fg, Some(Color::Yellow));
    }

    #[test]
    fn runtime_task_grid_pages_exactly_twenty_five_and_finds_full_width_ids() {
        let capture = capture();
        let mut view = RuntimeViewState::new();
        view.section = RuntimeSectionFocus::GroupTasks;
        view.task_sort = RuntimeTaskRowSort::Queue;
        view.group_selected_explicitly = true;
        view.task_selected = 25;
        let mut terminal = Terminal::new(TestBackend::new(180, 60)).unwrap();
        terminal
            .draw(|frame| {
                let [workers, worker, groups, tasks, detail] = Layout::vertical([Constraint::Length(8); 5]).areas(frame.area());
                draw(
                    frame,
                    &MouseRows::default(),
                    [workers, worker, groups, tasks, detail],
                    Some(&capture),
                    None,
                    view,
                );
            })
            .unwrap();
        let text = terminal
            .backend()
            .buffer()
            .content()
            .iter()
            .map(ratatui::buffer::Cell::symbol)
            .collect::<String>();
        assert!(text.contains("26-30 of 30"), "{text}");

        let found = find_task(&capture, RuntimeViewState::new(), u64::MAX - 1).unwrap();
        assert_eq!(found.task_selected, 29);
        assert!(found.task_selected_explicitly);
        assert_eq!(found.section, RuntimeSectionFocus::GroupTasks);
    }

    #[test]
    fn task_grid_cache_distinguishes_absent_and_maximum_type_descriptors() {
        let typed_event = |sequence, kind, task, worker, type_id: Option<u64>| {
            let mut event = event(sequence, kind, task, worker, 0);
            if let EventPayload::Runtime(runtime) = &mut event.payload {
                runtime.type_id = type_id.and_then(TypeDescriptorId::from_raw);
                runtime.related_id = 0;
            }
            event
        };
        let snapshot = super::super::snapshot::prepare({
            let mut value = seismograph::snapshot::DecodedSnapshot::default();
            value.events = {
                let mut value = Events::new();
                value.clock = EventClock::ProcessMonotonic;
                value.recording = Policies::new().runtime_tasks(Policy::enabled());
                value.events = vec![
                    event(1, EventKind::WorkerStarted, 1, Some(1), 1),
                    typed_event(2, EventKind::TaskSpawned, 1, None, None),
                    typed_event(3, EventKind::TaskPollStarted, 1, Some(1), None),
                    typed_event(4, EventKind::TaskPollFinished, 1, Some(1), None),
                    typed_event(5, EventKind::TaskSpawned, 2, None, Some(u64::MAX)),
                    typed_event(6, EventKind::TaskPollStarted, 2, Some(1), Some(u64::MAX)),
                    typed_event(7, EventKind::TaskPollFinished, 2, Some(1), Some(u64::MAX)),
                ];
                value
            };
            value
        })
        .unwrap();
        let runtime = &snapshot.model().runtime().runtimes()[0];
        let worker = runtime
            .workers()
            .iter()
            .find(|worker| worker.key().thread_id().is_some_and(|id| id.get() == 1))
            .unwrap();
        let mut grid = Grid::default();
        let view = RuntimeViewState::new();
        for (descriptor, task_id) in [(None, 1), (Some(u64::MAX), 2), (None, 1)] {
            let group = worker
                .task_groups()
                .iter()
                .find(|group| group.type_descriptor().map(TypeDescriptorId::get) == descriptor)
                .unwrap();
            let page = load_tasks(&mut grid, &snapshot, runtime, worker, group, view);
            assert_eq!(page.selected(0).unwrap().key.task_id().get(), task_id);
        }
    }

    #[test]
    fn each_runtime_panel_draws_independently() {
        let snapshot = capture();
        let mut view = RuntimeViewState::new();
        view.group_selected_explicitly = true;
        let expected = [
            "Async Workers",
            "Async Worker Activity",
            "Async Task Types",
            "Tasks · 1-25 of 30",
            "Task Type Details",
        ];
        for (index, expected) in expected.into_iter().enumerate() {
            let mut terminal = Terminal::new(TestBackend::new(100, 12)).unwrap();
            terminal
                .draw(|frame| {
                    let mut areas = [Rect::default(); 5];
                    areas[index] = frame.area();
                    draw(frame, &MouseRows::default(), areas, Some(&snapshot), None, view);
                })
                .unwrap();
            let text = buffer_text(&terminal);
            assert!(text.contains(expected), "panel {index} missing {expected:?}: {text}");
        }
    }

    #[test]
    fn worker_tabs_runtime_label_and_width_boundaries_render_exactly() {
        let snapshot = multi_runtime_capture();
        let mut view = RuntimeViewState::new();
        view.runtime_selected = 1;
        view.section = RuntimeSectionFocus::Workers;
        let frame_area = Rect::new(0, 0, 120, 10);
        let mouse = MouseRows::default();
        mouse.begin(frame_area);
        let mut terminal = Terminal::new(TestBackend::new(120, 10)).unwrap();
        terminal
            .draw(|frame| {
                draw(
                    frame,
                    &mouse,
                    [frame.area(), Rect::default(), Rect::default(), Rect::default(), Rect::default()],
                    Some(&snapshot),
                    None,
                    view,
                );
            })
            .unwrap();
        let label = "Runtime: runtime #2 (#2) [2/2] · [/] select";
        assert!(trimmed_area_lines(&terminal, frame_area)[0].starts_with(label));
        let async_x = u16::try_from(label.chars().count() + 3).unwrap();
        assert_eq!(mouse.at(frame_area, async_x - 1, 0), None);
        assert_eq!(mouse.at(frame_area, async_x, 0), Some((ListTarget::AsynchronousWorkersTab, 0)));
        assert_eq!(mouse.at(frame_area, async_x + 12, 0), Some((ListTarget::AsynchronousWorkersTab, 0)));
        assert_eq!(mouse.at(frame_area, async_x + 13, 0), None);
        assert_eq!(mouse.at(frame_area, async_x + 15, 0), None);
        assert_eq!(mouse.at(frame_area, async_x + 16, 0), Some((ListTarget::BlockingWorkersTab, 0)));
        assert_eq!(mouse.at(frame_area, async_x + 31, 0), Some((ListTarget::BlockingWorkersTab, 0)));
        assert_eq!(mouse.at(frame_area, async_x + 32, 0), None);
        assert_eq!(terminal.backend().buffer()[(0, 1)].style().fg, Some(Color::Cyan));

        for (width, median_visible) in [(144, false), (145, true)] {
            let mut terminal = Terminal::new(TestBackend::new(width, 10)).unwrap();
            terminal
                .draw(|frame| {
                    draw(
                        frame,
                        &MouseRows::default(),
                        [frame.area(), Rect::default(), Rect::default(), Rect::default(), Rect::default()],
                        Some(&snapshot),
                        None,
                        RuntimeViewState::new(),
                    );
                })
                .unwrap();
            assert_eq!(buffer_text(&terminal).contains("Median poll"), median_visible, "width {width}");
        }

        view.runtime_selected = 0;
        view.asynchronous_worker_sort = RuntimeWorkerSort::Parks;
        let mut terminal = Terminal::new(TestBackend::new(80, 10)).unwrap();
        terminal
            .draw(|frame| {
                draw(
                    frame,
                    &MouseRows::default(),
                    [frame.area(), Rect::default(), Rect::default(), Rect::default(), Rect::default()],
                    Some(&snapshot),
                    None,
                    view,
                );
            })
            .unwrap();
        let text = buffer_text(&terminal);
        assert!(text.contains("Thread▲"), "{text}");
        assert!(!text.contains("Polls▲"), "{text}");
    }

    #[test]
    fn nonzero_worker_and_group_selections_drive_rows_and_details() {
        let snapshot = multi_runtime_capture();
        let selected = table_ui::selection_style(true);
        let mut view = RuntimeViewState::new();
        view.asynchronous_selected = 1;
        view.section = RuntimeSectionFocus::Workers;
        let mut terminal = Terminal::new(TestBackend::new(120, 12)).unwrap();
        terminal
            .draw(|frame| {
                draw(
                    frame,
                    &MouseRows::default(),
                    [frame.area(), Rect::default(), Rect::default(), Rect::default(), Rect::default()],
                    Some(&snapshot),
                    None,
                    view,
                );
            })
            .unwrap();
        assert_ne!(terminal.backend().buffer()[(2, 3)].style().bg, selected.bg);
        assert_eq!(terminal.backend().buffer()[(2, 4)].style().bg, selected.bg);

        view.asynchronous_selected = 0;
        view.asynchronous_task_selected = 1;
        view.section = RuntimeSectionFocus::TaskTypes;
        terminal
            .draw(|frame| {
                draw(
                    frame,
                    &MouseRows::default(),
                    [Rect::default(), Rect::default(), frame.area(), Rect::default(), Rect::default()],
                    Some(&snapshot),
                    None,
                    view,
                );
            })
            .unwrap();
        assert_ne!(terminal.backend().buffer()[(2, 2)].style().bg, selected.bg);
        assert_eq!(terminal.backend().buffer()[(2, 3)].style().bg, selected.bg);
    }

    #[test]
    fn group_detail_cache_tracks_nonzero_group_selection() {
        let snapshot = multi_runtime_capture();
        let mut view = RuntimeViewState::new();
        view.group_selected_explicitly = true;
        view.detail_mode = RuntimeDetailMode::Group;
        view.task_type_sort = RuntimeTaskTypeSort::Total;
        view.task_type_sort_descending = true;
        let mut terminal = Terminal::new(TestBackend::new(120, 12)).unwrap();
        terminal
            .draw(|frame| {
                draw(
                    frame,
                    &MouseRows::default(),
                    [Rect::default(), Rect::default(), Rect::default(), Rect::default(), frame.area()],
                    Some(&snapshot),
                    None,
                    view,
                );
            })
            .unwrap();
        assert!(buffer_text(&terminal).contains("descriptor #17"));

        view.asynchronous_task_selected = 1;
        terminal
            .draw(|frame| {
                draw(
                    frame,
                    &MouseRows::default(),
                    [Rect::default(), Rect::default(), Rect::default(), Rect::default(), frame.area()],
                    Some(&snapshot),
                    None,
                    view,
                );
            })
            .unwrap();
        let text = buffer_text(&terminal);
        assert!(text.contains("descriptor #19"), "{text}");
        assert!(!text.contains("descriptor #17"), "{text}");
    }

    #[test]
    fn blocking_runtime_render_uses_blocking_columns_and_metrics() {
        let snapshot = blocking_capture();
        let mut view = RuntimeViewState::new();
        view.focus = RuntimeWorkersFocus::Blocking;
        view.group_selected_explicitly = true;
        let mut terminal = Terminal::new(TestBackend::new(180, 50)).unwrap();
        terminal
            .draw(|frame| {
                let [workers, worker, groups, tasks, detail] = Layout::vertical([
                    Constraint::Length(10),
                    Constraint::Length(8),
                    Constraint::Length(10),
                    Constraint::Length(10),
                    Constraint::Min(0),
                ])
                .areas(frame.area());
                draw(
                    frame,
                    &MouseRows::default(),
                    [workers, worker, groups, tasks, detail],
                    Some(&snapshot),
                    None,
                    view,
                );
            })
            .unwrap();
        let text = buffer_text(&terminal);
        for expected in [
            "Blocking Workers",
            "Runs",
            "Succeeded",
            "Avg queue",
            "Max exec",
            "Blocking Task Types",
            "Closure B",
            "Queue",
            "Execution",
        ] {
            assert!(text.contains(expected), "missing {expected:?}: {text}");
        }
        assert_eq!(
            &trimmed_area_lines(&terminal, Rect::new(0, 0, 180, 10))[..4],
            [
                "Runtime: runtime #1 (#1) | Async workers | Blocking workers",
                "┌ Blocking Workers · 1-1 of 1 · 0 live tasks ──────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────┐",
                "│Thread▲            State     Types   Runs Succeeded Canceled Panicked   Parks   Unparks    Avg queue    Max queue     Avg exec     Max exec                                       │",
                "│#1                 Running       1      1         1        0        0       0         0          7ns          7ns         10ns         10ns                                       │",
            ]
        );
        assert_eq!(
            trimmed_area_lines(&terminal, Rect::new(0, 10, 180, 8)),
            [
                "┌ Blocking Worker Activity ────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────┐",
                "│Thread           : -                                                                                                                                                              │",
                "│Current task     : -                                                                                                                                                              │",
                "│Queue samples    : 1                                                                                                                                                              │",
                "│Total queue wait : 7ns                                                                                                                                                            │",
                "│Execution samples: 1                                                                                                                                                              │",
                "│Total execution  : 10ns                                                                                                                                                           │",
                "└──────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────┘",
            ]
        );
        assert_eq!(terminal.backend().buffer()[(0, 38)].style().fg, Some(Color::Cyan));
    }

    #[test]
    fn group_and_task_panels_honor_width_boundaries_and_header_targets() {
        let blocking = blocking_capture();
        let mut blocking_view = RuntimeViewState::new();
        blocking_view.focus = RuntimeWorkersFocus::Blocking;
        blocking_view.section = RuntimeSectionFocus::TaskTypes;
        blocking_view.task_type_sort = RuntimeTaskTypeSort::MaximumDuration;
        for (width, average_visible) in [(144, false), (145, true)] {
            let mut terminal = Terminal::new(TestBackend::new(width, 10)).unwrap();
            terminal
                .draw(|frame| {
                    draw(
                        frame,
                        &MouseRows::default(),
                        [Rect::default(), Rect::default(), frame.area(), Rect::default(), Rect::default()],
                        Some(&blocking),
                        None,
                        blocking_view,
                    );
                })
                .unwrap();
            let text = buffer_text(&terminal);
            assert!(text.contains("Blocking Task Types"), "{text}");
            assert_eq!(text.contains("Avg queue"), average_visible, "width {width}");
            assert!(text.contains("Max exec▼"), "width {width}: {text}");
        }

        blocking_view.task_type_sort = RuntimeTaskTypeSort::AverageDuration;
        let mut terminal = Terminal::new(TestBackend::new(144, 10)).unwrap();
        terminal
            .draw(|frame| {
                draw(
                    frame,
                    &MouseRows::default(),
                    [Rect::default(), Rect::default(), frame.area(), Rect::default(), Rect::default()],
                    Some(&blocking),
                    None,
                    blocking_view,
                );
            })
            .unwrap();
        let text = buffer_text(&terminal);
        assert!(text.contains("Spawned at▼"), "{text}");
        assert!(!text.contains("Closure B▼"), "{text}");

        let hot = blocking_outcome_capture();
        let mut hot_view = RuntimeViewState::new();
        hot_view.focus = RuntimeWorkersFocus::Blocking;
        hot_view.section = RuntimeSectionFocus::Workers;
        for (width, queue_x, execution_x) in [(144, 84, 97), (145, 97, 123)] {
            let mut terminal = Terminal::new(TestBackend::new(width, 10)).unwrap();
            terminal
                .draw(|frame| {
                    draw(
                        frame,
                        &MouseRows::default(),
                        [Rect::default(), Rect::default(), frame.area(), Rect::default(), Rect::default()],
                        Some(&hot),
                        None,
                        hot_view,
                    );
                })
                .unwrap();
            assert_eq!(terminal.backend().buffer()[(queue_x, 2)].style().fg, Some(Color::Yellow));
            assert_eq!(terminal.backend().buffer()[(execution_x, 2)].style().fg, Some(Color::Yellow));
        }

        let snapshot = capture();
        for (width, state_x) in [(99, 10), (100, 23)] {
            let frame_area = Rect::new(0, 0, width, 10);
            let mouse = MouseRows::default();
            mouse.begin(frame_area);
            let mut terminal = Terminal::new(TestBackend::new(width, 10)).unwrap();
            let mut view = RuntimeViewState::new();
            view.section = RuntimeSectionFocus::GroupTasks;
            terminal
                .draw(|frame| {
                    draw(
                        frame,
                        &mouse,
                        [Rect::default(), Rect::default(), Rect::default(), frame.area(), Rect::default()],
                        Some(&snapshot),
                        None,
                        view,
                    );
                })
                .unwrap();
            assert_eq!(
                mouse.at(frame_area, state_x, 1),
                Some((ListTarget::RuntimeTaskHeader(RuntimeTaskRowSort::State), 0)),
                "width {width}"
            );
            assert_eq!(terminal.backend().buffer()[(0, 0)].style().fg, Some(Color::Cyan));
            let text = buffer_text(&terminal);
            assert!(text.contains("Task▲"), "width {width}: {text}");
            assert!(!text.contains("State▲"), "width {width}: {text}");
            assert!(
                trimmed_area_lines(&terminal, frame_area)[1].starts_with("│Task▲"),
                "width {width}: {text}"
            );
        }
    }

    #[test]
    #[expect(
        clippy::too_many_lines,
        reason = "one boundary matrix covers every responsive worker, group, and task hotspot mapping"
    )]
    fn responsive_hotspot_styles_follow_the_visible_metrics() {
        let asynchronous = WorkerRow {
            maximum_scheduling: Some(10_000_000),
            scheduling_samples: 3,
            ..WorkerRow::default()
        };
        let blocking = WorkerRow {
            maximum_queue: Some(50_000_000),
            runs: 3,
            ..WorkerRow::default()
        };
        let blocking_group = GroupRow {
            maximum_wait: Some(50_000_000),
            polls_or_runs: 3,
            wait_samples: 3,
            ..GroupRow::default()
        };
        for width in [80, 105, 150] {
            let asynchronous_columns = worker_columns(RuntimeWorkersFocus::Asynchronous, width >= 145, width);
            let scheduling = asynchronous_columns
                .iter()
                .position(|column| {
                    column.target
                        == ListTarget::RuntimeWorkerHeader(RuntimeWorkersFocus::Asynchronous, RuntimeWorkerSort::MaximumScheduling)
                })
                .unwrap();
            assert_eq!(
                worker_style(RuntimeWorkersFocus::Asynchronous, width)(&asynchronous, scheduling).fg,
                Some(Color::Yellow),
                "async scheduling at width {width}"
            );

            let blocking_columns = worker_columns(RuntimeWorkersFocus::Blocking, width >= 145, width);
            let queue = blocking_columns
                .iter()
                .position(|column| {
                    column.target == ListTarget::RuntimeWorkerHeader(RuntimeWorkersFocus::Blocking, RuntimeWorkerSort::MaximumQueue)
                })
                .unwrap();
            assert_eq!(
                worker_style(RuntimeWorkersFocus::Blocking, width)(&blocking, queue).fg,
                Some(Color::Yellow),
                "blocking worker queue at width {width}"
            );

            let blocking_group_columns = group_columns(true, width >= 145);
            let queue = blocking_group_columns
                .iter()
                .position(|column| column.target == ListTarget::RuntimeTaskTypeHeader(RuntimeTaskTypeSort::MaximumReadyOrQueue))
                .unwrap();
            assert_eq!(
                group_style(true, width >= 145)(&blocking_group, queue).fg,
                Some(Color::Yellow),
                "blocking group queue at width {width}"
            );
        }
        assert_eq!(
            worker_hotspot_columns(&asynchronous, RuntimeWorkersFocus::Asynchronous, 80),
            [(3, true), (usize::MAX, false)]
        );
        assert_eq!(
            worker_hotspot_columns(&asynchronous, RuntimeWorkersFocus::Asynchronous, 105),
            [(5, false), (7, true)]
        );
        assert_eq!(
            worker_hotspot_columns(&asynchronous, RuntimeWorkersFocus::Asynchronous, 150),
            [(8, false), (10, true)]
        );
        assert_eq!(
            worker_hotspot_columns(&asynchronous, RuntimeWorkersFocus::Asynchronous, 94),
            [(3, true), (usize::MAX, false)]
        );
        assert_eq!(
            worker_hotspot_columns(&asynchronous, RuntimeWorkersFocus::Asynchronous, 95),
            [(5, false), (7, true)]
        );
        assert_eq!(
            worker_hotspot_columns(&asynchronous, RuntimeWorkersFocus::Asynchronous, 144),
            [(5, false), (7, true)]
        );
        assert_eq!(
            worker_hotspot_columns(&asynchronous, RuntimeWorkersFocus::Asynchronous, 145),
            [(8, false), (10, true)]
        );
        assert_eq!(
            worker_hotspot_style(&asynchronous, 8, RuntimeWorkersFocus::Asynchronous, 145),
            Style::default()
        );
        assert_eq!(
            worker_hotspot_style(&asynchronous, 3, RuntimeWorkersFocus::Asynchronous, 94).fg,
            Some(Color::Yellow)
        );
        assert_eq!(
            worker_hotspot_columns(&blocking, RuntimeWorkersFocus::Blocking, 80),
            [(4, true), (5, false)]
        );
        assert_eq!(
            worker_hotspot_columns(&blocking, RuntimeWorkersFocus::Blocking, 150),
            [(10, true), (12, false)]
        );
        assert_eq!(group_hotspot_columns(&blocking_group, true, false), [(5, true), (6, false)]);
        assert_eq!(group_hotspot_columns(&blocking_group, true, true), [(6, true), (8, false)]);
        assert_eq!(group_hotspot_style(&blocking_group, 8, true, true), Style::default());
        assert_eq!(blocking_group_style_wide(&blocking_group, 6).fg, Some(Color::Yellow));

        for width in [94, 95, 144, 145] {
            let columns = worker_columns(RuntimeWorkersFocus::Asynchronous, width >= 145, width);
            let scheduling = columns
                .iter()
                .position(|column| {
                    column.target
                        == ListTarget::RuntimeWorkerHeader(RuntimeWorkersFocus::Asynchronous, RuntimeWorkerSort::MaximumScheduling)
                })
                .unwrap();
            assert_eq!(
                worker_style(RuntimeWorkersFocus::Asynchronous, width)(&asynchronous, scheduling).fg,
                Some(Color::Yellow),
                "boundary width {width}"
            );
        }

        let below_async = WorkerRow {
            maximum_poll: Some(9_999_999),
            polls: 3,
            maximum_scheduling: Some(9_999_999),
            scheduling_samples: 3,
            ..WorkerRow::default()
        };
        assert_eq!(
            worker_hotspot_columns(&below_async, RuntimeWorkersFocus::Asynchronous, 150),
            [(8, false), (10, false)]
        );
        let below_blocking = WorkerRow {
            maximum_queue: Some(49_999_999),
            runs: 3,
            maximum_execution: Some(249_999_999),
            ..WorkerRow::default()
        };
        assert_eq!(
            worker_hotspot_columns(&below_blocking, RuntimeWorkersFocus::Blocking, 150),
            [(10, false), (12, false)]
        );
        let exact_blocking_execution = WorkerRow {
            maximum_execution: Some(250_000_000),
            ..WorkerRow::default()
        };
        assert_eq!(
            worker_hotspot_columns(&exact_blocking_execution, RuntimeWorkersFocus::Blocking, 150),
            [(10, false), (12, true)]
        );
        let below_group = GroupRow {
            maximum_wait: Some(49_999_999),
            polls_or_runs: 3,
            maximum_duration: Some(249_999_999),
            ..GroupRow::default()
        };
        assert_eq!(group_hotspot_columns(&below_group, true, true), [(6, false), (8, false)]);
        assert_eq!(group_hotspot_style(&below_group, 6, true, true), Style::default());
        assert_eq!(group_hotspot_style(&below_group, 8, true, true), Style::default());
        let blocking_wait_only = GroupRow {
            maximum_wait: Some(10_000_000),
            polls_or_runs: 2,
            wait_samples: 3,
            ..GroupRow::default()
        };
        assert_eq!(group_hotspot_columns(&blocking_wait_only, true, true), [(6, false), (8, false)]);
        assert_eq!(blocking_group_style_wide(&blocking_wait_only, 6), Style::default());
        let blocking_duration_only = GroupRow {
            maximum_duration: Some(20_000_000),
            polls_or_runs: 3,
            ..GroupRow::default()
        };
        assert_eq!(blocking_duration_only.maximum_duration, Some(20_000_000));
        assert_eq!(group_hotspot_columns(&blocking_duration_only, true, true), [(6, false), (8, false)]);
    }

    #[test]
    fn worker_display_names_sort_naturally_and_match_between_grid_and_task_lookup() {
        assert_eq!(compare_natural("arty-async-2", "arty-async-10"), Ordering::Less);
        assert_eq!(compare_natural("arty-async-10", "arty-async-2"), Ordering::Greater);
        assert_eq!(compare_natural("worker-2a", "worker-10a"), Ordering::Less);
        assert_eq!(compare_natural("worker-10a", "worker-2a"), Ordering::Greater);
        assert_eq!(compare_natural("#2", "#10"), Ordering::Less);
        assert_eq!(compare_natural("worker-01", "worker-1"), Ordering::Greater);
        assert_eq!(compare_natural("worker-1", "worker-01"), Ordering::Less);
        assert_eq!(compare_natural("002", "2"), Ordering::Greater);
        assert_eq!(compare_natural("2", "002"), Ordering::Less);
        assert_eq!(compare_natural("01", "002"), Ordering::Less);
        assert_eq!(compare_natural("0", "00"), Ordering::Less);
        assert_eq!(compare_natural("a1", "1a"), Ordering::Greater);
        assert_eq!(compare_natural("1a", "a1"), Ordering::Less);
        assert_eq!(compare_natural("worker-10", "worker-a"), Ordering::Less);
        assert_eq!(compare_natural("worker-a", "worker-10"), Ordering::Greater);
        assert_eq!(compare_natural("worker-!", "worker-1"), Ordering::Less);
        assert_eq!(compare_natural("a-1-b", "a-1-a"), Ordering::Greater);
        assert_eq!(compare_natural("a-1", "b-1"), Ordering::Less);
        assert_eq!(compare_natural("worker-x", "worker-y"), Ordering::Less);
        assert_eq!(compare_natural("worker-1", "worker-1"), Ordering::Equal);
        assert_eq!(compare_natural("worker", "worker-1"), Ordering::Less);
        assert_eq!(compare_natural("worker-1", "worker"), Ordering::Greater);

        let unassigned_snapshot = prepare(vec![runtime_event(1, 1, EventKind::TaskSpawned, 5, None, 17, 17, 0)]);
        let unassigned_worker = &unassigned_snapshot.model().runtime().runtimes()[0].workers()[0];
        assert_eq!(worker_display_name(&unassigned_snapshot, unassigned_worker), "unassigned");

        let mut decoded = DecodedSnapshot::new().events(
            Events::new()
                .clock(EventClock::ProcessMonotonic)
                .recording(Policies::new().runtime_tasks(Policy::enabled()))
                .threads(vec![
                    ThreadLog::new(ThreadId::new(2)).name("arty-async-10"),
                    ThreadLog::new(ThreadId::new(10)).name("arty-async-2"),
                ])
                .events(vec![
                    runtime_event_for(1, 2, 1, 1, EventKind::WorkerStarted, 0, None, 0, 0, 0),
                    runtime_event_for(1, 10, 1, 2, EventKind::WorkerStarted, 0, None, 0, 0, 0),
                    runtime_event_for(1, 2, 2, 3, EventKind::TaskPollStarted, 101, None, 17, 0, 0),
                    runtime_event_for(1, 2, 3, 4, EventKind::TaskPollFinished, 101, None, 17, 0, 0),
                    runtime_event_for(1, 10, 2, 5, EventKind::TaskPollStarted, 102, None, 18, 0, 0),
                    runtime_event_for(1, 10, 3, 6, EventKind::TaskPollFinished, 102, None, 18, 0, 0),
                ]),
        );
        decoded.events.total_events = 6;
        let snapshot = super::super::snapshot::prepare(decoded).unwrap();
        let runtime = &snapshot.model().runtime().runtimes()[0];
        let view = RuntimeViewState::new();

        let mut grid = Grid::default();
        let page = load_workers(&mut grid, &snapshot, runtime, view);
        let grid_order = page.rows().iter().map(|row| row.thread_id).collect::<Vec<_>>();
        let sorted_order = sorted_workers(&snapshot, runtime, view)
            .into_iter()
            .map(|worker| worker.key().thread_id().map(ThreadId::get))
            .collect::<Vec<_>>();
        assert_eq!(grid_order, [Some(10), Some(2)]);
        assert_eq!(sorted_order, grid_order);

        let found_first = find_task(&snapshot, view, 102).unwrap();
        let found_second = find_task(&snapshot, view, 101).unwrap();
        assert_eq!(found_first.asynchronous_selected, 0);
        assert_eq!(found_second.asynchronous_selected, 1);
    }
}
