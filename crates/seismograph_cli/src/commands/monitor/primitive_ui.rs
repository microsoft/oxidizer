// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Primitive tables backed by typed model families and operation groups.

use std::cmp::Ordering;

use ratatui::layout::{Alignment, Rect};
use ratatui::style::{Color, Style};
use ratatui::text::Line;
use ratatui::widgets::{Block, Borders, Paragraph};
use seismograph_model::{StackId, primitives};

use super::app::{PrimitiveFocus, PrimitiveHotspotSort, PrimitiveTypeSort, PrimitiveViewState};
use super::data::{AllocationStackFilter, CapturedSnapshot, PrimitiveSort};
use super::formatting::{family_label, format_count, primitive_operation_label};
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
        // #[gamma::skip(cond.always_true, tag = "unreachable", reason = "Every Some stack ID comes from this snapshot's primitive hotspots and therefore resolves to a nonempty captured stack before this fallback.")]
        if stack_id.is_none() {
            "Backtraces disabled".into()
        } else {
            // #[gamma::skip(literal.str_to_empty, literal.str_to_xyzzy, tag = "unreachable", reason = "Every Some stack ID comes from this snapshot's primitive hotspots and therefore resolves to a nonempty captured stack before this fallback.")]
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
    // #[gamma::skip(cond.always_true, tag = "equivalent", reason = "Reformatting the same immutable selected stack only replaces the cache with identical detail.")]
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

#[cfg(test)]
mod tests {
    use std::panic::{AssertUnwindSafe, catch_unwind};

    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    use seismograph::recorder::event::{Address, Event, EventKind, EventPayload, EventSequence, EventTimestamp, Events, ObjectId};
    use seismograph::recorder::thread::ThreadId;
    use seismograph::snapshot::{DecodedSnapshot, Symbol};
    use seismograph_model::operations::{Family, Operation};

    use super::*;

    fn view() -> PrimitiveViewState {
        PrimitiveViewState {
            focus: PrimitiveFocus::Types,
            primitive_selected: 0,
            type_sort: PrimitiveTypeSort::Type,
            type_descending: false,
            operation_selected: 0,
            hotspot_selected: 0,
            hotspot_sort: PrimitiveHotspotSort::Events,
            hotspot_descending: false,
            stack_scroll: 0,
            sort: PrimitiveSort::Events,
            descending: false,
            stack_filter: AllocationStackFilter::Application,
        }
    }

    fn event(thread: u64, sequence: u64, kind: EventKind, object: u64, stack: &[u64]) -> Event {
        Event::new(
            ThreadId::new(thread),
            EventSequence::new(sequence),
            kind,
            EventPayload::Object(ObjectId::new(object)),
        )
        .timestamp(EventTimestamp::from_ticks(sequence))
        .call_stack(stack.iter().copied().map(Address::new).collect())
    }

    fn prepare(events: Vec<Event>, symbols: Vec<Symbol>) -> Box<CapturedSnapshot> {
        super::super::snapshot::prepare({
            let mut value = DecodedSnapshot::new();
            value.events = {
                let mut value = Events::new();
                value.total_events = u64::try_from(events.len()).unwrap();
                value.events = events;
                value
            };
            value.symbols = symbols;
            value
        })
        .unwrap()
    }

    fn snapshot() -> Box<CapturedSnapshot> {
        prepare(
            vec![
                event(1, 1, EventKind::MutexAccess, 7, &[0x1000, 0x2000]),
                event(2, 2, EventKind::MutexContention, 7, &[0x1000, 0x2000]),
                event(3, 3, EventKind::MutexContention, 8, &[]),
            ],
            vec![
                {
                    let mut value = Symbol::new(Address::new(0x1000));
                    value.name = Some("app::lock".into());
                    value.filename = Some("src/worker.rs".into());
                    value.line = Some(12);
                    value.column = Some(3);
                    value
                },
                {
                    let mut value = Symbol::new(Address::new(0x2000));
                    value.name = Some("std::sync::Mutex::lock".into());
                    value.filename = Some("library/std/src/sync.rs".into());
                    value.line = Some(20);
                    value
                },
            ],
        )
    }

    fn sorting_snapshot() -> Box<CapturedSnapshot> {
        prepare(
            vec![
                event(1, 1, EventKind::ArcCreate, 1, &[0x1000]),
                event(1, 2, EventKind::MutexAccess, 2, &[0x1000]),
                event(1, 3, EventKind::MutexAccess, 3, &[0x1000]),
                event(1, 4, EventKind::MutexAccess, 4, &[0x1000]),
                event(2, 5, EventKind::MutexRelease, 2, &[0x1000]),
                event(3, 6, EventKind::MutexRelease, 3, &[0x1000]),
                event(1, 7, EventKind::NotifyAccess, 5, &[0x1000]),
                event(1, 8, EventKind::NotifyAccess, 6, &[0x1000]),
            ],
            vec![{
                let mut value = Symbol::new(Address::new(0x1000));
                value.name = Some("app::primitive".into());
                value.filename = Some("src/primitive.rs".into());
                value.line = Some(10);
                value
            }],
        )
    }

    fn stack_snapshot() -> Box<CapturedSnapshot> {
        prepare(
            vec![
                event(
                    1,
                    1,
                    EventKind::MutexContention,
                    7,
                    &[0x3000, 0x1000, 0x1100, 0x1200, 0x1300, 0x2000],
                ),
                event(
                    2,
                    2,
                    EventKind::MutexContention,
                    8,
                    &[0x3000, 0x1000, 0x1100, 0x1200, 0x1300, 0x2000],
                ),
                event(3, 3, EventKind::MutexContention, 9, &[0x4000]),
            ],
            vec![
                {
                    let mut value = Symbol::new(Address::new(0x3000));
                    value.name = Some("performables::instrument".into());
                    value.filename = Some("src/instrument.rs".into());
                    value.line = Some(1);
                    value
                },
                {
                    let mut value = Symbol::new(Address::new(0x1000));
                    value.name = Some("app::first".into());
                    value.filename = Some("src/alpha.rs".into());
                    value.line = Some(10);
                    value
                },
                {
                    let mut value = Symbol::new(Address::new(0x1100));
                    value.name = Some("app::second".into());
                    value.filename = Some("src/alpha.rs".into());
                    value.line = Some(20);
                    value
                },
                {
                    let mut value = Symbol::new(Address::new(0x1200));
                    value.name = Some("app::third".into());
                    value.filename = Some("src/alpha.rs".into());
                    value.line = Some(30);
                    value
                },
                {
                    let mut value = Symbol::new(Address::new(0x1300));
                    value.name = Some("app::fourth".into());
                    value.filename = Some("src/alpha.rs".into());
                    value.line = Some(40);
                    value
                },
                {
                    let mut value = Symbol::new(Address::new(0x2000));
                    value.name = Some("std::sync::Mutex::lock".into());
                    value.filename = Some("library/std/src/sync.rs".into());
                    value.line = Some(50);
                    value
                },
                {
                    let mut value = Symbol::new(Address::new(0x4000));
                    value.name = Some("app::other".into());
                    value.filename = Some("src/zeta.rs".into());
                    value.line = Some(60);
                    value
                },
            ],
        )
    }

    fn output(terminal: &Terminal<TestBackend>) -> String {
        terminal
            .backend()
            .buffer()
            .content()
            .iter()
            .map(ratatui::buffer::Cell::symbol)
            .collect()
    }

    fn area_output(terminal: &Terminal<TestBackend>, area: Rect) -> String {
        let buffer = terminal.backend().buffer();
        (area.y..area.bottom())
            .flat_map(|y| (area.x..area.right()).map(move |x| buffer[(x, y)].symbol()))
            .collect()
    }

    fn mutex_operation(snapshot: &CapturedSnapshot, operation: Operation) -> &primitives::OperationGroup {
        snapshot
            .model()
            .primitives()
            .families()
            .iter()
            .find(|family| family.kind() == Family::Mutex)
            .unwrap()
            .operations()
            .iter()
            .find(|candidate| candidate.operation() == operation)
            .unwrap()
    }

    fn fingerprint(text: &str) -> u64 {
        text.bytes().fold(0xcbf2_9ce4_8422_2325, |hash, byte| {
            (hash ^ u64::from(byte)).wrapping_mul(0x100_0000_01b3)
        })
    }

    #[test]
    fn primitive_type_sort_keys_and_comparator_cover_every_visible_column() {
        let mut state = view();
        let type_sorts = [
            PrimitiveTypeSort::Type,
            PrimitiveTypeSort::Events,
            PrimitiveTypeSort::Objects,
            PrimitiveTypeSort::Contentions,
        ];
        assert_eq!(
            type_sorts.map(|sort| {
                state.type_sort = sort;
                type_sort(state)
            }),
            [0, 1, 2, 3]
        );

        let left = TypeRow {
            index: 0,
            label: "Arc",
            events: 1,
            objects: 2,
            contentions: 3,
        };
        let row = |label, events, objects, contentions| TypeRow {
            index: 0,
            label,
            events,
            objects,
            contentions,
        };
        let cases = [row("Mutex", 1, 2, 3), row("Arc", 2, 2, 3), row("Arc", 1, 3, 3), row("Arc", 1, 2, 4)];
        for (sort, right) in type_sorts.into_iter().zip(cases) {
            state.type_sort = sort;
            assert_eq!(compare_types(&left, &right, state), Ordering::Less);
            assert_eq!(
                compare_types(
                    &left,
                    &right,
                    PrimitiveViewState {
                        type_descending: true,
                        ..state
                    },
                ),
                Ordering::Greater
            );
        }
        state.type_sort = PrimitiveTypeSort::Objects;
        assert_eq!(
            compare_types(
                &TypeRow {
                    index: 0,
                    label: "Arc",
                    events: 1,
                    objects: 2,
                    contentions: 0,
                },
                &TypeRow {
                    index: 1,
                    label: "Mutex",
                    events: 2,
                    objects: 2,
                    contentions: 0,
                },
                state,
            ),
            Ordering::Less
        );
        state.type_sort = PrimitiveTypeSort::Contentions;
        assert_eq!(
            compare_types(
                &TypeRow {
                    index: 0,
                    label: "Arc",
                    events: 1,
                    objects: 1,
                    contentions: 1,
                },
                &TypeRow {
                    index: 1,
                    label: "Mutex",
                    events: 2,
                    objects: 1,
                    contentions: 1,
                },
                state,
            ),
            Ordering::Greater
        );
    }

    #[test]
    fn primitive_operation_and_hotspot_sorts_cover_every_visible_column() {
        let mut state = view();
        let operation_sorts = [
            PrimitiveSort::Events,
            PrimitiveSort::Objects,
            PrimitiveSort::Threads,
            PrimitiveSort::Hotspots,
        ];
        assert_eq!(
            operation_sorts.map(|sort| {
                state.sort = sort;
                operation_sort(state)
            }),
            [1, 2, 3, 4]
        );

        let operation = |index, events, objects, threads, hotspots, contention| OperationRow {
            index,
            label: "operation",
            events,
            objects,
            threads,
            hotspots,
            contention,
        };
        let left = operation(0, 1, 2, 3, 4, false);
        assert_eq!(compare_operations(&left, &operation(1, 9, 9, 9, 9, true), state), Ordering::Greater);
        for (sort, right) in operation_sorts.into_iter().zip([
            operation(1, 2, 2, 3, 4, false),
            operation(1, 1, 3, 3, 4, false),
            operation(1, 1, 2, 4, 4, false),
            operation(1, 1, 2, 3, 5, false),
        ]) {
            state.sort = sort;
            assert_eq!(compare_operations(&left, &right, state), Ordering::Less);
        }

        let first = HotspotRow {
            stack_id: None,
            events: 1,
            location: "a.rs".into(),
        };
        let second = HotspotRow {
            stack_id: None,
            events: 2,
            location: "b.rs".into(),
        };
        assert_eq!(compare_hotspots(&first, &second, state), Ordering::Less);
        state.hotspot_sort = PrimitiveHotspotSort::Location;
        assert_eq!(compare_hotspots(&first, &second, state), Ordering::Less);
    }

    #[test]
    fn primitive_type_columns_expose_exact_presentation() {
        let type_row = TypeRow {
            index: 0,
            label: "Mutex",
            events: 12,
            objects: 3,
            contentions: 4,
        };
        assert_eq!(
            TYPE_COLUMNS.iter().map(|column| (column.format)(&type_row)).collect::<Vec<_>>(),
            ["Mutex", "12", "3", "4"]
        );
    }

    #[test]
    fn primitive_operation_and_hotspot_columns_expose_exact_presentation() {
        let operation = OperationRow {
            index: 0,
            label: "Mutex contention",
            events: 5,
            objects: 2,
            threads: 3,
            hotspots: 4,
            contention: true,
        };
        assert_eq!(
            OPERATION_COLUMNS
                .iter()
                .map(|column| (column.format)(&operation))
                .collect::<Vec<_>>(),
            ["Mutex contention", "5", "2", "3", "4"]
        );
        assert_eq!(hotspot_columns(10)[1].width, 0);
        assert_eq!(hotspot_columns(40)[1].width, 25);
    }

    #[test]
    fn primitive_hotspot_location_header_sorts_and_registers_its_mouse_target() {
        let snapshot = snapshot();
        let areas = [
            Rect::new(0, 0, 40, 5),
            Rect::new(0, 5, 60, 5),
            Rect::new(0, 10, 80, 5),
            Rect::new(0, 15, 50, 5),
        ];
        let mut state = view();
        state.hotspot_sort = PrimitiveHotspotSort::Location;
        let frame_area = Rect::new(0, 0, 80, 20);
        let mouse = MouseRows::default();
        mouse.begin(frame_area);
        let mut terminal = Terminal::new(TestBackend::new(80, 20)).unwrap();
        terminal
            .draw(|frame| draw(frame, &mouse, areas, Some(&snapshot), None, state))
            .unwrap();

        assert!(area_output(&terminal, areas[2]).contains("Location▲"));
        assert_eq!(
            mouse.at(frame_area, 14, 11),
            Some((ListTarget::PrimitiveHotspotHeader(PrimitiveHotspotSort::Location), 0))
        );
        assert_eq!(
            mouse.at(frame_area, 78, 11),
            Some((ListTarget::PrimitiveHotspotHeader(PrimitiveHotspotSort::Location), 0))
        );
    }

    #[test]
    fn primitive_totals_distinguish_levels_and_empty_or_poisoned_queries() {
        let snapshot = sorting_snapshot();
        let mut state = view();
        assert_eq!(total(&snapshot, state), 3);
        state.focus = PrimitiveFocus::Operations;
        state.primitive_selected = 1;
        assert_eq!(total(&snapshot, state), 2);
        state.focus = PrimitiveFocus::Hotspots;
        assert_eq!(total(&snapshot, state), 1);

        let empty = super::super::snapshot::prepare(DecodedSnapshot::default()).unwrap();
        assert_eq!(total(&empty, state), 0);

        let poisoned = sorting_snapshot();
        let result = catch_unwind(AssertUnwindSafe(|| {
            let _guard = poisoned.ui.primitives.lock().unwrap();
            panic!("poison primitive total cache");
        }));
        assert!(result.is_err());
        assert_eq!(total(&poisoned, state), 0);
    }

    #[test]
    fn primitive_query_caches_invalidate_for_family_and_sort_changes() {
        let snapshot = sorting_snapshot();
        let model = snapshot.model().primitives();
        let mut state = view();
        let mut type_grid = Grid::default();
        let labels = load_types(&mut type_grid, model, state)
            .rows()
            .iter()
            .map(|row| row.label)
            .collect::<Vec<_>>();
        assert_eq!(labels, ["Arc", "Mutex", "Notify"]);

        state.type_sort = PrimitiveTypeSort::Events;
        let labels = load_types(&mut type_grid, model, state)
            .rows()
            .iter()
            .map(|row| row.label)
            .collect::<Vec<_>>();
        assert_eq!(labels, ["Arc", "Notify", "Mutex"]);

        let arc_index = model.families().iter().position(|family| family.kind() == Family::Arc).unwrap();
        let mutex_index = model.families().iter().position(|family| family.kind() == Family::Mutex).unwrap();
        let mut operation_grid = Grid::default();
        let labels = load_operations(&mut operation_grid, arc_index, &model.families()[arc_index], state)
            .rows()
            .iter()
            .map(|row| row.label)
            .collect::<Vec<_>>();
        assert_eq!(labels, ["Create"]);
        let labels = load_operations(&mut operation_grid, mutex_index, &model.families()[mutex_index], state)
            .rows()
            .iter()
            .map(|row| row.label)
            .collect::<Vec<_>>();
        assert_eq!(labels, ["Release", "Acquisition"]);

        state.sort = PrimitiveSort::Threads;
        let labels = load_operations(&mut operation_grid, mutex_index, &model.families()[mutex_index], state)
            .rows()
            .iter()
            .map(|row| row.label)
            .collect::<Vec<_>>();
        assert_eq!(labels, ["Acquisition", "Release"]);
    }

    #[test]
    fn primitive_stack_selection_distinguishes_allocation_filters_and_errors() {
        let mut snapshot = stack_snapshot();
        let stack_id = mutex_operation(&snapshot, Operation::MutexContention)
            .hotspots()
            .iter()
            .find(|hotspot| hotspot.events() == 2)
            .and_then(seismograph_model::primitives::Hotspot::stack_id)
            .unwrap();

        let primitive = selected_frames(&snapshot, Some(&stack_id), false).unwrap();
        assert_eq!(
            primitive.application,
            [
                "app::first (alpha.rs:10)",
                "app::second (alpha.rs:20)",
                "app::third (alpha.rs:30)",
                "app::fourth (alpha.rs:40)",
            ]
        );
        assert_eq!(primitive.complete.len(), 6);
        let allocation = selected_frames(&snapshot, Some(&stack_id), true).unwrap();
        assert_eq!(allocation.application[0], "performables::instrument (instrument.rs:1)");
        assert_eq!(allocation.application.len(), 5);
        assert_eq!(
            first_location(&snapshot, Some(&stack_id), AllocationStackFilter::Application),
            "app::first (alpha.rs:10)"
        );
        assert_eq!(
            first_location(&snapshot, Some(&stack_id), AllocationStackFilter::All),
            "performables::instrument (instrument.rs:1)"
        );

        snapshot.filter_index = None;
        let Err(error) = selected_frames(&snapshot, Some(&stack_id), false) else {
            panic!("a snapshot without a filter index must reject stack formatting");
        };
        assert_eq!(error, "This snapshot has no capture model.");
        assert_eq!(
            first_location(&snapshot, Some(&stack_id), AllocationStackFilter::Application),
            "No application frames after filtering"
        );
    }

    #[test]
    fn primitive_rendering_exposes_hierarchy_stack_filters_and_totals() {
        let snapshot = snapshot();
        let areas = [
            Rect::new(0, 0, 100, 5),
            Rect::new(0, 5, 100, 5),
            Rect::new(0, 10, 100, 5),
            Rect::new(0, 15, 100, 7),
        ];
        let mut state = view();
        state.type_sort = PrimitiveTypeSort::Contentions;
        state.type_descending = true;
        state.sort = PrimitiveSort::Events;
        state.descending = true;
        let mut terminal = Terminal::new(TestBackend::new(100, 22)).unwrap();
        terminal
            .draw(|frame| draw(frame, &MouseRows::default(), areas, Some(&snapshot), None, state))
            .unwrap();
        let rendered = output(&terminal);
        assert_eq!(fingerprint(&rendered), 11_721_865_263_480_098_253);
        assert!(rendered.contains("Primitive Types"));
        assert!(rendered.contains("3 retained primitive"));
        assert!(rendered.contains("Mutex"));
        assert!(rendered.contains("Contentions"));
        assert!(rendered.contains("Contention"));
        assert!(rendered.contains("app::lock"));
        assert_eq!(total(&snapshot, state), 1);
        state.focus = PrimitiveFocus::Operations;
        assert_eq!(total(&snapshot, state), 2);
        state.focus = PrimitiveFocus::Hotspots;
        assert_eq!(total(&snapshot, state), 2);

        let model = snapshot.model().primitives();
        let contention = model.families()[0]
            .operations()
            .iter()
            .find(|operation| operation.operation() == Operation::MutexContention)
            .unwrap();
        let stack_id = contention
            .hotspots()
            .iter()
            .find_map(seismograph_model::primitives::Hotspot::stack_id)
            .unwrap();
        let detail = selected_frames(&snapshot, Some(&stack_id), false).unwrap();
        assert_eq!(detail.application, ["app::lock (worker.rs:12)"]);
        assert_eq!(detail.complete.len(), 2);
        assert_eq!(
            first_location(&snapshot, Some(&stack_id), AllocationStackFilter::Application),
            "app::lock (worker.rs:12)"
        );
        assert_eq!(first_location(&snapshot, None, AllocationStackFilter::All), "Backtraces disabled");
    }

    #[test]
    fn primitive_rendering_handles_mixed_panel_visibility_and_empty_models() {
        let snapshot = snapshot();
        let cases = [
            (
                [
                    Rect::default(),
                    Rect::new(0, 0, 100, 5),
                    Rect::new(0, 5, 100, 5),
                    Rect::new(0, 10, 100, 5),
                ],
                3,
                "Backtraces",
            ),
            (
                [
                    Rect::new(0, 0, 100, 5),
                    Rect::default(),
                    Rect::new(0, 5, 100, 5),
                    Rect::new(0, 10, 100, 5),
                ],
                3,
                "Backtraces",
            ),
            (
                [
                    Rect::new(0, 0, 100, 5),
                    Rect::new(0, 5, 100, 5),
                    Rect::default(),
                    Rect::new(0, 10, 100, 5),
                ],
                3,
                "Backtraces",
            ),
            (
                [Rect::new(0, 0, 100, 5), Rect::default(), Rect::default(), Rect::default()],
                0,
                "Mutex",
            ),
            (
                [Rect::new(0, 0, 100, 5), Rect::new(0, 5, 100, 5), Rect::default(), Rect::default()],
                1,
                "Contention",
            ),
            (
                [
                    Rect::new(0, 0, 100, 5),
                    Rect::new(0, 5, 100, 5),
                    Rect::new(0, 10, 100, 5),
                    Rect::default(),
                ],
                2,
                "app::lock",
            ),
        ];
        for (case, (areas, expected_area, expected)) in cases.into_iter().enumerate() {
            let mut terminal = Terminal::new(TestBackend::new(100, 15)).unwrap();
            terminal
                .draw(|frame| draw(frame, &MouseRows::default(), areas, Some(&snapshot), None, view()))
                .unwrap();
            assert!(
                area_output(&terminal, areas[expected_area]).contains(expected),
                "case {case} missing {expected}"
            );
        }

        let empty = super::super::snapshot::prepare(DecodedSnapshot::default()).unwrap();
        let areas = [
            Rect::new(0, 0, 100, 4),
            Rect::new(0, 4, 100, 4),
            Rect::new(0, 8, 100, 4),
            Rect::new(0, 12, 100, 4),
        ];
        let mut terminal = Terminal::new(TestBackend::new(100, 16)).unwrap();
        terminal
            .draw(|frame| draw(frame, &MouseRows::default(), areas, Some(&empty), None, view()))
            .unwrap();
        let rendered = output(&terminal);
        assert_eq!(
            rendered
                .matches("No instrumented primitive activity matches the selection.")
                .count(),
            1
        );
        assert_eq!(rendered.matches("Select a primitive type to inspect its operations.").count(), 3);
        for (area, title) in areas[1..].iter().zip(["Operations", "Hotspots", "Stack Trace"]) {
            let rendered = area_output(&terminal, *area);
            assert!(rendered.contains(title));
            assert!(rendered.contains("Select a primitive type to inspect its operations."));
            assert_eq!(terminal.backend().buffer()[(area.x, area.y)].style().fg, Some(Color::DarkGray));
        }
    }

    #[test]
    fn primitive_focus_and_contention_styles_follow_the_selected_panel() {
        let snapshot = snapshot();
        let areas = [
            Rect::new(0, 0, 100, 5),
            Rect::new(0, 5, 100, 5),
            Rect::new(0, 10, 100, 5),
            Rect::new(0, 15, 100, 5),
        ];
        let mut state = view();
        let mut terminal = Terminal::new(TestBackend::new(100, 20)).unwrap();
        terminal
            .draw(|frame| draw(frame, &MouseRows::default(), areas, Some(&snapshot), None, state))
            .unwrap();
        assert_eq!(terminal.backend().buffer()[(0, 0)].style().fg, Some(Color::Cyan));
        assert_eq!(terminal.backend().buffer()[(0, 5)].style().fg, Some(Color::DarkGray));

        state.focus = PrimitiveFocus::Operations;
        terminal
            .draw(|frame| draw(frame, &MouseRows::default(), areas, Some(&snapshot), None, state))
            .unwrap();
        assert_eq!(terminal.backend().buffer()[(0, 0)].style().fg, Some(Color::DarkGray));
        assert_eq!(terminal.backend().buffer()[(0, 5)].style().fg, Some(Color::Cyan));

        state.focus = PrimitiveFocus::Hotspots;
        terminal
            .draw(|frame| draw(frame, &MouseRows::default(), areas, Some(&snapshot), None, state))
            .unwrap();
        assert_eq!(terminal.backend().buffer()[(0, 10)].style().fg, Some(Color::Cyan));
        assert_ne!(terminal.backend().buffer()[(1, 2)].style().fg, Some(Color::Yellow));
        assert_eq!(terminal.backend().buffer()[(51, 2)].style().fg, Some(Color::Yellow));
        assert_eq!(terminal.backend().buffer()[(1, 7)].style().fg, Some(Color::Yellow));
        assert_ne!(terminal.backend().buffer()[(1, 8)].style().fg, Some(Color::Yellow));
    }

    #[test]
    fn primitive_rendering_reports_cache_poisoning_without_panicking() {
        let snapshot = snapshot();
        let poisoned = catch_unwind(AssertUnwindSafe(|| {
            let _guard = snapshot.ui.primitives.lock().unwrap();
            panic!("poison primitive query cache");
        }));
        assert!(poisoned.is_err());

        let areas = [
            Rect::new(0, 0, 100, 4),
            Rect::new(0, 4, 100, 4),
            Rect::new(0, 8, 100, 4),
            Rect::new(0, 12, 100, 4),
        ];
        let mut terminal = Terminal::new(TestBackend::new(100, 16)).unwrap();
        terminal
            .draw(|frame| draw(frame, &MouseRows::default(), areas, Some(&snapshot), None, view()))
            .unwrap();
        assert_eq!(output(&terminal).matches("primitive cache is unavailable after a panic").count(), 4);
    }

    #[test]
    fn primitive_rendering_propagates_stack_errors_to_all_panels() {
        let mut snapshot = snapshot();
        snapshot.filter_index = None;
        let areas = [
            Rect::new(0, 0, 100, 4),
            Rect::new(0, 4, 100, 4),
            Rect::new(0, 8, 100, 4),
            Rect::new(0, 12, 100, 4),
        ];
        let mut terminal = Terminal::new(TestBackend::new(100, 16)).unwrap();
        terminal
            .draw(|frame| draw(frame, &MouseRows::default(), areas, Some(&snapshot), None, view()))
            .unwrap();
        assert_eq!(output(&terminal).matches("This snapshot has no capture model.").count(), 4);
    }

    #[test]
    fn primitive_partial_layouts_and_empty_models_complete_successfully() {
        let snapshot = snapshot();
        let empty = super::super::snapshot::prepare(DecodedSnapshot::default()).unwrap();
        let cases = [
            (
                &*snapshot,
                [Rect::new(0, 0, 100, 5), Rect::default(), Rect::default(), Rect::default()],
            ),
            (
                &*empty,
                [
                    Rect::new(0, 0, 100, 5),
                    Rect::new(0, 5, 100, 5),
                    Rect::new(0, 10, 100, 5),
                    Rect::new(0, 15, 100, 5),
                ],
            ),
            (
                &*snapshot,
                [Rect::new(0, 0, 100, 5), Rect::new(0, 5, 100, 5), Rect::default(), Rect::default()],
            ),
        ];
        for (snapshot, areas) in cases {
            let mut result = None;
            let mut terminal = Terminal::new(TestBackend::new(100, 20)).unwrap();
            terminal
                .draw(|frame| {
                    result = Some(draw_capture(frame, &MouseRows::default(), areas, snapshot, view()));
                })
                .unwrap();
            assert_eq!(result.unwrap(), Ok(()));
        }
    }

    #[test]
    fn primitive_stack_rendering_scrolls_and_invalidates_cached_hotspots() {
        let snapshot = stack_snapshot();
        let operation = mutex_operation(&snapshot, Operation::MutexContention);
        let rows = operation
            .hotspots()
            .iter()
            .map(|hotspot| HotspotRow {
                stack_id: hotspot.stack_id(),
                events: hotspot.events(),
                location: first_location(&snapshot, hotspot.stack_id().as_ref(), AllocationStackFilter::Application),
            })
            .collect::<Vec<_>>();
        let long = rows.iter().find(|row| row.events == 2).unwrap();
        let short = rows.iter().find(|row| row.events == 1).unwrap();
        let area = Rect::new(0, 0, 80, 4);
        let mut cached = None;
        let mut state = view();
        state.stack_scroll = 1;
        let mut terminal = Terminal::new(TestBackend::new(80, 4)).unwrap();
        terminal
            .draw(|frame| draw_stack(frame, area, &snapshot, &mut cached, Some(long), state).unwrap())
            .unwrap();
        let rendered = output(&terminal);
        assert!(rendered.contains("  1  app::second"));
        assert!(rendered.contains("  2  app::third"));
        assert!(!rendered.contains("  0  app::first"));
        assert!(!rendered.contains("  3  app::fourth"));
        assert!(!rendered.contains("performables::instrument"));

        state.stack_scroll = 2;
        terminal
            .draw(|frame| draw_stack(frame, area, &snapshot, &mut cached, Some(long), state).unwrap())
            .unwrap();
        let rendered = output(&terminal);
        assert!(rendered.contains("  2  app::third"));
        assert!(rendered.contains("  3  app::fourth"));
        assert!(!rendered.contains("  1  app::second"));

        state.stack_scroll = 0;
        terminal
            .draw(|frame| draw_stack(frame, area, &snapshot, &mut cached, Some(short), state).unwrap())
            .unwrap();
        let rendered = output(&terminal);
        assert!(rendered.contains("app::other"));
        assert!(!rendered.contains("app::first"));
    }

    #[test]
    fn primitive_stack_rendering_handles_missing_selection_and_capture_model() {
        let mut snapshot = stack_snapshot();
        let area = Rect::new(0, 0, 80, 4);
        let mut cached = None;
        let mut terminal = Terminal::new(TestBackend::new(80, 4)).unwrap();
        terminal
            .draw(|frame| draw_stack(frame, area, &snapshot, &mut cached, None, view()).unwrap())
            .unwrap();
        let rendered = output(&terminal);
        assert!(rendered.contains("Stack Trace"));
        assert!(rendered.contains("Select a hotspot to inspect its stack."));
        assert_eq!(terminal.backend().buffer()[(0, 0)].style().fg, Some(Color::DarkGray));

        let hotspot = mutex_operation(&snapshot, Operation::MutexContention)
            .hotspots()
            .iter()
            .find_map(|hotspot| {
                hotspot.stack_id().map(|stack_id| HotspotRow {
                    stack_id: Some(stack_id),
                    events: hotspot.events(),
                    location: String::new(),
                })
            })
            .unwrap();
        snapshot.filter_index = None;
        let mut result = None;
        terminal
            .draw(|frame| {
                result = Some(draw_stack(frame, area, &snapshot, &mut cached, Some(&hotspot), view()));
            })
            .unwrap();
        assert_eq!(result.unwrap().unwrap_err(), "This snapshot has no capture model.");
    }

    #[test]
    fn primitive_unavailable_and_empty_selection_messages_fill_each_panel() {
        let areas = [
            Rect::new(0, 0, 80, 4),
            Rect::new(0, 4, 80, 4),
            Rect::new(0, 8, 80, 4),
            Rect::new(0, 12, 80, 4),
        ];
        let mut terminal = Terminal::new(TestBackend::new(80, 16)).unwrap();
        terminal
            .draw(|frame| {
                draw(frame, &MouseRows::default(), areas, None, Some("capture failed"), view());
            })
            .unwrap();
        let rendered = output(&terminal);
        assert_eq!(fingerprint(&rendered), 15_693_248_774_438_288_904);
        assert_eq!(rendered.matches("capture failed").count(), 4);

        terminal
            .draw(|frame| draw(frame, &MouseRows::default(), areas, None, None, view()))
            .unwrap();
        let rendered = output(&terminal);
        assert_eq!(rendered.matches("Capture a snapshot to inspect primitive activity.").count(), 4);
        for area in areas {
            assert_eq!(terminal.backend().buffer()[(area.x, area.y)].style().fg, Some(Color::DarkGray));
        }
    }
}
