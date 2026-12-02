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
use seismograph::recorder::runtime::{TaskId, TypeDescriptorId, WorkerId};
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
    worker_id: Option<u64>,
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
    spawn: (u8, u64, u64),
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
    let Some(worker) = sorted_workers(runtime, view).get(worker_selected(view)).copied() else {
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

pub(super) fn draw(
    frame: &mut ratatui::Frame<'_>,
    mouse: &MouseRows,
    areas: [Rect; 5],
    snapshot: Option<&CapturedSnapshot>,
    unavailable: Option<&str>,
    view: RuntimeViewState,
) {
    if areas.iter().all(|area| area.is_empty()) {
        return;
    }
    let Some(snapshot) = snapshot else {
        for area in areas {
            grid::draw_message(frame, area, " Runtime ".into(), unavailable.unwrap_or("Capture a snapshot."), false);
        }
        return;
    };
    draw_capture(frame, mouse, areas, snapshot, view);
}

fn draw_capture(frame: &mut ratatui::Frame<'_>, mouse: &MouseRows, areas: [Rect; 5], snapshot: &CapturedSnapshot, view: RuntimeViewState) {
    let Some(runtime) = selected_runtime(snapshot, view) else {
        for area in areas {
            grid::draw_message(frame, area, " Runtime ".into(), "No runtimes are retained in this capture.", false);
        }
        return;
    };
    let runtime_id = runtime.id().get();
    let mut queries = snapshot.ui.runtime.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let worker_index = {
        let page = load_workers(&mut queries.workers, runtime, view);
        let selected = page.selected(worker_selected(view)).map(|row| row.worker_index);
        if !areas[0].is_empty() {
            draw_workers(frame, mouse, areas[0], &page, snapshot, runtime, view);
        }
        selected
    };
    if !areas[1].is_empty() {
        let selected = worker_index.map(|index| (runtime_id, index));
        if queries.worker_detail.as_ref().map(|(key, _)| *key) != selected {
            queries.worker_detail = selected.map(|key| (key, worker_detail(snapshot, runtime, key.1)));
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
        let page = load_groups(&mut queries.groups, runtime, worker, worker_index, view);
        let selected = page.selected(group_selected(view)).map(|row| row.group_index);
        if !areas[2].is_empty() {
            draw_groups(frame, mouse, areas[2], &page, runtime, worker, view);
        }
        selected
    };
    let Some(group_index) = group_index else {
        if !areas[3].is_empty() {
            grid::draw_message(frame, areas[3], " Tasks ".into(), "Select a task type.", false);
        }
        if !areas[4].is_empty() {
            grid::draw_message(frame, areas[4], " Task Type Details ".into(), "Select a task type.", false);
        }
        return;
    };
    let group = &worker.task_groups()[group_index];
    if !areas[3].is_empty() {
        let page = load_tasks(&mut queries.tasks, snapshot, runtime, worker, group, view);
        draw_tasks(frame, mouse, areas[3], &page, view);
    }
    if !areas[4].is_empty() && view.group_selected_explicitly && view.detail_mode == RuntimeDetailMode::Group {
        let key = (runtime_id, worker_index, group_index);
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
    runtime: &seismograph_model::runtime::Runtime,
    view: RuntimeViewState,
) -> Page<'a, WorkerRow> {
    let source = Source::pair(runtime.id().get(), u64::from(view.focus == RuntimeWorkersFocus::Blocking));
    let (sort, descending) = match view.focus {
        RuntimeWorkersFocus::Asynchronous => (view.asynchronous_worker_sort, view.asynchronous_worker_descending),
        RuntimeWorkersFocus::Blocking => (view.blocking_worker_sort, view.blocking_worker_descending),
    };
    grid.load(
        source,
        worker_sort_index(sort),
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
                .map(|(worker_index, worker)| worker_row(worker_index, worker))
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
                .is_some_and(|execution| Some(execution.worker()) == worker.key().worker_id())
        })
        .fold(TaskOutcomeSummary::default(), |mut outcomes, task| {
            observe_outcome(&mut outcomes, task.state());
            outcomes
        });
    WorkerRow {
        worker_index,
        worker_id: worker.key().worker_id().map(WorkerId::get),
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

fn compare_workers(left: &WorkerRow, right: &WorkerRow, sort: RuntimeWorkerSort, descending: bool) -> Ordering {
    let ordering = match sort {
        RuntimeWorkerSort::WorkerId => left.worker_id.cmp(&right.worker_id),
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
    directed(ordering, descending).then_with(|| left.worker_id.cmp(&right.worker_id))
}

fn sorted_workers(runtime: &seismograph_model::runtime::Runtime, view: RuntimeViewState) -> Vec<&Worker> {
    let mut workers = workers(runtime, view.focus).collect::<Vec<_>>();
    let (sort, descending) = match view.focus {
        RuntimeWorkersFocus::Asynchronous => (view.asynchronous_worker_sort, view.asynchronous_worker_descending),
        RuntimeWorkersFocus::Blocking => (view.blocking_worker_sort, view.blocking_worker_descending),
    };
    workers.sort_unstable_by(|left, right| compare_workers(&worker_row(0, left), &worker_row(0, right), sort, descending));
    workers
}

fn load_groups<'a>(
    grid: &'a mut Grid<GroupRow>,
    runtime: &seismograph_model::runtime::Runtime,
    worker: &Worker,
    worker_index: usize,
    view: RuntimeViewState,
) -> Page<'a, GroupRow> {
    let source = Source::values([
        runtime.id().get(),
        worker.key().worker_id().map_or(u64::MAX, WorkerId::get),
        u64::try_from(worker_index).unwrap_or(u64::MAX),
        u64::from(view.focus == RuntimeWorkersFocus::Blocking),
    ]);
    grid.load(
        source,
        task_type_sort_index(view.task_type_sort),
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
        compare_groups(
            &group_row(0, left),
            &group_row(0, right),
            view.task_type_sort,
            view.task_type_sort_descending,
        )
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
        worker.key().worker_id().map(WorkerId::get),
        group.type_descriptor().map(TypeDescriptorId::get),
        u64::from(group.kind() == &TaskKind::Blocking),
    );
    grid.load(
        source,
        task_sort_index(view.task_sort),
        view.task_sort_descending,
        || {
            group
                .tasks()
                .map(|task| task_row(snapshot, task, worker.key().worker_id()))
                .collect()
        },
        |left, right| compare_tasks(left, right, view.task_sort, view.task_sort_descending),
        view.task_selected,
    )
}

fn task_row(snapshot: &CapturedSnapshot, task: &Task, worker: Option<WorkerId>) -> TaskRow {
    let local_polls = task.polls().iter().filter(|poll| poll.worker() == worker).collect::<Vec<_>>();
    let execution = task.execution().filter(|execution| Some(execution.worker()) == worker);
    let first_worker = task.workers().first().copied().map(WorkerId::get);
    let origin = task.origin_worker().map(WorkerId::get);
    TaskRow {
        key: task.key().clone(),
        state: task_state(task.state()).into(),
        spawn: match (origin, first_worker) {
            (None, _) => (0, 0, 0),
            (Some(origin), Some(first)) if origin == first => (1, first, 0),
            (Some(origin), None) => (2, origin, 0),
            (Some(origin), Some(first)) => (2, origin, first),
        },
        operations: snapshot
            .model()
            .task_history()
            .task(task.key())
            .map_or(0, seismograph_model::task_history::TaskHistory::events),
        polls: u64::try_from(local_polls.len()).unwrap_or(u64::MAX),
        maximum_poll: local_polls.iter().map(|poll| duration_nanos(poll.duration())).max(),
        queue: execution.map(|execution| duration_nanos(execution.queue_delay())),
        execution: execution.map(|execution| duration_nanos(execution.duration())),
    }
}

fn compare_tasks(left: &TaskRow, right: &TaskRow, sort: RuntimeTaskRowSort, descending: bool) -> Ordering {
    let ordering = match sort {
        RuntimeTaskRowSort::Task => left.key.task_id().cmp(&right.key.task_id()),
        RuntimeTaskRowSort::State => left.state.cmp(&right.state),
        RuntimeTaskRowSort::Spawn => left.spawn.cmp(&right.spawn),
        RuntimeTaskRowSort::Operations => left.operations.cmp(&right.operations),
        RuntimeTaskRowSort::Polls => left.polls.cmp(&right.polls),
        RuntimeTaskRowSort::MaximumPoll => optional(left.maximum_poll, right.maximum_poll),
        RuntimeTaskRowSort::Queue => optional(left.queue, right.queue),
        RuntimeTaskRowSort::Execution => optional(left.execution, right.execution),
    };
    directed(ordering, descending).then_with(|| left.key.task_id().cmp(&right.key.task_id()))
}

fn draw_workers(
    frame: &mut ratatui::Frame<'_>,
    mouse: &MouseRows,
    area: Rect,
    page: &Page<'_, WorkerRow>,
    snapshot: &CapturedSnapshot,
    runtime: &seismograph_model::runtime::Runtime,
    view: RuntimeViewState,
) {
    let [tabs, table] = Layout::vertical([Constraint::Length(1), Constraint::Min(0)]).areas(area);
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
        page,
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

fn worker_columns(focus: RuntimeWorkersFocus, wide: bool, width: u16) -> Vec<Column<WorkerRow>> {
    let mut definition = match (focus, wide, width >= 95) {
        (RuntimeWorkersFocus::Asynchronous, true, _) => vec![
            worker_column("Worker ID", 10, RuntimeWorkerSort::WorkerId, worker_id),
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
            worker_column("Worker ID", 10, RuntimeWorkerSort::WorkerId, worker_id),
            worker_column("State", 8, RuntimeWorkerSort::State, worker_state),
            worker_column("Types", 4, RuntimeWorkerSort::Types, worker_types),
            worker_column("Tasks", 5, RuntimeWorkerSort::Tasks, worker_tasks),
            worker_column("Polls", 6, RuntimeWorkerSort::Polls, worker_polls),
            worker_column("Max poll", 10, RuntimeWorkerSort::MaxPoll, worker_maximum_poll),
            worker_column("Avg sched", 10, RuntimeWorkerSort::AverageScheduling, worker_average_scheduling),
            worker_column("Max sched", 10, RuntimeWorkerSort::MaximumScheduling, worker_maximum_scheduling),
        ],
        (RuntimeWorkersFocus::Asynchronous, false, false) => vec![
            worker_column("Worker ID", 10, RuntimeWorkerSort::WorkerId, worker_id),
            worker_column("Polls", 6, RuntimeWorkerSort::Polls, worker_polls),
            worker_column("Avg sched", 10, RuntimeWorkerSort::AverageScheduling, worker_average_scheduling),
            worker_column("Max sched", 10, RuntimeWorkerSort::MaximumScheduling, worker_maximum_scheduling),
        ],
        (RuntimeWorkersFocus::Blocking, true, _) => vec![
            worker_column("Worker ID", 10, RuntimeWorkerSort::WorkerId, worker_id),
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
            worker_column("Worker ID", 10, RuntimeWorkerSort::WorkerId, worker_id),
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
        alignment: if sort == RuntimeWorkerSort::WorkerId || sort == RuntimeWorkerSort::State {
            Alignment::Left
        } else {
            Alignment::Right
        },
        sortable: true,
        format,
        target: ListTarget::RuntimeWorkerHeader(RuntimeWorkersFocus::Asynchronous, sort),
    }
}

fn draw_groups(
    frame: &mut ratatui::Frame<'_>,
    mouse: &MouseRows,
    area: Rect,
    page: &Page<'_, GroupRow>,
    runtime: &seismograph_model::runtime::Runtime,
    worker: &Worker,
    view: RuntimeViewState,
) {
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
        page,
        Presentation {
            title: format!(
                " {} Task Types · {} ",
                if blocking { "Blocking" } else { "Async" },
                worker
                    .key()
                    .worker_id()
                    .map_or_else(|| "unassigned".into(), |id| format!("#{}", id.get()))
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

fn draw_tasks(frame: &mut ratatui::Frame<'_>, mouse: &MouseRows, area: Rect, page: &Page<'_, TaskRow>, view: RuntimeViewState) {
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
        task_column(
            "Spawn",
            if area.width >= 100 { 24 } else { 16 },
            RuntimeTaskRowSort::Spawn,
            task_spawn,
            Alignment::Left,
        ),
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
        .unwrap_or(0);
    grid::draw(
        frame,
        mouse,
        area,
        page,
        Presentation {
            title: " Tasks ".into(),
            context: String::new(),
            detail: None,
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
    let key = selection.task?;
    let worker = runtime.workers()[selection.worker_index].key().worker_id();
    let cache_key = (
        key.runtime_id().get(),
        key.task_id().get(),
        worker.map(WorkerId::get),
        metrics,
        hierarchy,
    );
    if queries.task_detail.as_ref().is_none_or(|(selected, _)| *selected != cache_key) {
        let task = runtime.tasks().find(|task| task.key() == &key)?;
        let task = task_summary(snapshot, task, worker, metrics, hierarchy);
        let ancestors = if hierarchy {
            ancestors(snapshot, runtime, &task)
        } else {
            Vec::new()
        };
        queries.task_detail = Some((cache_key, Arc::new(SelectedDetail { task, ancestors })));
    }
    queries.task_detail.as_ref().map(|(_, detail)| Arc::clone(detail))
}

fn selected(queries: &mut Queries, snapshot: &CapturedSnapshot, view: RuntimeViewState) -> Option<Selection> {
    let runtime = selected_runtime(snapshot, view)?;
    let worker_index = load_workers(&mut queries.workers, runtime, view)
        .selected(worker_selected(view))?
        .worker_index;
    let worker = &runtime.workers()[worker_index];
    let group_index = load_groups(&mut queries.groups, runtime, worker, worker_index, view)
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
    let worker_id = task.workers().first().copied().or_else(|| task.origin_worker());
    view.runtime_selected = runtime_index;
    view.focus = focus;
    let workers = sorted_workers(runtime, view);
    let worker_position = workers
        .iter()
        .position(|worker| worker.key().worker_id() == worker_id)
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
    let group_position = groups
        .iter()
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

fn task_summary(snapshot: &CapturedSnapshot, task: &Task, worker: Option<WorkerId>, metrics: bool, hierarchy: bool) -> RuntimeTaskSummary {
    let execution = task.execution().filter(|execution| Some(execution.worker()) == worker);
    RuntimeTaskSummary {
        task_id: task.key().task_id().get(),
        runtime_id: task.key().runtime_id().get(),
        parent_id: task.parent().map(TaskId::get),
        origin_worker_id: task.origin_worker().map(WorkerId::get),
        type_descriptor_id: task.type_descriptor().map(TypeDescriptorId::get),
        future_size_bytes: task.body_size(),
        operations: snapshot
            .model()
            .task_history()
            .task(task.key())
            .map_or(0, seismograph_model::task_history::TaskHistory::events),
        state: task_state(task.state()).into(),
        worker_ids: task.workers().iter().copied().map(WorkerId::get).collect(),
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

fn ancestors(
    snapshot: &CapturedSnapshot,
    runtime: &seismograph_model::runtime::Runtime,
    task: &RuntimeTaskSummary,
) -> Vec<RuntimeTaskSummary> {
    let mut ancestors = Vec::new();
    let mut parent = task.parent_id;
    let mut visited = BTreeSet::from([task.task_id]);
    while let Some(parent_id) = parent {
        if !visited.insert(parent_id) {
            break;
        }
        let Some(parent_task) = runtime.tasks().find(|candidate| candidate.key().task_id().get() == parent_id) else {
            break;
        };
        let summary = task_summary(snapshot, parent_task, None, false, parent_task.location().is_none());
        parent = summary.parent_id;
        ancestors.push(summary);
    }
    ancestors
}

fn task_metrics(task: &Task, worker: Option<WorkerId>) -> ExecutionMetrics {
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
    worker: Option<WorkerId>,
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
    if let Some(wait) = task.initial_queue_wait().filter(|wait| wait.worker == worker) {
        record_delay(wait.activated_at.ticks(), duration_nanos(wait.duration));
    }
    for poll in task.polls().iter().filter(|poll| poll.worker() == worker) {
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

fn worker_detail(snapshot: &CapturedSnapshot, runtime: &seismograph_model::runtime::Runtime, worker_index: usize) -> RuntimeWorkerSummary {
    let worker = &runtime.workers()[worker_index];
    let mut metrics = ExecutionMetrics::default();
    let mut ready = Vec::new();
    let mut scheduling = Vec::new();
    let mut blocking = BlockingWorkerSummary::default();
    let mut window: Option<TimeWindow> = None;
    let mut outcomes = TaskOutcomeSummary::default();
    for group in worker.task_groups() {
        for task in group.tasks() {
            append_async_metrics(task, worker.key().worker_id(), &mut metrics, &mut ready, &mut scheduling);
            if let Some(execution) = task
                .execution()
                .filter(|execution| Some(execution.worker()) == worker.key().worker_id())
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
    RuntimeWorkerSummary {
        runtime_id: runtime.id().get(),
        runtime_name: runtime.name().into(),
        worker_id: worker.key().worker_id().map(WorkerId::get),
        role: worker.role().map_or_else(|| "Unknown".into(), |role| format!("{role:?}")),
        state: worker.state().map_or_else(|| "Unknown".into(), |state| format!("{state:?}")),
        thread_id: worker.thread_id().map(seismograph::recorder::thread::ThreadId::get),
        thread_name,
        current_task: worker.current_task().map(TaskId::get),
        park_events: worker.summary().parks,
        unpark_events: worker.summary().unparks,
        observed_tasks: usize::try_from(worker.summary().tasks).unwrap_or(usize::MAX),
        task_types: worker.task_groups().len(),
        metrics,
        blocking,
        scheduling_time: duration_summary(worker.task_groups().iter().flat_map(TaskGroup::scheduling_delays).copied()),
        scheduling_samples: scheduling,
        ready_time: duration_summary(worker.task_groups().iter().flat_map(TaskGroup::scheduling_delays).copied()),
        window,
    }
}

fn group_detail(group: &TaskGroup) -> GroupDetail {
    let summary = group.summary();
    let outcomes = TaskOutcomeSummary {
        tasks: summary.tasks,
        active: summary.outcomes.active,
        completed: summary.outcomes.completed,
        canceled: summary.outcomes.cancelled,
        panicked: summary.outcomes.panicked,
        workers: u64::try_from(
            group
                .tasks()
                .flat_map(|task| task.workers().iter().copied())
                .collect::<BTreeSet<_>>()
                .len(),
        )
        .unwrap_or(u64::MAX),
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
    DurationSummary {
        samples: u64::try_from(samples.len()).unwrap_or(u64::MAX),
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

fn worker_id(row: &WorkerRow) -> String {
    row.worker_id.map_or_else(|| "not retained".into(), |id| format!("#{id}"))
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
    worker_hotspot_style(row, column, RuntimeWorkersFocus::Asynchronous, 145)
}

fn async_worker_style_medium(row: &WorkerRow, column: usize) -> Style {
    worker_hotspot_style(row, column, RuntimeWorkersFocus::Asynchronous, 95)
}

fn async_worker_style_narrow(row: &WorkerRow, column: usize) -> Style {
    worker_hotspot_style(row, column, RuntimeWorkersFocus::Asynchronous, 0)
}

fn blocking_worker_style_wide(row: &WorkerRow, column: usize) -> Style {
    worker_hotspot_style(row, column, RuntimeWorkersFocus::Blocking, 145)
}

fn blocking_worker_style_narrow(row: &WorkerRow, column: usize) -> Style {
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
fn task_spawn(row: &TaskRow) -> String {
    match row.spawn {
        (0, _, _) => "not retained".into(),
        (1, worker, _) => format!("worker #{worker}"),
        (_, origin, 0) => format!("origin #{origin}"),
        (_, origin, worker) => format!("origin #{origin} → #{worker}"),
    }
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
    let hot = (column == 5
        && row
            .maximum_poll
            .is_some_and(|value| config.is_long_async_poll(signed_duration(value), row.polls)))
        || (column == 4
            && row
                .queue
                .is_some_and(|value| config.is_long_blocking_queue(signed_duration(value), 3)))
        || (column == 5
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
        RuntimeWorkerSort::WorkerId => 0,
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
        RuntimeTaskRowSort::Spawn => 2,
        RuntimeTaskRowSort::Operations => 3,
        RuntimeTaskRowSort::Polls => 4,
        RuntimeTaskRowSort::MaximumPoll => 5,
        RuntimeTaskRowSort::Queue => 6,
        RuntimeTaskRowSort::Execution => 7,
    }
}

#[cfg(test)]
mod tests {
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    use seismograph::recorder::event::{Event, EventClock, EventKind, EventPayload, EventSequence, EventTimestamp, Events};
    use seismograph::recorder::runtime::{RuntimeEvent, RuntimeId};
    use seismograph::recorder::thread::{ThreadId, ThreadLog};
    use seismograph::recorder::{Policies, Policy};

    use super::*;

    fn event(sequence: u64, kind: EventKind, task: u64, worker: Option<u64>, value_0: u64) -> Event {
        Event {
            thread_id: ThreadId::new(1),
            sequence: EventSequence::new(sequence),
            timestamp: EventTimestamp::from_ticks(sequence),
            kind,
            payload: EventPayload::Runtime(RuntimeEvent {
                runtime_id: RuntimeId::from_raw(1).unwrap(),
                worker_id: worker.and_then(WorkerId::from_raw),
                type_id: None,
                subject_id: task,
                related_id: 17,
                value_0,
                value_1: 0,
            }),
            call_stack: Vec::new(),
        }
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
        super::super::snapshot::prepare(seismograph::snapshot::DecodedSnapshot {
            events: Events {
                clock: EventClock::ProcessMonotonic,
                total_events: u64::try_from(events.len()).unwrap(),
                recording: Policies {
                    runtime_tasks: Policy::all(false),
                    ..Policies::default()
                },
                threads: vec![ThreadLog {
                    thread_id: ThreadId::new(1),
                    total_events: u64::try_from(events.len()).unwrap(),
                    ..ThreadLog::default()
                }],
                events,
                ..Events::default()
            },
            ..seismograph::snapshot::DecodedSnapshot::default()
        })
        .unwrap()
    }

    #[test]
    fn scheduling_metrics_include_activation_without_attaching_it_to_the_first_poll() {
        let timed = |sequence, ticks, kind, task, worker, value| Event {
            timestamp: EventTimestamp::from_ticks(ticks),
            ..event(sequence, kind, task, worker, value)
        };
        let snapshot = super::super::snapshot::prepare(seismograph::snapshot::DecodedSnapshot {
            events: Events {
                recording: Policies {
                    runtime_tasks: Policy::all(false),
                    ..Policies::default()
                },
                events: vec![
                    timed(1, 0, EventKind::WorkerStarted, 1, Some(1), 1),
                    timed(2, 20_000_000, EventKind::TaskMaterialized, 7, Some(1), 15_000_000),
                    timed(3, 24_000_000, EventKind::TaskPollStarted, 7, Some(1), 0),
                    timed(4, 25_000_000, EventKind::TaskPollFinished, 7, Some(1), 1_000_000),
                    timed(5, 27_000_000, EventKind::TaskReady, 7, None, 0),
                    timed(6, 28_000_000, EventKind::TaskPollStarted, 7, Some(1), 0),
                    timed(7, 29_000_000, EventKind::TaskPollFinished, 7, Some(1), 1_000_000),
                    timed(8, 30_000_000, EventKind::TaskMaterialized, 8, Some(1), 12_000_000),
                ],
                ..Events::default()
            },
            ..seismograph::snapshot::DecodedSnapshot::default()
        })
        .unwrap();
        let runtime = &snapshot.model().runtime().runtimes()[0];
        let worker = &runtime.workers()[0];
        let group = &worker.task_groups()[0];
        let metrics = task_metrics(group.tasks().next().unwrap(), worker.key().worker_id());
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
        let detail = worker_detail(&snapshot, runtime, 0);
        assert_eq!(detail.scheduling_samples, [15_000_000, 1_000_000, 12_000_000]);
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
        let snapshot = super::super::snapshot::prepare(seismograph::snapshot::DecodedSnapshot {
            events: Events {
                clock: EventClock::ProcessMonotonic,
                recording: Policies {
                    runtime_tasks: Policy::all(false),
                    ..Policies::default()
                },
                events: vec![
                    event(1, EventKind::WorkerStarted, 1, Some(1), 1),
                    typed_event(2, EventKind::TaskSpawned, 1, None, None),
                    typed_event(3, EventKind::TaskPollStarted, 1, Some(1), None),
                    typed_event(4, EventKind::TaskPollFinished, 1, Some(1), None),
                    typed_event(5, EventKind::TaskSpawned, 2, None, Some(u64::MAX)),
                    typed_event(6, EventKind::TaskPollStarted, 2, Some(1), Some(u64::MAX)),
                    typed_event(7, EventKind::TaskPollFinished, 2, Some(1), Some(u64::MAX)),
                ],
                ..Events::default()
            },
            ..seismograph::snapshot::DecodedSnapshot::default()
        })
        .unwrap();
        let runtime = &snapshot.model().runtime().runtimes()[0];
        let worker = runtime
            .workers()
            .iter()
            .find(|worker| worker.key().worker_id().is_some_and(|id| id.get() == 1))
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
    }
}
