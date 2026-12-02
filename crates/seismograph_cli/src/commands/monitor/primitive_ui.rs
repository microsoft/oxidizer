// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Primitive tables backed by typed model families and operation groups.

use std::cmp::Ordering;

use ratatui::layout::{Alignment, Rect};
use ratatui::style::{Color, Style};
use ratatui::text::Line;
use ratatui::widgets::{Block, Borders, Paragraph};
use seismograph_model::operations::{Family, Operation};
use seismograph_model::{StackId, primitives};

use super::app::{PrimitiveFocus, PrimitiveHotspotSort, PrimitiveTypeSort, PrimitiveViewState};
use super::data::{AllocationStackFilter, CapturedSnapshot, PrimitiveSort};
use super::formatting::{family_label, format_count, primitive_operation_label};
use super::grid::{self, Column, Grid, Presentation, Source};
use super::mouse::{ListTarget, MouseRows};
use super::table_ui;

#[derive(Default)]
pub(super) struct Queries {
    types: Grid<TypeRow>,
    operations: Grid<OperationRow>,
    hotspots: Grid<HotspotRow>,
    detail: Option<(Option<StackId>, StackDetail)>,
}

pub(super) struct StackDetail {
    application: Vec<String>,
    complete: Vec<String>,
}

impl StackDetail {
    pub(super) fn frames(&self, filter: AllocationStackFilter) -> &[String] {
        match filter {
            AllocationStackFilter::Application => &self.application,
            AllocationStackFilter::All => &self.complete,
        }
    }
}

struct TypeRow {
    index: usize,
    kind: Family,
    label: &'static str,
    events: u64,
    objects: u64,
    contentions: u64,
}

struct OperationRow {
    index: usize,
    operation: Operation,
    label: &'static str,
    events: u64,
    objects: u64,
    threads: u64,
    hotspots: u64,
    contention: bool,
}

struct HotspotRow {
    stack_id: Option<StackId>,
    events: u64,
    location: String,
}

pub(super) fn selected_frames(snapshot: &CapturedSnapshot, selected: Option<&StackId>, allocation: bool) -> Result<StackDetail, String> {
    let addresses = selected
        .and_then(|stack| snapshot.model().capture().stack(stack))
        .unwrap_or_default()
        .iter()
        .map(|address| address.get())
        .collect::<Vec<_>>();
    let index = snapshot.filter_index.as_ref().ok_or("This snapshot has no capture model.")?;
    let lookups = index.address_lookups().iter().map(|lookup| (lookup.address, lookup)).collect();
    let format = if allocation {
        super::data::hotspot_stack
    } else {
        super::data::primitive_stack
    };
    Ok(StackDetail {
        application: format(&addresses, &lookups, AllocationStackFilter::Application),
        complete: format(&addresses, &lookups, AllocationStackFilter::All),
    })
}

fn first_location(snapshot: &CapturedSnapshot, stack_id: Option<&StackId>, filter: AllocationStackFilter) -> String {
    let Ok(detail) = selected_frames(snapshot, stack_id, false) else {
        return "No application frames after filtering".into();
    };
    detail.frames(filter).first().cloned().unwrap_or_else(|| {
        if stack_id.is_none() {
            "Backtraces disabled".into()
        } else {
            "No application frames after filtering".into()
        }
    })
}

fn type_sort(view: PrimitiveViewState) -> usize {
    match view.type_sort {
        PrimitiveTypeSort::Type => 0,
        PrimitiveTypeSort::Events => 1,
        PrimitiveTypeSort::Objects => 2,
        PrimitiveTypeSort::Contentions => 3,
    }
}

fn operation_sort(view: PrimitiveViewState) -> usize {
    match view.sort {
        PrimitiveSort::Events => 1,
        PrimitiveSort::Objects => 2,
        PrimitiveSort::Threads => 3,
        PrimitiveSort::Hotspots => 4,
    }
}

fn compare_types(left: &TypeRow, right: &TypeRow, view: PrimitiveViewState) -> Ordering {
    let primary = match view.type_sort {
        PrimitiveTypeSort::Type => left.label.cmp(right.label),
        PrimitiveTypeSort::Events => left.events.cmp(&right.events),
        PrimitiveTypeSort::Objects => left.objects.cmp(&right.objects),
        PrimitiveTypeSort::Contentions => left.contentions.cmp(&right.contentions),
    };
    table_ui::directed(primary, view.type_descending).then_with(|| {
        if view.type_sort == PrimitiveTypeSort::Contentions {
            right.events.cmp(&left.events).then_with(|| left.label.cmp(right.label))
        } else {
            left.label.cmp(right.label)
        }
    })
}

fn compare_operations(left: &OperationRow, right: &OperationRow, view: PrimitiveViewState) -> Ordering {
    right
        .contention
        .cmp(&left.contention)
        .then_with(|| {
            let primary = match view.sort {
                PrimitiveSort::Events => left.events.cmp(&right.events),
                PrimitiveSort::Objects => left.objects.cmp(&right.objects),
                PrimitiveSort::Threads => left.threads.cmp(&right.threads),
                PrimitiveSort::Hotspots => left.hotspots.cmp(&right.hotspots),
            };
            table_ui::directed(primary, view.descending)
        })
        .then_with(|| table_ui::directed(left.events.cmp(&right.events), view.descending))
        .then_with(|| left.index.cmp(&right.index))
}

fn compare_hotspots(left: &HotspotRow, right: &HotspotRow, view: PrimitiveViewState) -> Ordering {
    let primary = match view.hotspot_sort {
        PrimitiveHotspotSort::Events => left.events.cmp(&right.events),
        PrimitiveHotspotSort::Location => left.location.cmp(&right.location),
    };
    table_ui::directed(primary, view.hotspot_descending)
        .then_with(|| left.location.cmp(&right.location))
        .then_with(|| left.stack_id.cmp(&right.stack_id))
}

const TYPE_COLUMNS: &[Column<TypeRow>] = &[
    Column {
        heading: "Type",
        width: 19,
        alignment: Alignment::Left,
        sortable: true,
        format: |row| row.label.into(),
        target: ListTarget::PrimitiveTypeHeader(PrimitiveTypeSort::Type),
    },
    Column {
        heading: "Events",
        width: 14,
        alignment: Alignment::Right,
        sortable: true,
        format: |row| format_count(row.events),
        target: ListTarget::PrimitiveTypeHeader(PrimitiveTypeSort::Events),
    },
    Column {
        heading: "Objects",
        width: 14,
        alignment: Alignment::Right,
        sortable: true,
        format: |row| format_count(row.objects),
        target: ListTarget::PrimitiveTypeHeader(PrimitiveTypeSort::Objects),
    },
    Column {
        heading: "Contentions",
        width: 14,
        alignment: Alignment::Right,
        sortable: true,
        format: |row| format_count(row.contentions),
        target: ListTarget::PrimitiveTypeHeader(PrimitiveTypeSort::Contentions),
    },
];

const OPERATION_COLUMNS: &[Column<OperationRow>] = &[
    Column {
        heading: "Operation",
        width: 28,
        alignment: Alignment::Left,
        sortable: false,
        format: |row| row.label.into(),
        target: ListTarget::PrimitiveOperations,
    },
    Column {
        heading: "Events",
        width: 14,
        alignment: Alignment::Right,
        sortable: true,
        format: |row| format_count(row.events),
        target: ListTarget::PrimitiveOperationHeader(PrimitiveSort::Events),
    },
    Column {
        heading: "Objects",
        width: 12,
        alignment: Alignment::Right,
        sortable: true,
        format: |row| format_count(row.objects),
        target: ListTarget::PrimitiveOperationHeader(PrimitiveSort::Objects),
    },
    Column {
        heading: "Threads",
        width: 12,
        alignment: Alignment::Right,
        sortable: true,
        format: |row| format_count(row.threads),
        target: ListTarget::PrimitiveOperationHeader(PrimitiveSort::Threads),
    },
    Column {
        heading: "Hotspots",
        width: 12,
        alignment: Alignment::Right,
        sortable: true,
        format: |row| format_count(row.hotspots),
        target: ListTarget::PrimitiveOperationHeader(PrimitiveSort::Hotspots),
    },
];

fn hotspot_columns(width: u16) -> [Column<HotspotRow>; 2] {
    [
        Column {
            heading: "Events",
            width: 12,
            alignment: Alignment::Right,
            sortable: true,
            format: |row| format_count(row.events),
            target: ListTarget::PrimitiveHotspotHeader(PrimitiveHotspotSort::Events),
        },
        Column {
            heading: "Location",
            width: width.saturating_sub(15),
            alignment: Alignment::Left,
            sortable: true,
            format: |row| row.location.clone(),
            target: ListTarget::PrimitiveHotspotHeader(PrimitiveHotspotSort::Location),
        },
    ]
}

pub(super) fn total(snapshot: &CapturedSnapshot, view: PrimitiveViewState) -> usize {
    let model = snapshot.model().primitives();
    let Some(family) = model.families().get(view.primitive_selected) else {
        return model.families().len();
    };
    match view.focus {
        PrimitiveFocus::Types => model.families().len(),
        PrimitiveFocus::Operations => family.operations().len(),
        PrimitiveFocus::Hotspots => family
            .operations()
            .get(view.operation_selected)
            .map_or(0, |operation| operation.hotspots().len()),
    }
}

pub(super) fn draw(
    frame: &mut ratatui::Frame<'_>,
    mouse: &MouseRows,
    areas: [Rect; 4],
    snapshot: Option<&CapturedSnapshot>,
    unavailable: Option<&str>,
    view: PrimitiveViewState,
) {
    if areas.iter().all(|area| area.is_empty()) {
        return;
    }
    let result = snapshot.map_or_else(
        || {
            Err(unavailable
                .unwrap_or("Capture a snapshot to inspect primitive activity.")
                .to_owned())
        },
        |snapshot| draw_capture(frame, mouse, areas, snapshot, view),
    );
    if let Err(error) = result {
        for (area, title) in areas.into_iter().zip(["Primitive Types", "Operations", "Hotspots", "Stack Trace"]) {
            grid::draw_message(frame, area, format!(" {title} "), &error, false);
        }
    }
}

fn draw_types(
    frame: &mut ratatui::Frame<'_>,
    mouse: &MouseRows,
    area: Rect,
    grid: &mut Grid<TypeRow>,
    snapshot: &CapturedSnapshot,
    view: PrimitiveViewState,
) -> Option<(usize, Family)> {
    let model = snapshot.model().primitives();
    let types = grid.load(
        Source::single(0),
        type_sort(view),
        view.type_descending,
        || {
            model
                .families()
                .iter()
                .enumerate()
                .map(|(index, family)| TypeRow {
                    index,
                    kind: family.kind(),
                    label: family_label(family.kind()),
                    events: family.summary().events(),
                    objects: family.summary().objects(),
                    contentions: family.summary().contentions(),
                })
                .collect()
        },
        |left, right| compare_types(left, right, view),
        view.primitive_selected,
    );
    grid::draw(
        frame,
        mouse,
        area,
        &types,
        Presentation {
            title: " Primitive Types ".into(),
            detail: None,
            context: format!(
                " · {} retained primitive · {} source accepted · {} overwritten",
                format_count(model.summary().events()),
                format_count(snapshot.source_total_events()),
                format_count(snapshot.source_lost_events())
            ),
            empty: "No instrumented primitive activity matches the selection.",
            columns: TYPE_COLUMNS,
            sort: type_sort(view),
            descending: view.type_descending,
            selected: view.primitive_selected,
            focused: view.focus == PrimitiveFocus::Types,
            target: ListTarget::PrimitiveTypes,
            style: |_, column| {
                if column == 3 {
                    Style::default().fg(Color::Yellow)
                } else {
                    Style::default()
                }
            },
        },
    );
    types.selected(view.primitive_selected).map(|row| (row.index, row.kind))
}

fn draw_operations(
    frame: &mut ratatui::Frame<'_>,
    mouse: &MouseRows,
    area: Rect,
    grid: &mut Grid<OperationRow>,
    family_index: usize,
    family: &primitives::Family,
    view: PrimitiveViewState,
) -> Option<(usize, Operation)> {
    let operations = grid.load(
        Source::single(u64::try_from(family_index).unwrap_or(u64::MAX)),
        operation_sort(view),
        view.descending,
        || {
            family
                .operations()
                .iter()
                .enumerate()
                .map(|(index, operation)| OperationRow {
                    index,
                    operation: operation.operation(),
                    label: primitive_operation_label(operation.operation()),
                    events: operation.summary().events(),
                    objects: operation.summary().objects(),
                    threads: operation.summary().threads(),
                    hotspots: u64::try_from(operation.hotspots().len()).unwrap_or(u64::MAX),
                    contention: operation.operation().is_contention(),
                })
                .collect()
        },
        |left, right| compare_operations(left, right, view),
        view.operation_selected,
    );
    grid::draw(
        frame,
        mouse,
        area,
        &operations,
        Presentation {
            title: " Operations ".into(),
            context: String::new(),
            detail: None,
            empty: "No operations match this primitive type.",
            columns: OPERATION_COLUMNS,
            sort: operation_sort(view),
            descending: view.descending,
            selected: view.operation_selected,
            focused: view.focus == PrimitiveFocus::Operations,
            target: ListTarget::PrimitiveOperations,
            style: |row, _| {
                if row.contention {
                    Style::default().fg(Color::Yellow)
                } else {
                    Style::default()
                }
            },
        },
    );
    operations.selected(view.operation_selected).map(|row| (row.index, row.operation))
}

fn draw_capture(
    frame: &mut ratatui::Frame<'_>,
    mouse: &MouseRows,
    areas: [Rect; 4],
    snapshot: &CapturedSnapshot,
    view: PrimitiveViewState,
) -> Result<(), String> {
    let mut queries = snapshot
        .ui
        .primitives
        .lock()
        .map_err(|error| format!("The primitive cache is unavailable after a panic: {error}"))?;
    let selected_type = draw_types(frame, mouse, areas[0], &mut queries.types, snapshot, view);
    if areas[1..].iter().all(|area| area.is_empty()) {
        return Ok(());
    }
    let Some((family_index, family_kind)) = selected_type else {
        draw_dependents(frame, &areas[1..], "Select a primitive type to inspect its operations.");
        return Ok(());
    };
    let family = snapshot
        .model()
        .primitives()
        .family(family_kind)
        .expect("a selected family row comes from the same primitive model");
    let selected_operation = draw_operations(frame, mouse, areas[1], &mut queries.operations, family_index, family, view);
    if areas[2..].iter().all(|area| area.is_empty()) {
        return Ok(());
    }
    let Some((operation_index, operation_kind)) = selected_operation else {
        draw_dependents(frame, &areas[2..], "Select an operation to inspect its hotspots.");
        return Ok(());
    };
    let operation = family
        .operations()
        .iter()
        .find(|group| group.operation() == operation_kind)
        .expect("a selected operation row comes from the same family");
    let source = Source::values([
        u64::try_from(family_index).unwrap_or(u64::MAX),
        u64::try_from(operation_index).unwrap_or(u64::MAX),
        u64::from(view.stack_filter == AllocationStackFilter::Application),
        0,
    ]);
    let Queries { hotspots, detail, .. } = &mut *queries;
    let hotspots = hotspots.load(
        source,
        usize::from(view.hotspot_sort == PrimitiveHotspotSort::Location),
        view.hotspot_descending,
        || {
            operation
                .hotspots()
                .iter()
                .map(|hotspot| HotspotRow {
                    stack_id: hotspot.stack_id(),
                    events: hotspot.events(),
                    location: first_location(snapshot, hotspot.stack_id().as_ref(), view.stack_filter),
                })
                .collect()
        },
        |left, right| compare_hotspots(left, right, view),
        view.hotspot_selected,
    );
    let columns = hotspot_columns(areas[2].width);
    grid::draw(
        frame,
        mouse,
        areas[2],
        &hotspots,
        Presentation {
            title: " Hotspots ".into(),
            context: String::new(),
            detail: None,
            empty: "No hotspots match this operation.",
            columns: &columns,
            sort: usize::from(view.hotspot_sort == PrimitiveHotspotSort::Location),
            descending: view.hotspot_descending,
            selected: view.hotspot_selected,
            focused: view.focus == PrimitiveFocus::Hotspots,
            target: ListTarget::PrimitiveHotspots,
            style: |_, _| Style::default(),
        },
    );
    if !areas[3].is_empty() {
        draw_stack(frame, areas[3], snapshot, detail, hotspots.selected(view.hotspot_selected), view)?;
    }
    Ok(())
}

fn draw_dependents(frame: &mut ratatui::Frame<'_>, areas: &[Rect], message: &str) {
    for (area, title) in areas.iter().rev().zip(["Stack Trace", "Hotspots", "Operations"]) {
        grid::draw_message(frame, *area, format!(" {title} · 0 of 0 "), message, false);
    }
}

fn draw_stack(
    frame: &mut ratatui::Frame<'_>,
    area: Rect,
    snapshot: &CapturedSnapshot,
    cached: &mut Option<(Option<StackId>, StackDetail)>,
    selected: Option<&HotspotRow>,
    view: PrimitiveViewState,
) -> Result<(), String> {
    let Some(hotspot) = selected else {
        grid::draw_message(frame, area, " Stack Trace ".into(), "Select a hotspot to inspect its stack.", false);
        return Ok(());
    };
    if cached.as_ref().is_none_or(|(key, _)| key != &hotspot.stack_id) {
        *cached = Some((
            hotspot.stack_id.clone(),
            selected_frames(snapshot, hotspot.stack_id.as_ref(), false)?,
        ));
    }
    let stack = cached
        .as_ref()
        .expect("a selected stack initializes its detail cache")
        .1
        .frames(view.stack_filter);
    let visible = usize::from(area.height.saturating_sub(2));
    let scroll = view.stack_scroll.min(stack.len().saturating_sub(visible));
    let lines = if stack.is_empty() {
        vec![Line::from("Backtraces were not captured for this hotspot.")]
    } else {
        stack
            .iter()
            .enumerate()
            .skip(scroll)
            .take(visible)
            .map(|(index, frame)| Line::from(format!("{index:>3}  {frame}")))
            .collect()
    };
    frame.render_widget(
        Paragraph::new(lines).block(
            Block::default()
                .title(format!(
                    " Stack Trace · {} · {} ",
                    if view.stack_filter == AllocationStackFilter::Application {
                        "application frames"
                    } else {
                        "all frames"
                    },
                    stack.first().map_or("Backtraces disabled", String::as_str)
                ))
                .borders(Borders::ALL),
        ),
        area,
    );
    Ok(())
}
