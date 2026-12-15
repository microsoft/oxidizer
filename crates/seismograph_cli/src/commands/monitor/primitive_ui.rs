// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Primitive tables backed by typed model families and operation groups.

use std::cmp::Ordering;

use ratatui::layout::{Alignment, Rect};
use ratatui::style::{Color, Style};
use ratatui::text::Line;
use ratatui::widgets::{Block, Borders, Paragraph};
use seismograph_model::{CallSite, StackId, primitives};

use super::app::{PrimitiveFocus, PrimitiveHotspotSort, PrimitiveTypeSort, PrimitiveViewState};
use super::data::{AllocationStackFilter, CapturedSnapshot, PrimitiveSort};
use super::formatting::{
    LOCATION_UNAVAILABLE, family_label, format_count, format_location, format_location_tail, primitive_operation_label,
};
use super::grid::{self, Column, Grid, Page, Presentation, Source};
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
    label: &'static str,
    events: u64,
    objects: u64,
    contentions: u64,
}

struct OperationRow {
    index: usize,
    label: &'static str,
    events: u64,
    objects: u64,
    threads: u64,
    hotspots: usize,
    contention: bool,
}

struct HotspotRow {
    call_site: CallSite,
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
    Ok(StackDetail {
        application: super::data::filtered_stack_with(
            &addresses,
            |address| index.lookup_address(address),
            AllocationStackFilter::Application,
            allocation,
        ),
        complete: super::data::filtered_stack_with(
            &addresses,
            |address| index.lookup_address(address),
            AllocationStackFilter::All,
            allocation,
        ),
    })
}

pub(super) fn load_cached_stack<'a>(
    snapshot: &CapturedSnapshot,
    cached: &'a mut Option<(Option<StackId>, StackDetail)>,
    stack_id: Option<&StackId>,
    allocation: bool,
) -> Result<&'a StackDetail, String> {
    // #[gamma::skip(cond.always_true, tag = "equivalent", reason = "Reformatting the same immutable selected stack only replaces the cache with identical detail.")]
    if cached.as_ref().is_none_or(|(key, _)| key.as_ref() != stack_id) {
        *cached = Some((stack_id.cloned(), selected_frames(snapshot, stack_id, allocation)?));
    }
    Ok(&cached.as_ref().expect("a selected stack initializes its detail cache").1)
}

pub(super) fn first_call_site_location(
    snapshot: &CapturedSnapshot,
    call_site: &CallSite,
    filter: AllocationStackFilter,
    allocation: bool,
) -> String {
    if let Some(location) = call_site.location() {
        return location.to_string();
    }
    let Some(stack_id) = call_site.stack_id() else {
        return LOCATION_UNAVAILABLE.to_owned();
    };
    let Some(stack) = snapshot.model().capture().stack(&stack_id) else {
        return LOCATION_UNAVAILABLE.to_owned();
    };
    let Some(index) = snapshot.filter_index.as_ref() else {
        return "No application frames after filtering".into();
    };
    let addresses = stack.iter().map(|address| address.get()).collect::<Vec<_>>();
    super::data::first_filtered_frame_with(&addresses, |address| index.lookup_address(address), filter, allocation)
        // #[gamma::skip(literal.str_to_empty, literal.str_to_xyzzy, tag = "equivalent", reason = "Capture storage only interns nonempty stacks. The frame helper returns Some for any nonempty stack in either filter mode.")]
        .unwrap_or_else(|| "No application frames after filtering".into())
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
        .then_with(|| left.call_site.cmp(&right.call_site))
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
        format: |row| format_count(u64::try_from(row.hotspots).unwrap_or(u64::MAX)),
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
    if view.focus == PrimitiveFocus::Types {
        return model.families().len();
    }
    let Ok(mut queries) = snapshot.ui.primitives.lock() else {
        return 0;
    };
    let types = load_types(&mut queries.types, model, view);
    let Some(family_index) = types.selected(view.primitive_selected).map(|row| row.index) else {
        return 0;
    };
    let family = &model.families()[family_index];
    if view.focus == PrimitiveFocus::Operations {
        return family.operations().len();
    }
    load_operations(&mut queries.operations, family_index, family, view)
        .selected(view.operation_selected)
        // #[gamma::skip(literal.int_increment, tag = "unreachable", reason = "A retained primitive family always contains at least one operation, so selecting from its operation page cannot return None.")]
        .map_or(0, |row| row.hotspots)
}

pub(super) fn draw(
    frame: &mut ratatui::Frame<'_>,
    mouse: &MouseRows,
    areas: [Rect; 4],
    snapshot: Option<&CapturedSnapshot>,
    unavailable: Option<&str>,
    view: PrimitiveViewState,
) {
    // #[gamma::skip(cond.always_false, tag = "equivalent", reason = "When all rectangles are empty, continuing only renders no-op widgets into empty rectangles and produces the same frame and mouse state.")]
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

fn load_types<'a>(grid: &'a mut Grid<TypeRow>, model: &primitives::Model, view: PrimitiveViewState) -> Page<'a, TypeRow> {
    grid.load(
        // #[gamma::skip(literal.int_increment, tag = "equivalent", reason = "This constant is only an equality token for cache invalidation; replacing it with any other fixed value preserves every cache hit and miss.")]
        Source::single(0),
        // #[gamma::skip(expr.increment, tag = "equivalent", reason = "Adding one preserves the one-to-one mapping from visible sort modes to cache request identities.")]
        type_sort(view),
        view.type_descending,
        || {
            model
                .families()
                .iter()
                .enumerate()
                .map(|(index, family)| TypeRow {
                    index,
                    label: family_label(family.kind()),
                    events: family.summary().events(),
                    objects: family.summary().objects(),
                    contentions: family.summary().contentions(),
                })
                .collect()
        },
        |left, right| compare_types(left, right, view),
        view.primitive_selected,
    )
}

fn draw_types(
    frame: &mut ratatui::Frame<'_>,
    mouse: &MouseRows,
    area: Rect,
    types: &Page<'_, TypeRow>,
    snapshot: &CapturedSnapshot,
    view: PrimitiveViewState,
) {
    grid::draw(
        frame,
        mouse,
        area,
        types,
        Presentation {
            title: " Primitive Types ".into(),
            detail: None,
            context: format!(
                " · {} retained primitive · {} source accepted · {} overwritten",
                format_count(snapshot.model().primitives().summary().events()),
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
}

fn load_operations<'a>(
    grid: &'a mut Grid<OperationRow>,
    family_index: usize,
    family: &primitives::Family,
    view: PrimitiveViewState,
) -> Page<'a, OperationRow> {
    grid.load(
        // #[gamma::skip(expr.increment, tag = "equivalent", reason = "Adding one preserves the one-to-one mapping from family indexes to cache source identities.")]
        // #[gamma::skip(expr.decrement, tag = "unreachable", reason = "A usize family index always fits in u64 on every supported Rust target.")]
        Source::single(u64::try_from(family_index).unwrap_or(u64::MAX)),
        // #[gamma::skip(expr.decrement, expr.increment, tag = "equivalent", reason = "Adding or subtracting one preserves the one-to-one mapping from visible sort modes to cache request identities.")]
        operation_sort(view),
        view.descending,
        || {
            family
                .operations()
                .iter()
                .enumerate()
                .map(|(index, operation)| OperationRow {
                    index,
                    label: primitive_operation_label(operation.operation()),
                    events: operation.summary().events(),
                    objects: operation.summary().objects(),
                    threads: operation.summary().threads(),
                    hotspots: operation.hotspots().len(),
                    contention: operation.operation().is_contention(),
                })
                .collect()
        },
        |left, right| compare_operations(left, right, view),
        view.operation_selected,
    )
}

fn draw_operations(
    frame: &mut ratatui::Frame<'_>,
    mouse: &MouseRows,
    area: Rect,
    operations: &Page<'_, OperationRow>,
    view: PrimitiveViewState,
) {
    grid::draw(
        frame,
        mouse,
        area,
        operations,
        Presentation {
            title: " Operations ".into(),
            context: String::new(),
            detail: None,
            // #[gamma::skip(literal.str_to_empty, literal.str_to_xyzzy, tag = "unreachable", reason = "A retained primitive family is built from at least one retained operation, so this empty presentation cannot render.")]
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
    let model = snapshot.model().primitives();
    let types = load_types(&mut queries.types, model, view);
    draw_types(frame, mouse, areas[0], &types, snapshot, view);
    // #[gamma::skip(cond.always_false, literal.int_decrement, tag = "equivalent", reason = "When every dependent rectangle is empty, continuing only warms private row caches and renders no-op widgets without changing visible or interactive behavior; including the visible type rectangle only forces that equivalent continuation.")]
    if areas[1..].iter().all(|area| area.is_empty()) {
        return Ok(());
    }
    let Some(family_index) = types.selected(view.primitive_selected).map(|row| row.index) else {
        // #[gamma::skip(literal.int_decrement, tag = "equivalent", reason = "Reversing either areas[1..] or areas[0..] and zipping three titles selects the same final three rectangles.")]
        draw_dependents(frame, &areas[1..], "Select a primitive type to inspect its operations.");
        return Ok(());
    };
    let family = &model.families()[family_index];
    let operations = load_operations(&mut queries.operations, family_index, family, view);
    draw_operations(frame, mouse, areas[1], &operations, view);
    // #[gamma::skip(cond.always_false, literal.int_decrement, literal.int_to_zero, tag = "equivalent", reason = "When both dependent rectangles are empty, continuing only warms private row caches and renders no-op widgets; including earlier visible rectangles only forces that equivalent continuation.")]
    if areas[2..].iter().all(|area| area.is_empty()) {
        return Ok(());
    }
    let Some(operation_index) = operations.selected(view.operation_selected).map(|row| row.index) else {
        // #[gamma::skip(call.replace_with_default, stmt.delete_call, literal.int_decrement, literal.int_increment, literal.int_to_zero, literal.str_to_empty, literal.str_to_xyzzy, tag = "unreachable", reason = "A retained primitive family is built from at least one retained operation, so a selected family cannot produce an empty operation page.")]
        draw_dependents(frame, &areas[2..], "Select an operation to inspect its hotspots.");
        // #[gamma::skip(result.ok_to_err, tag = "unreachable", reason = "A retained primitive family is built from at least one retained operation, so a selected family cannot produce an empty operation page.")]
        return Ok(());
    };
    let operation = &family.operations()[operation_index];
    // #[gamma::skip(collection.reverse_array, tag = "equivalent", reason = "Source values are used only as an equality key, and reversing every key preserves exactly the same cache hits and misses.")]
    let source = Source::values([
        // #[gamma::skip(expr.decrement, tag = "unreachable", reason = "A usize family index always fits in u64 on every supported Rust target.")]
        u64::try_from(family_index).unwrap_or(u64::MAX),
        // #[gamma::skip(expr.decrement, tag = "unreachable", reason = "A usize operation index always fits in u64 on every supported Rust target.")]
        u64::try_from(operation_index).unwrap_or(u64::MAX),
        // #[gamma::skip(relational.eq_to_ne, tag = "equivalent", reason = "Negating this Boolean preserves the one-to-one mapping from stack filters to cache source identities.")]
        u64::from(view.stack_filter == AllocationStackFilter::Application),
        // #[gamma::skip(literal.int_increment, tag = "equivalent", reason = "This constant is only an equality token for cache invalidation; replacing it with any other fixed value preserves every cache hit and miss.")]
        0,
    ]);
    let Queries { hotspots, detail, .. } = &mut *queries;
    let hotspots = hotspots.load(
        source,
        // #[gamma::skip(expr.increment, relational.eq_to_ne, tag = "equivalent", reason = "Both mutations preserve a one-to-one mapping from hotspot sort modes to cache request identities.")]
        usize::from(view.hotspot_sort == PrimitiveHotspotSort::Location),
        view.hotspot_descending,
        || {
            operation
                .hotspots()
                .iter()
                .map(|hotspot| {
                    let call_site = hotspot.call_site().clone();
                    let location = first_call_site_location(snapshot, &call_site, view.stack_filter, false);
                    HotspotRow {
                        call_site,
                        events: hotspot.events(),
                        location,
                    }
                })
                .collect()
        },
        |left, right| compare_hotspots(left, right, view),
        view.hotspot_selected,
    );
    let columns = hotspot_columns(areas[2].width);
    grid::draw_formatted(
        frame,
        mouse,
        areas[2],
        &hotspots,
        Presentation {
            title: " Hotspots ".into(),
            context: String::new(),
            detail: None,
            // #[gamma::skip(literal.str_to_empty, literal.str_to_xyzzy, tag = "unreachable", reason = "A retained operation is built from at least one event and therefore always has at least one hotspot group.")]
            empty: "No hotspots match this operation.",
            columns: &columns,
            sort: usize::from(view.hotspot_sort == PrimitiveHotspotSort::Location),
            descending: view.hotspot_descending,
            selected: view.hotspot_selected,
            focused: view.focus == PrimitiveFocus::Hotspots,
            target: ListTarget::PrimitiveHotspots,
            style: |_, _| Style::default(),
        },
        |row, index, width| {
            // #[gamma::skip(logical.and_remove_left, tag = "equivalent", reason = "Column 0 formats event counts that never exceed its 12-cell width, so tail-truncating column 0 returns the same string.")]
            if index == 1 && row.call_site.location().is_some() {
                format_location_tail(&row.location, usize::from(width))
            } else {
                (columns[index].format)(row)
            }
        },
    );
    // #[gamma::skip(cond.always_true, tag = "equivalent", reason = "Drawing a stack into an empty rectangle is a visual no-op; eagerly filling its private detail cache does not change later output.")]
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

pub(super) fn draw_stack_trace(
    frame: &mut ratatui::Frame<'_>,
    area: Rect,
    title: String,
    location: Option<&seismograph::Location>,
    frames: &[String],
    empty_message: &str,
    scroll: usize,
) {
    let mut all_lines = vec![Line::from(format!("Location: {}", format_location(location)))];
    if frames.is_empty() {
        all_lines.push(Line::from(empty_message));
    } else {
        all_lines.extend(
            frames
                .iter()
                .enumerate()
                .map(|(index, frame)| Line::from(format!("{index:>3}  {frame}"))),
        );
    }
    // #[gamma::skip(literal.int_decrement, tag = "equivalent", reason = "The bordered paragraph clips any extra selected row to the same inner height.")]
    let visible = usize::from(area.height.saturating_sub(2));
    let scroll = scroll.min(all_lines.len().saturating_sub(visible));
    let lines: Vec<_> = all_lines.into_iter().skip(scroll).take(visible).collect();
    frame.render_widget(
        Paragraph::new(lines).block(Block::default().title(title).borders(Borders::ALL)),
        area,
    );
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
    let stack = load_cached_stack(snapshot, cached, hotspot.call_site.stack_id().as_ref(), false)?.frames(view.stack_filter);
    draw_stack_trace(
        frame,
        area,
        format!(" Stack Trace · {} · {} ", view.stack_filter.label(), hotspot.location),
        hotspot.call_site.location(),
        stack,
        "Backtraces were not captured for this hotspot.",
        view.stack_scroll,
    );
    Ok(())
}

#[cfg(test)]
#[path = "primitive_ui_tests.rs"]
mod tests;
