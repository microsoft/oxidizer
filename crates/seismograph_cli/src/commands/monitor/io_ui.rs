// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! I/O tables backed by paired typed model operations.

use std::cmp::Ordering;
use std::time::Duration;

use ratatui::layout::{Alignment, Rect};
use ratatui::style::{Color, Style};
use ratatui::text::Line;
use seismograph::recorder::io::{IoOutcome, IoResourceId};
use seismograph_model::Label;
use seismograph_model::io::Resource;

use super::app::{IoFocus, IoOperationSort, IoResourceSort, IoViewState};
use super::data::CapturedSnapshot;
use super::formatting::{format_bytes, format_count, format_location, format_location_tail, format_runtime_duration};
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
    location: Option<String>,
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
    let primary = match view.operation_sort {
        IoOperationSort::Operation => left.id.cmp(&right.id),
        IoOperationSort::Type => left.kind_label.cmp(right.kind_label),
        IoOperationSort::Outcome => left.outcome_label.cmp(right.outcome_label),
        IoOperationSort::Thread => left.thread.cmp(&right.thread),
        IoOperationSort::Requested => left.requested.cmp(&right.requested),
        IoOperationSort::Completed => left.completed.cmp(&right.completed),
        IoOperationSort::Duration => compare_optional_duration(left.duration, right.duration),
    };
    table_ui::directed(primary, view.operation_descending)
        .then_with(|| right.timestamp.cmp(&left.timestamp))
        .then_with(|| right.id.cmp(&left.id))
}

fn compare_optional_duration(left: Option<Duration>, right: Option<Duration>) -> Ordering {
    match (left, right) {
        (Some(left), Some(right)) => left.cmp(&right),
        (Some(_), None) => Ordering::Greater,
        (None, Some(_)) => Ordering::Less,
        (None, None) => Ordering::Equal,
    }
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
        // #[gamma::skip(literal.int_increment, tag = "equivalent", reason = "This immutable snapshot has one I/O resource table source; any fixed source key identifies the same cached rows.")]
        Source::single(0),
        // #[gamma::skip(expr.increment, tag = "equivalent", reason = "Adding a constant to all distinct sort-cache keys preserves invalidation and does not change the comparator or displayed sort column.")]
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
    // #[gamma::skip(cond.always_true, tag = "equivalent", reason = "The only body call is grid::draw, which returns immediately for an empty rectangle before rendering or mouse registration.")]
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
        // #[gamma::skip(call.replace_with_default,call_result.default,expr.increment, tag = "equivalent", reason = "This value is only the cache key for the selected comparator; remapping distinct sort variants does not change sorting or presentation.")]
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
                    location: operation.location().map(ToString::to_string),
                })
                .collect()
        },
        |left, right| compare_operations(left, right, view),
        view.operation_selected,
    );
    let detail = operations
        .selected(view.operation_selected)
        .map(|row| {
            let suffix = format!(
                " · buffer {} · {} across {} span(s) · resource {}",
                row.buffer.map_or_else(|| "-".into(), |id| format!("#{id}")),
                format_bytes(row.buffer_len),
                format_count(u64::from(row.buffer_spans)),
                row.resource_kind_label
            );
            let location = format_location(row.location.as_deref());
            let available = area.width.saturating_sub(4);
            let fixed_width = u16::try_from(Line::from("Location: ").width() + Line::from(suffix.as_str()).width()).unwrap_or(u16::MAX);
            let max_width = available.saturating_sub(fixed_width).max(1);
            format!("Location: {}{suffix}", format_location_tail(&location, max_width))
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
            style: operation_style,
        },
    );
}

fn operation_style(row: &OperationRow, column: usize) -> Style {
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
}

#[cfg(test)]
mod tests {
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    use seismograph::recorder::event::{Event, EventKind, EventPayload, EventSequence, EventTimestamp, Events};
    use seismograph::recorder::io::{BufferId, IoEvent, IoOperationId, IoResourceKind};
    use seismograph::recorder::thread::ThreadId;
    use seismograph::snapshot::DecodedSnapshot;

    use super::*;

    fn view(resource_sort: IoResourceSort, operation_sort: IoOperationSort) -> IoViewState {
        IoViewState {
            focus: IoFocus::Resources,
            resource_selected: 0,
            operation_selected: 0,
            resource_sort,
            resource_descending: false,
            operation_sort,
            operation_descending: false,
        }
    }

    fn resource(id: u64, values: [u64; 6]) -> ResourceRow {
        ResourceRow {
            id: IoResourceId::from_raw(id).unwrap(),
            kind_label: if id == 1 { "File" } else { "TcpStream" },
            events: values[0],
            reads: values[1],
            writes: values[2],
            requested: values[3],
            completed: values[4],
            errors: values[5],
        }
    }

    fn operation(id: u64, duration: Option<Duration>) -> OperationRow {
        OperationRow {
            id,
            kind_label: if id == 1 { "Read" } else { "Write" },
            outcome: if id == 1 { IoOutcome::Success } else { IoOutcome::Error },
            outcome_label: if id == 1 { "Success" } else { "Error" },
            thread: id,
            requested: id * 10,
            completed: id * 9,
            duration,
            timestamp: id * 100,
            buffer: Some(id + 10),
            buffer_len: id * 20,
            buffer_spans: u32::try_from(id).unwrap(),
            resource_kind_label: if id == 1 { "File" } else { "TcpStream" },
            location: None,
        }
    }

    const AREAS: [Rect; 2] = [Rect::new(0, 0, 120, 6), Rect::new(0, 6, 120, 6)];
    const RESOURCE_SORTS: [IoResourceSort; 7] = [
        IoResourceSort::Resource,
        IoResourceSort::Kind,
        IoResourceSort::Reads,
        IoResourceSort::Writes,
        IoResourceSort::Requested,
        IoResourceSort::Completed,
        IoResourceSort::Errors,
    ];
    const OPERATION_SORTS: [IoOperationSort; 7] = [
        IoOperationSort::Operation,
        IoOperationSort::Type,
        IoOperationSort::Outcome,
        IoOperationSort::Thread,
        IoOperationSort::Requested,
        IoOperationSort::Completed,
        IoOperationSort::Duration,
    ];

    /// Draws into a fixed-width terminal that extends through the lowest panel boundary.
    fn draw_terminal(
        areas: [Rect; 2],
        snapshot: Option<&CapturedSnapshot>,
        unavailable: Option<&str>,
        view: IoViewState,
    ) -> Terminal<TestBackend> {
        let height = areas[0].bottom().max(areas[1].bottom()).max(1);
        let mut terminal = Terminal::new(TestBackend::new(120, height)).unwrap();
        terminal
            .draw(|frame| draw(frame, &MouseRows::default(), areas, snapshot, unavailable, view))
            .unwrap();
        terminal
    }

    fn render(areas: [Rect; 2], snapshot: Option<&CapturedSnapshot>, unavailable: Option<&str>, view: IoViewState) -> String {
        super::super::test_ui::buffer_text(&draw_terminal(areas, snapshot, unavailable, view))
    }

    fn io_snapshot() -> Box<CapturedSnapshot> {
        let event = |sequence, timestamp, kind, operation_id, resource_id, outcome| {
            Event::new(
                ThreadId::new(7),
                EventSequence::new(sequence),
                kind,
                EventPayload::Io(
                    IoEvent::new(
                        IoOperationId::from_raw(operation_id).unwrap(),
                        IoResourceId::from_raw(resource_id).unwrap(),
                        if resource_id == 1 {
                            IoResourceKind::File
                        } else {
                            IoResourceKind::TcpStream
                        },
                        outcome,
                    )
                    .buffer_id(BufferId::from_raw(3).unwrap())
                    .requested_bytes(4_096)
                    .completed_bytes(if matches!(kind, EventKind::IoReadFinished | EventKind::IoWriteFinished) {
                        2_048
                    } else {
                        0
                    })
                    .buffer_len(8_192)
                    .buffer_span_count(2),
                ),
            )
            .timestamp(EventTimestamp::from_ticks(timestamp))
        };
        super::super::snapshot::prepare(
            DecodedSnapshot::new().events(Events::new().total_events(7).lost_events(1).events(vec![
                event(1, 10, EventKind::IoReadStarted, 1, 1, IoOutcome::Pending),
                event(2, 30, EventKind::IoReadFinished, 1, 1, IoOutcome::Success),
                event(3, 20, EventKind::IoWriteStarted, 2, 2, IoOutcome::Pending),
                event(4, 40, EventKind::IoWriteFinished, 2, 2, IoOutcome::Error),
                event(5, 50, EventKind::IoWriteStarted, 3, 1, IoOutcome::Pending),
                event(6, 80, EventKind::IoWriteFinished, 3, 1, IoOutcome::Error),
            ])),
        )
        .unwrap()
    }

    #[test]
    fn io_sort_keys_mark_their_visible_columns() {
        for sort in RESOURCE_SORTS {
            assert_eq!(
                RESOURCE_COLUMNS[resource_sort(view(sort, IoOperationSort::Operation))].target,
                ListTarget::IoResourceHeader(sort)
            );
        }
        for sort in OPERATION_SORTS {
            assert_eq!(
                OPERATION_COLUMNS[operation_sort(view(IoResourceSort::Resource, sort))].target,
                ListTarget::IoOperationHeader(sort)
            );
        }
    }

    #[test]
    fn io_comparators_order_every_visible_column() {
        let left = resource(1, [9, 1, 2, 3, 4, 5]);
        let cases = [
            resource(2, [9, 1, 2, 3, 4, 5]),
            resource(2, [9, 1, 2, 3, 4, 5]),
            resource(1, [9, 2, 2, 3, 4, 5]),
            resource(1, [9, 1, 3, 3, 4, 5]),
            resource(1, [9, 1, 2, 4, 4, 5]),
            resource(1, [9, 1, 2, 3, 5, 5]),
            resource(1, [9, 1, 2, 3, 4, 6]),
        ];
        for (sort, right) in RESOURCE_SORTS.into_iter().zip(cases) {
            for (resource_descending, expected) in [(false, Ordering::Less), (true, Ordering::Greater)] {
                assert_eq!(
                    compare_resources(
                        &left,
                        &right,
                        IoViewState {
                            resource_descending,
                            ..view(sort, IoOperationSort::Operation)
                        },
                    ),
                    expected,
                    "{sort:?} descending={resource_descending}"
                );
            }
        }

        let left = operation(1, Some(Duration::from_nanos(10)));
        let right = operation(2, Some(Duration::from_nanos(20)));
        for (sort, expected) in OPERATION_SORTS.into_iter().zip([
            Ordering::Less,
            Ordering::Less,
            Ordering::Greater,
            Ordering::Less,
            Ordering::Less,
            Ordering::Less,
            Ordering::Less,
        ]) {
            assert_eq!(
                compare_operations(&left, &right, view(IoResourceSort::Resource, sort)),
                expected,
                "{sort:?}"
            );
        }
        let pending = OperationRow {
            duration: None,
            ..operation(3, None)
        };
        assert_eq!(
            compare_operations(&pending, &left, view(IoResourceSort::Resource, IoOperationSort::Duration)),
            Ordering::Less
        );
        assert_eq!(
            compare_operations(
                &pending,
                &operation(4, None),
                view(IoResourceSort::Resource, IoOperationSort::Duration),
            ),
            Ordering::Greater
        );
        assert_eq!(
            [
                compare_optional_duration(Some(Duration::from_nanos(1)), Some(Duration::from_nanos(2))),
                compare_optional_duration(Some(Duration::from_nanos(1)), None),
                compare_optional_duration(None, Some(Duration::from_nanos(1))),
                compare_optional_duration(None, None),
            ],
            [Ordering::Less, Ordering::Greater, Ordering::Less, Ordering::Equal]
        );
        assert_eq!(
            compare_operations(
                &left,
                &OperationRow {
                    duration: None,
                    ..operation(0, None)
                },
                view(IoResourceSort::Resource, IoOperationSort::Duration),
            ),
            Ordering::Greater
        );
    }

    #[test]
    fn io_intervals_and_outcome_styles_format_operation_cells() {
        assert_eq!(
            (OPERATION_COLUMNS[6].format)(&operation(2, Some(Duration::from_micros(2)))),
            "2.00µs"
        );
        assert_eq!((OPERATION_COLUMNS[6].format)(&operation(1, None)), "-");
        assert_eq!(operation_style(&operation(2, None), 2).fg, Some(Color::Red));
        let pending = OperationRow {
            outcome: IoOutcome::Pending,
            ..operation(1, None)
        };
        assert_eq!(operation_style(&pending, 2).fg, Some(Color::Yellow));
        assert_eq!(operation_style(&pending, 1), Style::default());
    }

    #[test]
    fn io_rendering_exposes_resources_operations_buffers_and_styles() {
        let snapshot = io_snapshot();
        let terminal = draw_terminal(
            AREAS,
            Some(&snapshot),
            None,
            view(IoResourceSort::Completed, IoOperationSort::Duration),
        );
        insta::assert_snapshot!("io_resources_and_operations", super::super::test_ui::buffer_text(&terminal));
        assert_eq!(total(&snapshot, IoFocus::Resources), 2);
        assert_eq!(total(&snapshot, IoFocus::Operations), 1);
        let red = terminal
            .backend()
            .buffer()
            .content()
            .iter()
            .filter(|cell| cell.style().fg == Some(Color::Red))
            .map(ratatui::buffer::Cell::symbol)
            .collect::<String>();
        assert_eq!(red.trim_end(), "error");

        for (focus, borders) in [
            (IoFocus::Resources, [Color::Cyan, Color::DarkGray]),
            (IoFocus::Operations, [Color::DarkGray, Color::Cyan]),
        ] {
            let terminal = draw_terminal(
                AREAS,
                Some(&snapshot),
                None,
                IoViewState {
                    focus,
                    ..view(IoResourceSort::Resource, IoOperationSort::Operation)
                },
            );
            let buffer = terminal.backend().buffer();
            assert_eq!(
                [buffer[(0, 0)].style().fg, buffer[(0, 6)].style().fg],
                borders.map(Some),
                "{focus:?}"
            );
        }
    }

    #[test]
    fn io_sorting_reorders_cached_resource_and_operation_rows() {
        let snapshot = io_snapshot();
        let mut matrix = Vec::new();
        for sort in RESOURCE_SORTS {
            for resource_descending in [false, true] {
                let text = render(
                    AREAS,
                    Some(&snapshot),
                    None,
                    IoViewState {
                        resource_descending,
                        ..view(sort, IoOperationSort::Operation)
                    },
                );
                let heading = RESOURCE_COLUMNS[resource_sort(view(sort, IoOperationSort::Operation))].heading;
                matrix.push(format!("resources by {heading}, descending={resource_descending}"));
                // Skip the size line and the top border; keep the header and both resource rows.
                matrix.extend(text.lines().skip(usize::from(AREAS[0].y) + 2).take(3).map(str::to_owned));
            }
        }
        for sort in OPERATION_SORTS {
            for operation_descending in [false, true] {
                let text = render(
                    AREAS,
                    Some(&snapshot),
                    None,
                    IoViewState {
                        operation_descending,
                        ..view(IoResourceSort::Resource, sort)
                    },
                );
                let heading = OPERATION_COLUMNS[operation_sort(view(IoResourceSort::Resource, sort))].heading;
                matrix.push(format!("operations by {heading}, descending={operation_descending}"));
                // Skip the size line and the operation border; keep the header and both rows.
                matrix.extend(text.lines().skip(usize::from(AREAS[1].y) + 2).take(3).map(str::to_owned));
            }
        }
        insta::assert_snapshot!("io_sort_matrix", matrix.join("\n"));
    }

    #[test]
    fn io_resource_selection_refreshes_cached_operation_rows() {
        let snapshot = io_snapshot();
        let file_selected = view(IoResourceSort::Resource, IoOperationSort::Operation);
        let tcp_selected = IoViewState {
            resource_selected: 1,
            ..file_selected
        };
        for (name, state, selected_row) in [
            ("io_file_resource_selected", file_selected, 0),
            ("io_tcp_resource_selected", tcp_selected, 1),
        ] {
            let terminal = draw_terminal(AREAS, Some(&snapshot), None, state);
            insta::assert_snapshot!(name, super::super::test_ui::buffer_text(&terminal));
            let selected = super::table_ui::selection_style(true);
            let buffer = terminal.backend().buffer();
            for row in 0..2 {
                assert_eq!(
                    buffer[(2, u16::try_from(row).unwrap() + 2)].style().bg == selected.bg,
                    row == selected_row,
                    "selected row {selected_row}, inspected row {row}"
                );
            }
        }
    }

    #[test]
    fn io_messages_preserve_diagnostics_and_focus() {
        let default_view = view(IoResourceSort::Resource, IoOperationSort::Operation);
        let terminal = draw_terminal(AREAS, None, Some("capture failed"), default_view);
        insta::assert_snapshot!("io_unavailable", super::super::test_ui::buffer_text(&terminal));
        let buffer = terminal.backend().buffer();
        assert_eq!([buffer[(0, 0)].style().fg, buffer[(0, 6)].style().fg], [Some(Color::DarkGray); 2]);
        insta::assert_snapshot!("io_without_snapshot", render([Rect::ZERO, AREAS[1]], None, None, default_view));

        let empty = super::super::snapshot::prepare(DecodedSnapshot::default()).unwrap();
        insta::assert_snapshot!("io_empty", render(AREAS, Some(&empty), None, default_view));
        let terminal = draw_terminal(
            AREAS,
            Some(&empty),
            None,
            IoViewState {
                focus: IoFocus::Operations,
                ..default_view
            },
        );
        assert_eq!(terminal.backend().buffer()[(0, 6)].style().fg, Some(Color::Cyan));

        let poisoned = super::super::snapshot::prepare(DecodedSnapshot::default()).unwrap();
        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _guard = poisoned.ui.io.lock().unwrap();
            panic!("poison I/O");
        }));
        assert_eq!(total(&poisoned, IoFocus::Resources), 0);
        insta::assert_snapshot!("io_poisoned", render(AREAS, Some(&poisoned), None, default_view));
    }

    #[test]
    fn io_layout_guards_do_not_query_or_erase_hidden_panels() {
        let default_view = view(IoResourceSort::Resource, IoOperationSort::Operation);
        let snapshot = io_snapshot();
        draw_terminal([Rect::ZERO; 2], Some(&snapshot), None, default_view);
        assert_eq!(total(&snapshot, IoFocus::Resources), 0);
        assert_eq!(total(&snapshot, IoFocus::Operations), 0);

        let snapshot = io_snapshot();
        insta::assert_snapshot!(
            "io_resources_only",
            render([AREAS[0], Rect::ZERO], Some(&snapshot), None, default_view)
        );
        assert_eq!(total(&snapshot, IoFocus::Resources), 2);
        assert_eq!(total(&snapshot, IoFocus::Operations), 0);
    }

    #[test]
    fn io_long_operation_location_preserves_tail_and_buffer_details() {
        let mut decoded = DecodedSnapshot::new();
        let long_path = "crates/my_service/src/storage/engine/wal/segment_writer.rs";
        let make_event = |sequence, ticks, kind, outcome, completed| {
            Event::new(
                ThreadId::new(1),
                EventSequence::new(sequence),
                kind,
                EventPayload::Io(
                    IoEvent::new(
                        IoOperationId::from_raw(1).unwrap(),
                        IoResourceId::from_raw(10).unwrap(),
                        IoResourceKind::File,
                        outcome,
                    )
                    .buffer_id(BufferId::from_raw(7).unwrap())
                    .requested_bytes(4_096)
                    .completed_bytes(completed)
                    .buffer_len(4_096)
                    .buffer_span_count(2),
                ),
            )
            .timestamp(EventTimestamp::from_ticks(ticks))
            .location(seismograph::Location::new(long_path, 215, 13))
        };
        decoded.events = Events::new().total_events(2).events(vec![
            make_event(1, 10, EventKind::IoWriteStarted, IoOutcome::Pending, 0),
            make_event(2, 20, EventKind::IoWriteFinished, IoOutcome::Success, 4_096),
        ]);
        let snapshot = super::super::snapshot::prepare(decoded).unwrap();
        let rendered = render(
            [Rect::new(0, 0, 100, 5), Rect::new(0, 5, 100, 6)],
            Some(&snapshot),
            None,
            view(IoResourceSort::Resource, IoOperationSort::Operation),
        );
        assert!(rendered.contains("…/wal/segment_writer.rs:215:13"), "{rendered}");
        assert!(
            rendered.contains("buffer #7 · 4.00 KiB across 2 span(s) · resource File"),
            "{rendered}"
        );

        let narrow = render(
            [Rect::new(0, 0, 50, 5), Rect::new(0, 5, 50, 6)],
            Some(&snapshot),
            None,
            view(IoResourceSort::Resource, IoOperationSort::Operation),
        );
        assert!(narrow.contains("Location: … · buffer #7"), "{narrow}");
    }
}
