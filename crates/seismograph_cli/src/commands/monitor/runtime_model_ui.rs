// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Runtime monitor presentation over the pure in-memory model.

use std::cmp::Ordering;
use std::hash::{Hash, Hasher};
use std::sync::Arc;

use columns::{
    group_columns, group_location, group_style, task_columns, task_sort_index, task_style, task_type_sort_index, worker_columns,
    worker_sort_index, worker_style,
};
pub(super) use detail::{detail_task, detail_task_visible, find_task};
use detail::{duration_nanos, group_detail, observe_outcome, task_state, worker_detail};
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;
use seismograph::recorder::thread::ThreadId;
use seismograph_model::runtime::{Task, TaskGroup, TaskKey, TaskKind, Worker, WorkerKind};

use super::app::{
    RuntimeDetailMode, RuntimeSectionFocus, RuntimeTaskRowSort, RuntimeTaskTypeSort, RuntimeViewState, RuntimeWorkerSort,
    RuntimeWorkersFocus,
};
use super::data::CapturedSnapshot;
use super::formatting::{format_count, format_location_tail};
use super::grid::{self, Grid, Page, Presentation, Source};
use super::mouse::{ListTarget, MouseRows};
use super::runtime::{
    AsynchronousTaskGroupSummary, BlockingTaskGroupSummary, RuntimeTaskSummary, RuntimeWorkerSummary, TaskOutcomeSummary,
};
use super::table_ui::{self, compare_optional as optional, directed};

mod columns;
mod detail;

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
    tasks: u64,
    polls: u64,
    parks: u64,
    unparks: u64,
    median_poll: Option<u64>,
    maximum_poll: Option<u64>,
    average_poll_delay: Option<u64>,
    maximum_poll_delay: Option<u64>,
    poll_delay_samples: u64,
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
            queries.worker_detail = selected.map(|key| (key, worker_detail(snapshot, runtime, &runtime.workers()[key.1])));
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
            grid::draw_formatted(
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
                |row, index, width| {
                    if index == 0 {
                        format_location_tail(&group_location(row), usize::from(width))
                    } else {
                        (columns[index].format)(row)
                    }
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
        let columns = task_columns(blocking, area.width >= 100);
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

pub(super) fn selected_async_worker(
    snapshot: &CapturedSnapshot,
    view: RuntimeViewState,
) -> Option<(&seismograph_model::runtime::Runtime, &Worker, String)> {
    let runtime = selected_runtime(snapshot, view)?;
    let async_view = RuntimeViewState {
        focus: RuntimeWorkersFocus::Asynchronous,
        ..view
    };
    let mut queries = snapshot.ui.runtime.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let page = load_workers(&mut queries.workers, snapshot, runtime, async_view);
    let row = page.selected(worker_selected(async_view))?;
    Some((runtime, &runtime.workers()[row.worker_index], row.display_name.clone()))
}

fn selected_runtime(snapshot: &CapturedSnapshot, view: RuntimeViewState) -> Option<&seismograph_model::runtime::Runtime> {
    let runtimes = snapshot.model().runtime().runtimes();
    runtimes.get(view.runtime_selected.min(runtimes.len().saturating_sub(1)))
}

fn worker_matches_focus(worker: &Worker, focus: RuntimeWorkersFocus) -> bool {
    match focus {
        RuntimeWorkersFocus::Asynchronous => {
            groups(worker, RuntimeWorkersFocus::Asynchronous).next().is_some()
                || (!is_blocking(worker) && groups(worker, RuntimeWorkersFocus::Blocking).next().is_none())
        }
        RuntimeWorkersFocus::Blocking => groups(worker, RuntimeWorkersFocus::Blocking).next().is_some() || is_blocking(worker),
    }
}

fn workers(runtime: &seismograph_model::runtime::Runtime, focus: RuntimeWorkersFocus) -> impl DoubleEndedIterator<Item = &Worker> {
    runtime.workers().iter().filter(move |worker| worker_matches_focus(worker, focus))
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
                .filter(|(_, worker)| worker_matches_focus(worker, view.focus))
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
        tasks: summary.tasks,
        polls: summary.polls,
        parks: summary.parks,
        unparks: summary.unparks,
        median_poll: summary.poll_time.median.map(duration_nanos),
        maximum_poll: summary.poll_time.maximum.map(duration_nanos),
        average_poll_delay: summary.poll_delay.mean.map(duration_nanos),
        maximum_poll_delay: summary.poll_delay.maximum.map(duration_nanos),
        poll_delay_samples: summary.poll_delay.samples,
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
        RuntimeWorkerSort::Tasks => left.tasks.cmp(&right.tasks),
        RuntimeWorkerSort::Polls => left.polls.cmp(&right.polls),
        RuntimeWorkerSort::Parks => left.parks.cmp(&right.parks),
        RuntimeWorkerSort::Unparks => left.unparks.cmp(&right.unparks),
        RuntimeWorkerSort::MedianPoll => optional(left.median_poll, right.median_poll),
        RuntimeWorkerSort::MaxPoll => optional(left.maximum_poll, right.maximum_poll),
        RuntimeWorkerSort::AveragePollDelay => optional(left.average_poll_delay, right.average_poll_delay),
        RuntimeWorkerSort::MaximumPollDelay => optional(left.maximum_poll_delay, right.maximum_poll_delay),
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
        (&summary.poll_delay, &summary.poll_time)
    };
    GroupRow {
        group_index,
        location: group.location().map(ToString::to_string),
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
        RuntimeTaskTypeSort::Location => left.location.cmp(&right.location),
        RuntimeTaskTypeSort::BodySize => optional(left.body_size, right.body_size),
        RuntimeTaskTypeSort::Total => left.tasks.cmp(&right.tasks),
        RuntimeTaskTypeSort::Live => left.active.cmp(&right.active),
        RuntimeTaskTypeSort::PollsOrRuns => left.polls_or_runs.cmp(&right.polls_or_runs),
        RuntimeTaskTypeSort::AverageReadyOrQueue => optional(left.average_wait, right.average_wait),
        RuntimeTaskTypeSort::MaximumReadyOrQueue => optional(left.maximum_wait, right.maximum_wait),
        RuntimeTaskTypeSort::AverageDuration => optional(left.average_duration, right.average_duration),
        RuntimeTaskTypeSort::MaximumDuration => optional(left.maximum_duration, right.maximum_duration),
    };
    directed(ordering, descending).then_with(|| left.location.cmp(&right.location))
}

fn location_cache_key(location: &seismograph::Location) -> u64 {
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    location.hash(&mut hasher);
    // #[gamma::skip(expr.decrement, expr.increment, tag = "equivalent", reason = "This key is used only as a Source equality token for grid cache invalidation; shifting every hash by one preserves all equality comparisons.")]
    hasher.finish()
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
        group.location().map(location_cache_key),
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
        queue: execution
            .and_then(seismograph_model::runtime::Execution::queue_time)
            .map(duration_nanos),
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

#[cfg(test)]
#[path = "runtime_model_ui_tests.rs"]
mod tests;
