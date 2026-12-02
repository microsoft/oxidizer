// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! I/O tables backed by paired typed model operations.

use std::cmp::Ordering;
use std::time::Duration;

use ratatui::layout::{Alignment, Rect};
use ratatui::style::{Color, Style};
use seismograph::recorder::io::{IoOutcome, IoResourceId};
use seismograph_model::Label;
use seismograph_model::io::Resource;

use super::app::{IoFocus, IoOperationSort, IoResourceSort, IoViewState};
use super::data::CapturedSnapshot;
use super::formatting::{format_bytes, format_count, format_runtime_duration};
use super::grid::{self, Column, Grid, Presentation, Source};
use super::mouse::{ListTarget, MouseRows};
use super::table_ui;
use super::ui::format_event_loss;

#[derive(Default)]
pub(super) struct Queries {
    resources: Grid<ResourceRow>,
    operations: Grid<OperationRow>,
}

struct ResourceRow {
    id: IoResourceId,
    kind_label: &'static str,
    events: u64,
    reads: u64,
    writes: u64,
    requested: u64,
    completed: u64,
    errors: u64,
}

struct OperationRow {
    id: u64,
    kind_label: &'static str,
    outcome: IoOutcome,
    outcome_label: &'static str,
    thread: u64,
    requested: u64,
    completed: u64,
    duration: Option<Duration>,
    timestamp: u64,
    buffer: Option<u64>,
    buffer_len: u64,
    buffer_spans: u32,
    resource_kind_label: &'static str,
}

fn label(value: &impl Label) -> &'static str {
    value.label().expect("typed model enums always have a catalog label")
}

fn resource_sort(view: IoViewState) -> usize {
    match view.resource_sort {
        IoResourceSort::Resource => 0,
        IoResourceSort::Kind => 1,
        IoResourceSort::Reads => 2,
        IoResourceSort::Writes => 3,
        IoResourceSort::Requested => 4,
        IoResourceSort::Completed => 5,
        IoResourceSort::Errors => 6,
    }
}

fn operation_sort(view: IoViewState) -> usize {
    match view.operation_sort {
        IoOperationSort::Operation => 0,
        IoOperationSort::Type => 1,
        IoOperationSort::Outcome => 2,
        IoOperationSort::Thread => 3,
        IoOperationSort::Requested => 4,
        IoOperationSort::Completed => 5,
        IoOperationSort::Duration => 6,
    }
}

fn compare_resources(left: &ResourceRow, right: &ResourceRow, view: IoViewState) -> Ordering {
    let primary = match view.resource_sort {
        IoResourceSort::Resource => left.id.cmp(&right.id),
        IoResourceSort::Kind => left.kind_label.cmp(right.kind_label),
        IoResourceSort::Reads => left.reads.cmp(&right.reads),
        IoResourceSort::Writes => left.writes.cmp(&right.writes),
        IoResourceSort::Requested => left.requested.cmp(&right.requested),
        IoResourceSort::Completed => left.completed.cmp(&right.completed),
        IoResourceSort::Errors => left.errors.cmp(&right.errors),
    };
    table_ui::directed(primary, view.resource_descending)
        .then_with(|| right.events.cmp(&left.events))
        .then_with(|| right.id.cmp(&left.id))
}

fn compare_operations(left: &OperationRow, right: &OperationRow, view: IoViewState) -> Ordering {
    let optional = |left: Option<Duration>, right: Option<Duration>| match (left, right) {
        (Some(left), Some(right)) => left.cmp(&right),
        (Some(_), None) => Ordering::Greater,
        (None, Some(_)) => Ordering::Less,
        (None, None) => Ordering::Equal,
    };
    let primary = match view.operation_sort {
        IoOperationSort::Operation => left.id.cmp(&right.id),
        IoOperationSort::Type => left.kind_label.cmp(right.kind_label),
        IoOperationSort::Outcome => left.outcome_label.cmp(right.outcome_label),
        IoOperationSort::Thread => left.thread.cmp(&right.thread),
        IoOperationSort::Requested => left.requested.cmp(&right.requested),
        IoOperationSort::Completed => left.completed.cmp(&right.completed),
        IoOperationSort::Duration => optional(left.duration, right.duration),
    };
    table_ui::directed(primary, view.operation_descending)
        .then_with(|| right.timestamp.cmp(&left.timestamp))
        .then_with(|| right.id.cmp(&left.id))
}

const RESOURCE_COLUMNS: &[Column<ResourceRow>] = &[
    Column {
        heading: "Resource",
        width: 21,
        alignment: Alignment::Left,
        sortable: true,
        format: |row| format!("#{}", row.id.get()),
        target: ListTarget::IoResourceHeader(IoResourceSort::Resource),
    },
    Column {
        heading: "Kind",
        width: 12,
        alignment: Alignment::Left,
        sortable: true,
        format: |row| row.kind_label.into(),
        target: ListTarget::IoResourceHeader(IoResourceSort::Kind),
    },
    Column {
        heading: "Reads",
        width: 9,
        alignment: Alignment::Right,
        sortable: true,
        format: |row| format_count(row.reads),
        target: ListTarget::IoResourceHeader(IoResourceSort::Reads),
    },
    Column {
        heading: "Writes",
        width: 9,
        alignment: Alignment::Right,
        sortable: true,
        format: |row| format_count(row.writes),
        target: ListTarget::IoResourceHeader(IoResourceSort::Writes),
    },
    Column {
        heading: "Requested",
        width: 20,
        alignment: Alignment::Right,
        sortable: true,
        format: |row| format_bytes(row.requested),
        target: ListTarget::IoResourceHeader(IoResourceSort::Requested),
    },
    Column {
        heading: "Completed",
        width: 20,
        alignment: Alignment::Right,
        sortable: true,
        format: |row| format_bytes(row.completed),
        target: ListTarget::IoResourceHeader(IoResourceSort::Completed),
    },
    Column {
        heading: "Errors",
        width: 9,
        alignment: Alignment::Right,
        sortable: true,
        format: |row| format_count(row.errors),
        target: ListTarget::IoResourceHeader(IoResourceSort::Errors),
    },
];

const OPERATION_COLUMNS: &[Column<OperationRow>] = &[
    Column {
        heading: "Operation",
        width: 21,
        alignment: Alignment::Left,
        sortable: true,
        format: |row| format!("#{}", row.id),
        target: ListTarget::IoOperationHeader(IoOperationSort::Operation),
    },
    Column {
        heading: "Type",
        width: 6,
        alignment: Alignment::Left,
        sortable: true,
        format: |row| row.kind_label.into(),
        target: ListTarget::IoOperationHeader(IoOperationSort::Type),
    },
    Column {
        heading: "Outcome",
        width: 13,
        alignment: Alignment::Left,
        sortable: true,
        format: |row| row.outcome_label.into(),
        target: ListTarget::IoOperationHeader(IoOperationSort::Outcome),
    },
    Column {
        heading: "Thread",
        width: 21,
        alignment: Alignment::Left,
        sortable: true,
        format: |row| format!("#{}", row.thread),
        target: ListTarget::IoOperationHeader(IoOperationSort::Thread),
    },
    Column {
        heading: "Requested",
        width: 20,
        alignment: Alignment::Right,
        sortable: true,
        format: |row| format_bytes(row.requested),
        target: ListTarget::IoOperationHeader(IoOperationSort::Requested),
    },
    Column {
        heading: "Completed",
        width: 20,
        alignment: Alignment::Right,
        sortable: true,
        format: |row| format_bytes(row.completed),
        target: ListTarget::IoOperationHeader(IoOperationSort::Completed),
    },
    Column {
        heading: "Interval",
        width: 20,
        alignment: Alignment::Right,
        sortable: true,
        format: |row| {
            row.duration.map_or_else(
                || "-".into(),
                |duration| format_runtime_duration(u64::try_from(duration.as_nanos()).unwrap_or(u64::MAX)),
            )
        },
        target: ListTarget::IoOperationHeader(IoOperationSort::Duration),
    },
];

pub(super) fn total(snapshot: &CapturedSnapshot, focus: IoFocus) -> usize {
    snapshot.ui.io.lock().ok().map_or(0, |queries| match focus {
        IoFocus::Resources => queries.resources.total(),
        IoFocus::Operations => queries.operations.total(),
    })
}

pub(super) fn draw(
    frame: &mut ratatui::Frame<'_>,
    mouse: &MouseRows,
    areas: [Rect; 2],
    snapshot: Option<&CapturedSnapshot>,
    unavailable: Option<&str>,
    view: IoViewState,
) {
    if areas.iter().all(|area| area.is_empty()) {
        return;
    }
    let result = snapshot.map_or_else(
        || Err(unavailable.unwrap_or("Capture a snapshot to inspect I/O activity.").to_owned()),
        |snapshot| draw_capture(frame, mouse, areas, snapshot, view),
    );
    if let Err(error) = result {
        for (area, title) in areas.into_iter().zip(["I/O Resources", "Operations"]) {
            grid::draw_message(frame, area, format!(" {title} "), &error, false);
        }
    }
}

fn draw_capture(
    frame: &mut ratatui::Frame<'_>,
    mouse: &MouseRows,
    areas: [Rect; 2],
    snapshot: &CapturedSnapshot,
    view: IoViewState,
) -> Result<(), String> {
    let mut queries = snapshot
        .ui
        .io
        .lock()
        .map_err(|error| format!("The I/O cache is unavailable after a panic: {error}"))?;
    let model = snapshot.model().io();
    let resources = queries.resources.load(
        Source::single(0),
        resource_sort(view),
        view.resource_descending,
        || {
            model
                .resources()
                .iter()
                .map(|resource| ResourceRow {
                    id: resource.id(),
                    kind_label: label(&resource.kind()),
                    events: resource.summary().events(),
                    reads: resource.summary().reads(),
                    writes: resource.summary().writes(),
                    requested: resource.summary().requested_bytes(),
                    completed: resource.summary().completed_bytes(),
                    errors: resource.summary().errors(),
                })
                .collect()
        },
        |left, right| compare_resources(left, right, view),
        view.resource_selected,
    );
    let selected = resources.selected(view.resource_selected).map(|row| row.id);
    if !areas[0].is_empty() {
        grid::draw(
            frame,
            mouse,
            areas[0],
            &resources,
            Presentation {
                title: " I/O Resources ".into(),
                detail: None,
                context: format!(
                    " · {} retained I/O events · capture: {} accepted, {} overwritten ({})",
                    format_count(model.summary().events()),
                    format_count(snapshot.source_total_events()),
                    format_count(snapshot.source_lost_events()),
                    format_event_loss(snapshot.source_lost_events(), snapshot.source_total_events()),
                ),
                empty: "No instrumented I/O was retained in this capture.",
                columns: RESOURCE_COLUMNS,
                sort: resource_sort(view),
                descending: view.resource_descending,
                selected: view.resource_selected,
                focused: view.focus == IoFocus::Resources,
                target: ListTarget::IoResources,
                style: |_, _| Style::default(),
            },
        );
    }
    if areas[1].is_empty() {
        return Ok(());
    }
    let Some(resource_id) = selected else {
        grid::draw_message(
            frame,
            areas[1],
            " Operations · 0 of 0 ".into(),
            "Select a resource to inspect its operations.",
            view.focus == IoFocus::Operations,
        );
        return Ok(());
    };
    let resource = model
        .get(resource_id)
        .expect("a selected resource row comes from the same I/O model");
    draw_operations(frame, mouse, areas[1], &mut queries.operations, resource, view);
    Ok(())
}

fn draw_operations(
    frame: &mut ratatui::Frame<'_>,
    mouse: &MouseRows,
    area: Rect,
    grid: &mut Grid<OperationRow>,
    resource: &Resource,
    view: IoViewState,
) {
    let operations = grid.load(
        Source::single(resource.id().get()),
        operation_sort(view),
        view.operation_descending,
        || {
            resource
                .operations()
                .iter()
                .map(|operation| OperationRow {
                    id: operation.id().get(),
                    kind_label: operation.kind().label(),
                    outcome: operation.outcome(),
                    outcome_label: label(&operation.outcome()),
                    thread: operation.thread_id().get(),
                    requested: operation.requested_bytes(),
                    completed: operation.completed_bytes(),
                    duration: operation.duration(),
                    timestamp: operation.timestamp().ticks(),
                    buffer: operation.buffer_id().map(seismograph::recorder::io::BufferId::get),
                    buffer_len: operation.buffer_len(),
                    buffer_spans: operation.buffer_span_count(),
                    resource_kind_label: label(&operation.resource_kind()),
                })
                .collect()
        },
        |left, right| compare_operations(left, right, view),
        view.operation_selected,
    );
    let detail = operations
        .selected(view.operation_selected)
        .map(|row| {
            format!(
                "buffer {} · {} across {} span(s) · resource {}",
                row.buffer.map_or_else(|| "-".into(), |id| format!("#{id}")),
                format_bytes(row.buffer_len),
                format_count(u64::from(row.buffer_spans)),
                row.resource_kind_label
            )
        })
        .unwrap_or_default();
    grid::draw(
        frame,
        mouse,
        area,
        &operations,
        Presentation {
            title: " Operations ".into(),
            context: String::new(),
            detail: Some(detail),
            empty: "No retained I/O operations match this resource.",
            columns: OPERATION_COLUMNS,
            sort: operation_sort(view),
            descending: view.operation_descending,
            selected: view.operation_selected,
            focused: view.focus == IoFocus::Operations,
            target: ListTarget::IoOperations,
            style: |row, column| {
                if column != 2 {
                    return Style::default();
                }
                if row.outcome == IoOutcome::Error {
                    Style::default().fg(Color::Red)
                } else if matches!(row.outcome, IoOutcome::Canceled | IoOutcome::Pending) {
                    Style::default().fg(Color::Yellow)
                } else {
                    Style::default()
                }
            },
        },
    );
}
