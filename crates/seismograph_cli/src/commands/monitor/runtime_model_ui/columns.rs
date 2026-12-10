// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Column definitions, row cell formatters, hotspot styles, and sort indices for the runtime monitor.

use ratatui::layout::Alignment;
use ratatui::style::{Color, Style};

use super::super::app::{RuntimeTaskRowSort, RuntimeTaskTypeSort, RuntimeWorkerSort, RuntimeWorkersFocus};
use super::super::formatting::{format_count, format_location, format_runtime_duration};
use super::super::grid::Column;
use super::super::mouse::ListTarget;
use super::{GroupRow, TaskRow, WorkerRow};

pub(super) fn worker_columns(focus: RuntimeWorkersFocus, wide: bool, width: u16) -> Vec<Column<WorkerRow>> {
    let mut definition = match (focus, wide, width >= 95) {
        (RuntimeWorkersFocus::Asynchronous, true, _) => vec![
            worker_column("Thread", 18, RuntimeWorkerSort::ThreadId, worker_display_name_row),
            worker_column("State", 9, RuntimeWorkerSort::State, worker_state),
            worker_column("Tasks", 6, RuntimeWorkerSort::Tasks, worker_tasks),
            worker_column("Polls", 8, RuntimeWorkerSort::Polls, worker_polls),
            worker_column("Parks", 7, RuntimeWorkerSort::Parks, worker_parks),
            worker_column("Unparks", 9, RuntimeWorkerSort::Unparks, worker_unparks),
            worker_column("Median poll", 12, RuntimeWorkerSort::MedianPoll, worker_median_poll),
            worker_column("Max poll", 12, RuntimeWorkerSort::MaxPoll, worker_maximum_poll),
            worker_column("Avg delay", 12, RuntimeWorkerSort::AveragePollDelay, worker_average_poll_delay),
            worker_column("Max delay", 12, RuntimeWorkerSort::MaximumPollDelay, worker_maximum_poll_delay),
        ],
        (RuntimeWorkersFocus::Asynchronous, false, true) => vec![
            worker_column("Thread", 18, RuntimeWorkerSort::ThreadId, worker_display_name_row),
            worker_column("State", 8, RuntimeWorkerSort::State, worker_state),
            worker_column("Tasks", 5, RuntimeWorkerSort::Tasks, worker_tasks),
            worker_column("Polls", 6, RuntimeWorkerSort::Polls, worker_polls),
            worker_column("Max poll", 10, RuntimeWorkerSort::MaxPoll, worker_maximum_poll),
            worker_column("Avg delay", 10, RuntimeWorkerSort::AveragePollDelay, worker_average_poll_delay),
            worker_column("Max delay", 10, RuntimeWorkerSort::MaximumPollDelay, worker_maximum_poll_delay),
        ],
        (RuntimeWorkersFocus::Asynchronous, false, false) => vec![
            worker_column("Thread", 18, RuntimeWorkerSort::ThreadId, worker_display_name_row),
            worker_column("Polls", 6, RuntimeWorkerSort::Polls, worker_polls),
            worker_column("Avg delay", 10, RuntimeWorkerSort::AveragePollDelay, worker_average_poll_delay),
            worker_column("Max delay", 10, RuntimeWorkerSort::MaximumPollDelay, worker_maximum_poll_delay),
        ],
        (RuntimeWorkersFocus::Blocking, true, _) => vec![
            worker_column("Thread", 18, RuntimeWorkerSort::ThreadId, worker_display_name_row),
            worker_column("State", 9, RuntimeWorkerSort::State, worker_state),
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

pub(super) fn group_columns(blocking: bool, wide: bool) -> Vec<Column<GroupRow>> {
    let mut columns = vec![
        group_column("Location", 42, RuntimeTaskTypeSort::Location, group_location, Alignment::Left),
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
                if blocking { "Avg queue" } else { "Avg delay" },
                12,
                RuntimeTaskTypeSort::AverageReadyOrQueue,
                group_average_wait,
                Alignment::Right,
            ),
            group_column(
                if blocking { "Max queue" } else { "Max delay" },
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

pub(super) fn task_columns(blocking: bool, wide: bool) -> Vec<Column<TaskRow>> {
    vec![
        task_column(
            "Task",
            if wide { 21 } else { 8 },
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
    ]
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

fn number(value: u64) -> String {
    format_count(value)
}

pub(super) fn optional_duration(value: Option<u64>) -> String {
    value.map_or_else(|| "-".into(), format_runtime_duration)
}

pub(super) fn worker_display_name_row(row: &WorkerRow) -> String {
    if row.display_name.is_empty() {
        "unassigned".into()
    } else {
        row.display_name.clone()
    }
}
fn worker_state(row: &WorkerRow) -> String {
    row.state.clone()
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
fn worker_average_poll_delay(row: &WorkerRow) -> String {
    optional_duration(row.average_poll_delay)
}
fn worker_maximum_poll_delay(row: &WorkerRow) -> String {
    optional_duration(row.maximum_poll_delay)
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

pub(super) fn worker_style(focus: RuntimeWorkersFocus, width: u16) -> fn(&WorkerRow, usize) -> Style {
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

pub(super) fn worker_hotspot_style(row: &WorkerRow, column: usize, focus: RuntimeWorkersFocus, width: u16) -> Style {
    let hot = worker_hotspot_columns(row, focus, width)
        .into_iter()
        .any(|(hotspot_column, active)| active && column == hotspot_column);
    if hot {
        Style::default().fg(Color::Yellow)
    } else {
        Style::default()
    }
}

pub(super) fn worker_hotspot_columns(row: &WorkerRow, focus: RuntimeWorkersFocus, width: u16) -> [(usize, bool); 2] {
    let config = seismograph_model::hotspot::Config::default();
    let async_poll = row
        .maximum_poll
        .is_some_and(|value| config.is_long_async_poll(signed_duration(value), row.polls));
    let scheduling = row
        .maximum_poll_delay
        .is_some_and(|value| config.is_long_async_poll(signed_duration(value), row.poll_delay_samples));
    let blocking_queue = row
        .maximum_queue
        .is_some_and(|value| config.is_long_blocking_queue(signed_duration(value), row.runs));
    let blocking_execution = row
        .maximum_execution
        .is_some_and(|value| config.is_long_blocking_execution(signed_duration(value)));
    match (focus, width >= 145, width >= 95) {
        (RuntimeWorkersFocus::Asynchronous, true, _) => [(7, async_poll), (9, scheduling)],
        (RuntimeWorkersFocus::Asynchronous, false, true) => [(4, async_poll), (6, scheduling)],
        (RuntimeWorkersFocus::Asynchronous, false, false) => [(3, scheduling), (usize::MAX, false)],
        (RuntimeWorkersFocus::Blocking, true, _) => [(9, blocking_queue), (11, blocking_execution)],
        (RuntimeWorkersFocus::Blocking, false, _) => [(3, blocking_queue), (4, blocking_execution)],
    }
}

pub(super) fn group_location(row: &GroupRow) -> String {
    format_location(row.location.as_deref())
}
pub(super) fn group_body(row: &GroupRow) -> String {
    row.body_size.map_or_else(|| "-".into(), |value| value.to_string())
}
pub(super) fn group_tasks(row: &GroupRow) -> String {
    number(row.tasks)
}
pub(super) fn group_active(row: &GroupRow) -> String {
    number(row.active)
}
pub(super) fn group_polls(row: &GroupRow) -> String {
    number(row.polls_or_runs)
}
pub(super) fn group_average_wait(row: &GroupRow) -> String {
    optional_duration(row.average_wait)
}
pub(super) fn group_maximum_wait(row: &GroupRow) -> String {
    optional_duration(row.maximum_wait)
}
pub(super) fn group_average_duration(row: &GroupRow) -> String {
    optional_duration(row.average_duration)
}
pub(super) fn group_maximum_duration(row: &GroupRow) -> String {
    optional_duration(row.maximum_duration)
}

pub(super) fn group_style(blocking: bool, wide: bool) -> fn(&GroupRow, usize) -> Style {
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

pub(super) fn blocking_group_style_wide(row: &GroupRow, column: usize) -> Style {
    group_hotspot_style(row, column, true, true)
}

fn blocking_group_style_narrow(row: &GroupRow, column: usize) -> Style {
    group_hotspot_style(row, column, true, false)
}

pub(super) fn group_hotspot_style(row: &GroupRow, column: usize, blocking: bool, wide: bool) -> Style {
    let hot = group_hotspot_columns(row, blocking, wide)
        .into_iter()
        .any(|(hotspot_column, active)| active && column == hotspot_column);
    if hot {
        Style::default().fg(Color::Yellow)
    } else {
        Style::default()
    }
}

pub(super) fn group_hotspot_columns(row: &GroupRow, blocking: bool, wide: bool) -> [(usize, bool); 2] {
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

pub(super) fn task_id(row: &TaskRow) -> String {
    format!("#{}", row.key.task_id().get())
}
pub(super) fn task_state_row(row: &TaskRow) -> String {
    row.state.clone()
}
pub(super) fn task_operations(row: &TaskRow) -> String {
    number(row.operations)
}
pub(super) fn task_polls(row: &TaskRow) -> String {
    number(row.polls)
}
pub(super) fn task_maximum_poll(row: &TaskRow) -> String {
    optional_duration(row.maximum_poll)
}
pub(super) fn task_queue(row: &TaskRow) -> String {
    optional_duration(row.queue)
}
pub(super) fn task_execution(row: &TaskRow) -> String {
    optional_duration(row.execution)
}

pub(super) fn task_style(row: &TaskRow, column: usize) -> Style {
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

pub(super) fn signed_duration(nanos: u64) -> jiff::SignedDuration {
    jiff::SignedDuration::from_nanos_i128(i128::from(nanos))
}

pub(super) fn worker_sort_index(sort: RuntimeWorkerSort) -> usize {
    match sort {
        RuntimeWorkerSort::ThreadId => 0,
        RuntimeWorkerSort::State => 1,
        RuntimeWorkerSort::Tasks => 2,
        RuntimeWorkerSort::Polls => 3,
        RuntimeWorkerSort::Parks => 4,
        RuntimeWorkerSort::Unparks => 5,
        RuntimeWorkerSort::MedianPoll => 6,
        RuntimeWorkerSort::MaxPoll => 7,
        RuntimeWorkerSort::AveragePollDelay => 8,
        RuntimeWorkerSort::MaximumPollDelay => 9,
        RuntimeWorkerSort::Runs => 10,
        RuntimeWorkerSort::Succeeded => 11,
        RuntimeWorkerSort::Canceled => 12,
        RuntimeWorkerSort::Panicked => 13,
        RuntimeWorkerSort::AverageQueue => 14,
        RuntimeWorkerSort::MaximumQueue => 15,
        RuntimeWorkerSort::AverageExecution => 16,
        RuntimeWorkerSort::MaximumExecution => 17,
    }
}

pub(super) fn task_type_sort_index(sort: RuntimeTaskTypeSort) -> usize {
    match sort {
        RuntimeTaskTypeSort::Location => 0,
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

pub(super) fn task_sort_index(sort: RuntimeTaskRowSort) -> usize {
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
