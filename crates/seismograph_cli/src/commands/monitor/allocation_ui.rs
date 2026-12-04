// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Recorded allocation tables backed by the pure capture model.

use std::cmp::Ordering;

use ratatui::layout::{Alignment, Rect};
use ratatui::style::Style;
use ratatui::widgets::{Block, Borders};
use seismograph_model::StackId;
use seismograph_model::allocations::{Hotspot, Model as AllocationModel, Record};

use super::app::AllocationViewState;
use super::data::{self, AllocationSort, AllocationStackFilter, CapturedSnapshot};
use super::formatting::{format_bytes, format_count};
use super::grid::{self, Column, Grid, Presentation, Source};
use super::mouse::{ListTarget, MouseRows};
use super::primitive_ui::{self, StackDetail};
use super::table_ui;

#[derive(Default)]
pub(super) struct Queries {
    records: Grid<RecordRow>,
    hotspots: Grid<HotspotRow>,
    detail: Option<(Option<StackId>, StackDetail)>,
}

struct RecordRow {
    stack_id: Option<StackId>,
    ordinal: u64,
    operation: &'static str,
    correlation: &'static str,
    actor_thread: u64,
    actor_name: String,
    sequence: u64,
    lifetime: u64,
    origin: u64,
    address: u64,
    size: u64,
    alignment: u64,
    heap_id: u64,
    previous_address: Option<u64>,
    previous_size: Option<u64>,
}

struct HotspotRow {
    stack_id: Option<StackId>,
    allocations: u64,
    allocated: u64,
    average: u64,
    maximum: u64,
    unmatched: u64,
    unmatched_bytes: u64,
    location: String,
}

impl RecordRow {
    fn new(allocations: &AllocationModel, record: &Record) -> Self {
        let operation = match record.operation() {
            seismograph_model::operations::Operation::Allocation => "alloc",
            seismograph_model::operations::Operation::Reallocation => "resize",
            seismograph_model::operations::Operation::Deallocation => "free",
            _ => unreachable!("the allocation domain contains only allocation operations"),
        };
        let correlation = match (record.allocation_recorded(), record.deallocated(), operation) {
            (false, _, "free") => "orphan free (no retained allocation)",
            (false, _, _) => "orphan resize (no retained allocation)",
            (true, true, _) => "matched retained allocation/free pair (source capture)",
            (true, false, _) => "unmatched allocation evidence (NOT proven live)",
        };
        let lifetime_id = record.lifetime_id();
        let origin = allocations
            .lifetime(&lifetime_id)
            .expect("allocation records are constructed from retained lifetimes in the same model")
            .origin_thread_id()
            .get();
        Self {
            stack_id: record.stack_id(),
            ordinal: record.event_id().get(),
            operation,
            correlation,
            actor_thread: record.actor_thread_id().get(),
            actor_name: record.actor_name().unwrap_or("-").to_owned(),
            sequence: record.sequence().get(),
            lifetime: lifetime_id.get(),
            origin,
            address: record.address().get(),
            size: record.size(),
            alignment: record.alignment(),
            heap_id: record.heap_id().get(),
            previous_address: record.previous_address().map(seismograph::recorder::event::Address::get),
            previous_size: record.previous_size(),
        }
    }

    fn label(&self) -> String {
        let storage = self.previous_address.zip(self.previous_size).map_or_else(
            || format!("{} B @ 0x{:x}", self.size, self.address),
            |(address, size)| format!("{size} -> {} B @ 0x{address:x} -> 0x{:x}", self.size, self.address),
        );
        format!(
            "{} · {} #{} · {storage} · selection #{} · {}",
            self.operation, self.actor_name, self.actor_thread, self.lifetime, self.correlation
        )
    }

    fn details(&self) -> Vec<String> {
        let mut lines = vec![
            format!(
                "Operation: {} · actor recorder thread {} ({}) · sequence {}",
                self.operation, self.actor_thread, self.actor_name, self.sequence
            ),
            format!(
                "Selection lifetime #{} · origin recorder log {} · {}",
                self.lifetime, self.origin, self.correlation
            ),
            format!(
                "Address 0x{:x} · requested {} B · alignment {} B · recorded heap key {}",
                self.address, self.size, self.alignment, self.heap_id
            ),
            "Addresses and source correlation keys may repeat. Pairing uses timestamp, recorder thread, then sequence order, not global lifetime identity.".into(),
        ];
        if let Some((address, size)) = self.previous_address.zip(self.previous_size) {
            lines.push(format!(
                "Resize: 0x{address:x} / {size} B -> 0x{:x} / {} B · {}",
                self.address,
                self.size,
                if address == self.address { "in place" } else { "moved" }
            ));
        }
        lines
    }
}

impl HotspotRow {
    fn new(snapshot: &CapturedSnapshot, hotspot: &Hotspot, filter: AllocationStackFilter) -> Self {
        let allocations = hotspot.allocations();
        Self {
            stack_id: hotspot.stack_id(),
            allocations,
            allocated: hotspot.allocated_bytes(),
            // #[gamma::skip(literal.int_decrement, tag = "equivalent", reason = "Every hotspot is created from at least one allocation, so max(0) and max(1) have the same nonzero divisor.")]
            average: hotspot.allocated_bytes() / allocations.max(1),
            maximum: hotspot.maximum_bytes(),
            unmatched: hotspot.live_allocations(),
            unmatched_bytes: hotspot.live_bytes(),
            location: first_location(snapshot, hotspot.stack_id().as_ref(), filter, true),
        }
    }
}

fn first_location(snapshot: &CapturedSnapshot, stack_id: Option<&StackId>, filter: AllocationStackFilter, allocation: bool) -> String {
    let Some(stack_id) = stack_id else {
        return "Backtraces disabled".into();
    };
    let Some(addresses) = snapshot.model().capture().stack(stack_id) else {
        return "Backtraces disabled".into();
    };
    let Some(index) = snapshot.filter_index.as_ref() else {
        return "No application frames after filtering".into();
    };
    let lookups = index.address_lookups().iter().map(|lookup| (lookup.address, lookup)).collect();
    let format = if allocation { data::hotspot_stack } else { data::primitive_stack };
    format(&addresses.iter().map(|address| address.get()).collect::<Vec<_>>(), &lookups, filter)
        .into_iter()
        .next()
        // #[gamma::skip(literal.str_to_empty, tag = "equivalent", reason = "A stored stack ID always names a nonempty stack, and both stack formatters return at least one row for nonempty input.")]
        // #[gamma::skip(literal.str_to_xyzzy, tag = "equivalent", reason = "A stored stack ID always names a nonempty stack, and both stack formatters return at least one row for nonempty input.")]
        .unwrap_or_else(|| "No application frames after filtering".into())
}

fn directed(ordering: Ordering, descending: bool) -> Ordering {
    table_ui::directed(ordering, descending)
}

fn compare_hotspots(left: &HotspotRow, right: &HotspotRow, view: AllocationViewState) -> Ordering {
    let primary = match view.sort {
        AllocationSort::Allocations => left.allocations.cmp(&right.allocations),
        AllocationSort::AllocatedBytes => left.allocated.cmp(&right.allocated),
        AllocationSort::AverageBytes => left.average.cmp(&right.average),
        AllocationSort::MaximumBytes => left.maximum.cmp(&right.maximum),
        AllocationSort::LiveAllocations => left.unmatched.cmp(&right.unmatched),
        AllocationSort::LiveBytes => left.unmatched_bytes.cmp(&right.unmatched_bytes),
    };
    directed(primary, view.descending)
        .then_with(|| directed(left.allocated.cmp(&right.allocated), view.descending))
        .then_with(|| directed(left.allocations.cmp(&right.allocations), view.descending))
        .then_with(|| left.stack_id.cmp(&right.stack_id))
}

fn hotspot_columns(width: u16) -> Vec<Column<HotspotRow>> {
    fn allocations(row: &HotspotRow) -> String {
        format_count(row.allocations)
    }
    fn allocated(row: &HotspotRow) -> String {
        format_bytes(row.allocated)
    }
    fn average(row: &HotspotRow) -> String {
        format_bytes(row.average)
    }
    fn maximum(row: &HotspotRow) -> String {
        format_bytes(row.maximum)
    }
    fn unmatched(row: &HotspotRow) -> String {
        format_count(row.unmatched)
    }
    fn unmatched_bytes(row: &HotspotRow) -> String {
        format_bytes(row.unmatched_bytes)
    }
    [
        (
            "Allocations",
            13,
            AllocationSort::Allocations,
            allocations as fn(&HotspotRow) -> String,
        ),
        ("Allocated", 12, AllocationSort::AllocatedBytes, allocated),
        ("Average", 12, AllocationSort::AverageBytes, average),
        ("Maximum", 12, AllocationSort::MaximumBytes, maximum),
        ("Unmatched", 13, AllocationSort::LiveAllocations, unmatched),
        ("Unmatched B", 12, AllocationSort::LiveBytes, unmatched_bytes),
    ]
    .into_iter()
    .map(|(heading, width, key, format)| Column {
        heading,
        width,
        alignment: Alignment::Right,
        sortable: true,
        format,
        target: ListTarget::AllocationHeader(key),
    })
    .chain(std::iter::once(Column {
        heading: "Location",
        width: width.saturating_sub(82),
        alignment: Alignment::Left,
        sortable: false,
        format: |row: &HotspotRow| row.location.clone(),
        target: ListTarget::Allocations,
    }))
    .collect()
}

fn sort_index(sort: AllocationSort) -> usize {
    match sort {
        AllocationSort::Allocations => 0,
        AllocationSort::AllocatedBytes => 1,
        AllocationSort::AverageBytes => 2,
        AllocationSort::MaximumBytes => 3,
        AllocationSort::LiveAllocations => 4,
        AllocationSort::LiveBytes => 5,
    }
}

pub(super) fn total(snapshot: &CapturedSnapshot, events: bool) -> usize {
    if events {
        snapshot.model().allocations().records().len()
    } else {
        snapshot.model().allocations().hotspots().len()
    }
}

pub(super) fn find_address(snapshot: &CapturedSnapshot, address: u64) -> Result<usize, String> {
    snapshot
        .model()
        .allocations()
        .records()
        .position(|record| record.address().get() == address || record.previous_address().is_some_and(|previous| previous.get() == address))
        .ok_or_else(|| format!("Address 0x{address:x} has no retained record in this selection."))
}

pub(super) fn draw(
    frame: &mut ratatui::Frame<'_>,
    mouse: &MouseRows,
    areas: [Rect; 2],
    snapshot: Option<&CapturedSnapshot>,
    unavailable: Option<&str>,
    view: AllocationViewState,
) {
    // #[gamma::skip(cond.always_false, tag = "equivalent", reason = "Every Ratatui render operation below is a no-op when both rectangles are empty.")]
    if areas.iter().all(|area| area.is_empty()) {
        return;
    }
    let result = snapshot
        .ok_or_else(|| unavailable.unwrap_or("Take a snapshot to inspect recorded allocations.").to_owned())
        .and_then(|snapshot| draw_capture(frame, mouse, areas, snapshot, view));
    if let Err(error) = result {
        for (area, title) in areas.into_iter().zip(["Allocation Hotspots", "Stack Trace"]) {
            // #[gamma::skip(cond.always_true, tag = "equivalent", reason = "Rendering the same error widget into an empty Ratatui rectangle has no effect.")]
            if !area.is_empty() {
                grid::draw_message(frame, area, format!(" {title} "), &error, true);
            }
        }
    }
}

fn draw_capture(
    frame: &mut ratatui::Frame<'_>,
    mouse: &MouseRows,
    areas: [Rect; 2],
    snapshot: &CapturedSnapshot,
    view: AllocationViewState,
) -> Result<(), String> {
    let mut queries = snapshot
        .ui
        .allocations
        .lock()
        .map_err(|error| format!("The allocation cache is unavailable after a panic: {error}"))?;
    let Queries { records, hotspots, detail } = &mut *queries;
    let model = snapshot.model().allocations();
    if view.events {
        // #[gamma::skip(literal.int_increment, tag = "equivalent", reason = "This grid has one fixed source and one fixed chronological ordering, so its cache key values are arbitrary identities.")]
        // #[gamma::skip(literal.bool_flip, tag = "equivalent", reason = "The chronological comparator is fixed and does not consult the cache's ordering identity.")]
        let page = records.load(
            Source::single(0),
            0,
            false,
            || model.records().map(|record| RecordRow::new(model, record)).collect(),
            |left, right| left.ordinal.cmp(&right.ordinal),
            view.selected,
        );
        // #[gamma::skip(literal.int_increment, tag = "equivalent", reason = "The only record column always fills the table's inner width, regardless of which equal-or-larger rectangle width supplies the constraint.")]
        // #[gamma::skip(literal.int_decrement, tag = "equivalent", reason = "The only record column always fills the table's inner width, so reducing its already full-width constraint is clamped identically.")]
        // #[gamma::skip(literal.int_to_zero, tag = "equivalent", reason = "The only record column always fills the table's inner width, so its requested constraint is not observable.")]
        // #[gamma::skip(literal.bool_flip, tag = "equivalent", reason = "Event presentation uses usize::MAX as its sort column, so the sole column cannot display a sort marker.")]
        let columns = [Column {
            heading: "Record",
            width: areas[0].width.saturating_sub(2),
            alignment: Alignment::Left,
            sortable: false,
            format: RecordRow::label,
            target: ListTarget::Allocations,
        }];
        grid::draw(frame, mouse, areas[0], &page, presentation(snapshot, &columns, view));
        if !areas[1].is_empty() {
            draw_record_detail(frame, areas[1], snapshot, page.selected(view.selected), detail, view)?;
        }
    } else {
        // #[gamma::skip(relational.eq_to_ne, tag = "equivalent", reason = "The two filter modes only require distinct cache keys; inverting the Boolean swaps the keys without merging them.")]
        let filter_key = u64::from(view.stack_filter == AllocationStackFilter::Application);
        let page = hotspots.load(
            Source::single(filter_key),
            // #[gamma::skip(expr.increment, tag = "equivalent", reason = "Adding one to every sort cache key preserves the one-to-one mapping between all six sort modes.")]
            sort_index(view.sort),
            view.descending,
            || {
                model
                    .hotspots()
                    .iter()
                    .map(|hotspot| HotspotRow::new(snapshot, hotspot, view.stack_filter))
                    .collect()
            },
            |left, right| compare_hotspots(left, right, view),
            view.selected,
        );
        let columns = hotspot_columns(areas[0].width);
        grid::draw(frame, mouse, areas[0], &page, presentation(snapshot, &columns, view));
        if !areas[1].is_empty() {
            draw_hotspot_detail(frame, areas[1], snapshot, page.selected(view.selected), detail, view)?;
        }
    }
    Ok(())
}

fn presentation<'a, T>(snapshot: &CapturedSnapshot, columns: &'a [Column<T>], view: AllocationViewState) -> Presentation<'a, T> {
    let counters = snapshot.metadata.allocation_counters.as_ref();
    Presentation {
        title: if view.events {
            " Retained allocation/resize/free records · e hotspots ".into()
        } else {
            " Hotspots ".into()
        },
        context: format!(
            " · source {} accepted / {} overwritten",
            format_count(counters.map_or(0, |c| c.total_events)),
            format_count(counters.map_or(0, |c| c.lost_events))
        ),
        detail: Some(
            if view.events {
                "Selection IDs correlate retained evidence only; orphan frees/resizes remain explicit"
            } else {
                "Unmatched retained allocations are not proven live allocations or leaks, even with zero overwrites"
            }
            .into(),
        ),
        empty: if view.events {
            "No retained allocation, resize, or free records."
        } else {
            "No allocation stacks captured. Enable recording and backtraces, then take a new snapshot."
        },
        columns,
        // #[gamma::skip(cond.always_false, tag = "equivalent", reason = "The event table's only column is not sortable, so selecting its index cannot display a sort marker.")]
        sort: if view.events { usize::MAX } else { sort_index(view.sort) },
        descending: view.descending,
        selected: view.selected,
        focused: true,
        target: ListTarget::Allocations,
        style: |_, _| Style::default(),
    }
}

fn detail<'a>(
    snapshot: &CapturedSnapshot,
    cached: &'a mut Option<(Option<StackId>, StackDetail)>,
    stack_id: Option<&StackId>,
    allocation: bool,
) -> Result<&'a StackDetail, String> {
    if cached.as_ref().is_none_or(|(key, _)| key.as_ref() != stack_id) {
        *cached = Some((stack_id.cloned(), primitive_ui::selected_frames(snapshot, stack_id, allocation)?));
    }
    Ok(&cached.as_ref().expect("selected rows initialize stack detail").1)
}

fn draw_record_detail(
    frame: &mut ratatui::Frame<'_>,
    area: Rect,
    snapshot: &CapturedSnapshot,
    row: Option<&RecordRow>,
    cached: &mut Option<(Option<StackId>, StackDetail)>,
    view: AllocationViewState,
) -> Result<(), String> {
    let Some(row) = row else {
        grid::draw_message(
            frame,
            area,
            " Stack Trace ".into(),
            "No retained allocation, resize, or free records.",
            true,
        );
        return Ok(());
    };
    let frames = detail(snapshot, cached, row.stack_id.as_ref(), true)?.frames(view.stack_filter);
    let mut lines = row.details();
    lines.push("Captured operation stack:".into());
    lines.extend(frames.iter().cloned());
    if frames.is_empty() {
        lines.push("Backtraces were not captured for this operation.".into());
    }
    frame.render_widget(
        super::ui::wrapped_detail_paragraph(
            &lines,
            Block::default().title(" Operation detail / stack ").borders(Borders::ALL),
            area,
            view.stack_scroll,
        ),
        area,
    );
    Ok(())
}

fn draw_hotspot_detail(
    frame: &mut ratatui::Frame<'_>,
    area: Rect,
    snapshot: &CapturedSnapshot,
    row: Option<&HotspotRow>,
    cached: &mut Option<(Option<StackId>, StackDetail)>,
    view: AllocationViewState,
) -> Result<(), String> {
    let Some(row) = row else {
        grid::draw_message(frame, area, " Stack Trace ".into(), "Select an allocation hotspot.", true);
        return Ok(());
    };
    let frames = detail(snapshot, cached, row.stack_id.as_ref(), true)?.frames(view.stack_filter);
    // #[gamma::skip(literal.int_decrement, tag = "equivalent", reason = "The bordered paragraph clips any extra selected row to the same inner height.")]
    let visible = usize::from(area.height.saturating_sub(2));
    let scroll = view.stack_scroll.min(frames.len().saturating_sub(visible));
    let lines = if frames.is_empty() {
        vec!["Backtraces were not captured for this hotspot.".into()]
    } else {
        frames
            .iter()
            .enumerate()
            .skip(scroll)
            .take(visible)
            .map(|(index, frame)| format!("{index:>3}  {frame}"))
            .collect()
    };
    frame.render_widget(
        ratatui::widgets::Paragraph::new(lines.join("\n")).block(
            Block::default()
                .title(format!(
                    " Stack Trace · {} · {} ",
                    if view.stack_filter == AllocationStackFilter::Application {
                        "application frames"
                    } else {
                        "all frames"
                    },
                    frames.first().map_or("Backtraces disabled", String::as_str)
                ))
                .borders(Borders::ALL),
        ),
        area,
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    use ratatui::style::Color;
    use seismograph::recorder::alloc::{Allocation, AllocationId, EventThreadId, HeapId, HeapKind, Reallocation};
    use seismograph::recorder::event::{Address, Event, EventKind, EventPayload, EventSequence, EventTimestamp, Events};
    use seismograph::recorder::thread::ThreadId;
    use seismograph::snapshot::{DecodedSnapshot, Symbol};

    use super::*;

    fn allocation(id: u64, event_thread: u64, address: u64, size: u64) -> Allocation {
        Allocation::new(
            AllocationId::new(id),
            EventThreadId::new(event_thread),
            HeapId::new(9),
            HeapKind::General,
            Address::new(address),
        )
        .size(size)
        .alignment(16)
    }

    fn event(index: usize, kind: EventKind, payload: EventPayload, address: u64) -> Event {
        Event::new(
            ThreadId::new(u64::try_from(index).unwrap() + 11),
            EventSequence::new(u64::try_from(index).unwrap() + 1),
            kind,
            payload,
        )
        .timestamp(EventTimestamp::from_ticks(u64::try_from(index).unwrap() + 1))
        .call_stack(vec![Address::new(address)])
    }

    fn prepared_snapshot(events: Vec<Event>, symbols: Vec<Symbol>) -> Box<CapturedSnapshot> {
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
        let initial = allocation(5, 22, 0x1000, 64);
        let raw = [
            (EventKind::Allocation, EventPayload::Allocation(initial), 0x100),
            (
                EventKind::Reallocation,
                EventPayload::Reallocation(
                    Reallocation::new(
                        initial.allocation_id,
                        initial.heap_id,
                        initial.heap_kind,
                        initial.address,
                        Address::new(0x2000),
                    )
                    .old_size(initial.size)
                    .new_size(128)
                    .alignment(initial.alignment),
                ),
                0x200,
            ),
            (
                EventKind::Deallocation,
                EventPayload::Allocation(allocation(5, 33, 0x2000, 128)),
                0x300,
            ),
            (
                EventKind::Deallocation,
                EventPayload::Allocation(allocation(99, 44, 0x9000, 32)),
                0x400,
            ),
        ];
        super::super::snapshot::prepare({
            let mut value = DecodedSnapshot::new();
            value.events = {
                let mut value = Events::new();
                value.total_events = 5;
                value.lost_events = 1;
                value.events = raw
                    .into_iter()
                    .enumerate()
                    .map(|(index, (kind, payload, address))| event(index, kind, payload, address))
                    .collect();
                value
            };
            value.symbols = [0x100, 0x200, 0x300, 0x400]
                .into_iter()
                .map(|address| {
                    let mut value = Symbol::new(Address::new(address));
                    value.name = Some(format!("app::frame_{address:x}"));
                    value.filename = Some(format!("src/frame_{address:x}.rs"));
                    value.line = Some(u32::try_from(address).unwrap());
                    value
                })
                .collect();
            value
        })
        .unwrap()
    }

    fn unmatched_snapshot() -> Box<CapturedSnapshot> {
        let allocation = allocation(1, 21, 0x1000, 64);
        let orphan_resize = Reallocation::new(
            AllocationId::new(99),
            HeapId::new(9),
            HeapKind::General,
            Address::new(0x5000),
            Address::new(0x6000),
        )
        .old_size(32)
        .new_size(48)
        .alignment(16);
        prepared_snapshot(
            vec![
                event(0, EventKind::Allocation, EventPayload::Allocation(allocation), 0x100),
                event(1, EventKind::Reallocation, EventPayload::Reallocation(orphan_resize), 0x200),
            ],
            [(0x100, "app::allocate"), (0x200, "app::resize_without_allocation")]
                .into_iter()
                .map(|(address, name)| {
                    let mut value = Symbol::new(Address::new(address));
                    value.name = Some(name.into());
                    value.filename = Some("src/allocation.rs".into());
                    value.line = Some(7);
                    value
                })
                .collect(),
        )
    }

    fn repeated_hotspot_snapshot(symbol: &str) -> Box<CapturedSnapshot> {
        prepared_snapshot(
            vec![
                event(
                    0,
                    EventKind::Allocation,
                    EventPayload::Allocation(allocation(1, 21, 0x1000, 64)),
                    0x100,
                ),
                event(
                    1,
                    EventKind::Allocation,
                    EventPayload::Allocation(allocation(2, 22, 0x2000, 128)),
                    0x100,
                ),
            ],
            vec![{
                let mut value = Symbol::new(Address::new(0x100));
                value.name = Some(symbol.into());
                value.filename = Some("src/allocation.rs".into());
                value.line = Some(7);
                value
            }],
        )
    }

    fn multi_frame_snapshot() -> Box<CapturedSnapshot> {
        let mut allocation = event(
            0,
            EventKind::Allocation,
            EventPayload::Allocation(allocation(1, 21, 0x1000, 64)),
            0x100,
        );
        allocation.call_stack = (0x100..0x106).map(Address::new).collect();
        prepared_snapshot(
            vec![allocation],
            (0x100..0x106)
                .map(|address| {
                    let mut value = Symbol::new(Address::new(address));
                    value.name = Some(format!("app::frame_{address:x}"));
                    value.filename = Some("src/allocation.rs".into());
                    value.line = Some(u32::try_from(address - 0xff).unwrap());
                    value
                })
                .collect(),
        )
    }

    fn mixed_hotspot_snapshot() -> Box<CapturedSnapshot> {
        prepared_snapshot(
            vec![
                event(
                    0,
                    EventKind::Allocation,
                    EventPayload::Allocation(allocation(1, 21, 0x1000, 10)),
                    0x100,
                ),
                event(
                    1,
                    EventKind::Allocation,
                    EventPayload::Allocation(allocation(2, 22, 0x2000, 10)),
                    0x100,
                ),
                event(
                    2,
                    EventKind::Allocation,
                    EventPayload::Allocation(allocation(3, 23, 0x3000, 100)),
                    0x200,
                ),
            ],
            [(0x100, "app::many_small"), (0x200, "app::one_large")]
                .into_iter()
                .map(|(address, name)| {
                    let mut value = Symbol::new(Address::new(address));
                    value.name = Some(name.into());
                    value.filename = Some("src/allocation.rs".into());
                    value.line = Some(7);
                    value
                })
                .collect(),
        )
    }

    fn view(events: bool) -> AllocationViewState {
        AllocationViewState {
            events,
            sort: AllocationSort::Allocations,
            descending: true,
            selected: 0,
            stack_scroll: 0,
            stack_filter: AllocationStackFilter::Application,
        }
    }

    fn hotspot_row(values: [u64; 6]) -> HotspotRow {
        HotspotRow {
            stack_id: None,
            allocations: values[0],
            allocated: values[1],
            average: values[2],
            maximum: values[3],
            unmatched: values[4],
            unmatched_bytes: values[5],
            location: "src/lib.rs:1".into(),
        }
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

    fn fingerprint(text: &str) -> u64 {
        text.bytes().fold(0xcbf2_9ce4_8422_2325, |hash, byte| {
            (hash ^ u64::from(byte)).wrapping_mul(0x100_0000_01b3)
        })
    }

    fn render(snapshot: Option<&CapturedSnapshot>, unavailable: Option<&str>, areas: [Rect; 2], view: AllocationViewState) -> String {
        let mut terminal = Terminal::new(TestBackend::new(110, 20)).unwrap();
        terminal
            .draw(|frame| draw(frame, &MouseRows::default(), areas, snapshot, unavailable, view))
            .unwrap();
        output(&terminal)
    }

    #[test]
    fn allocation_origin_uses_the_lifetime_recorder_thread() {
        let snapshot = super::super::snapshot::prepare({
            let mut value = DecodedSnapshot::new();
            value.events = {
                let mut value = Events::new();
                value.events = vec![
                    Event::new(
                        ThreadId::new(11),
                        EventSequence::new(1),
                        EventKind::Allocation,
                        EventPayload::Allocation(
                            Allocation::new(
                                AllocationId::new(5),
                                EventThreadId::new(22),
                                HeapId::new(9),
                                HeapKind::General,
                                Address::new(0x1000),
                            )
                            .size(64)
                            .alignment(16),
                        ),
                    )
                    .timestamp(EventTimestamp::from_ticks(1)),
                ];
                value
            };
            value
        })
        .unwrap();
        let allocations = snapshot.model().allocations();
        let row = RecordRow::new(allocations, allocations.records().next().unwrap());
        assert_eq!((row.actor_thread, row.origin), (22, 11));
        assert!(row.details()[1].contains("origin recorder log 11"));
    }

    #[test]
    fn allocation_records_render_operation_correlation_storage_and_details() {
        let snapshot = snapshot();
        let allocations = snapshot.model().allocations();
        let rows = allocations
            .records()
            .map(|record| RecordRow::new(allocations, record))
            .collect::<Vec<_>>();
        assert_eq!(
            rows.iter().map(|row| row.operation).collect::<Vec<_>>(),
            ["alloc", "resize", "free", "free"]
        );
        assert!(rows[0].label().contains("64 B @ 0x1000"));
        assert!(rows[1].label().contains("64 -> 128 B @ 0x1000 -> 0x2000"));
        assert!(rows[1].details().iter().any(|line| line.contains("moved")));
        assert!(rows[2].correlation.contains("matched retained allocation/free pair"));
        assert!(rows[3].correlation.contains("orphan free"));
        assert_eq!(rows[0].details().len(), 4);
        assert_eq!(rows[1].details().len(), 5);
        assert!(rows[0].details()[2].contains("alignment 16 B"));
        assert!(rows[0].details()[3].contains("Pairing uses timestamp"));
    }

    #[test]
    fn allocation_rows_distinguish_unmatched_allocations_and_orphan_resizes() {
        let snapshot = unmatched_snapshot();
        let allocations = snapshot.model().allocations();
        let rows = allocations
            .records()
            .map(|record| RecordRow::new(allocations, record))
            .collect::<Vec<_>>();

        assert_eq!(rows.len(), 2);
        assert_eq!(
            rows[0].label(),
            "alloc · - #21 · 64 B @ 0x1000 · selection #1 · unmatched allocation evidence (NOT proven live)"
        );
        assert_eq!(
            rows[1].label(),
            "resize · - #12 · 32 -> 48 B @ 0x5000 -> 0x6000 · selection #2 · orphan resize (no retained allocation)"
        );
        assert_eq!(
            rows[1].details(),
            [
                "Operation: resize · actor recorder thread 12 (-) · sequence 2",
                "Selection lifetime #2 · origin recorder log 12 · orphan resize (no retained allocation)",
                "Address 0x6000 · requested 48 B · alignment 16 B · recorded heap key 9",
                "Addresses and source correlation keys may repeat. Pairing uses timestamp, recorder thread, then sequence order, not global lifetime identity.",
                "Resize: 0x5000 / 32 B -> 0x6000 / 48 B · moved",
            ]
        );
        assert_eq!(find_address(&snapshot, 0x5000), Ok(1));
    }

    #[test]
    fn allocation_hotspot_row_uses_total_count_and_bytes_for_average() {
        let snapshot = repeated_hotspot_snapshot("app::allocate");
        let hotspot = &snapshot.model().allocations().hotspots()[0];
        let row = HotspotRow::new(&snapshot, hotspot, AllocationStackFilter::Application);

        assert_eq!(
            (
                row.allocations,
                row.allocated,
                row.average,
                row.maximum,
                row.unmatched,
                row.unmatched_bytes,
                row.location.as_str(),
            ),
            (2, 192, 96, 128, 2, 192, "app::allocate (allocation.rs:7)")
        );
    }

    #[test]
    fn allocation_location_uses_allocation_frame_filtering() {
        let snapshot = repeated_hotspot_snapshot("rallocator::internal");
        let stack_id = snapshot.model().allocations().hotspots()[0].stack_id();

        assert_eq!(
            first_location(&snapshot, stack_id.as_ref(), AllocationStackFilter::Application, true),
            "No application frames after filtering"
        );
        assert_eq!(
            first_location(&snapshot, stack_id.as_ref(), AllocationStackFilter::Application, false),
            "rallocator::internal (allocation.rs:7)"
        );
        assert_eq!(
            first_location(&snapshot, None, AllocationStackFilter::Application, true),
            "Backtraces disabled"
        );

        let mut snapshot_without_index = snapshot;
        snapshot_without_index.filter_index = None;
        assert_eq!(
            first_location(&snapshot_without_index, stack_id.as_ref(), AllocationStackFilter::Application, true),
            "No application frames after filtering"
        );

        let empty = prepared_snapshot(Vec::new(), Vec::new());
        assert_eq!(
            first_location(&empty, stack_id.as_ref(), AllocationStackFilter::Application, true,),
            "Backtraces disabled"
        );
    }

    #[test]
    fn allocation_queries_find_current_and_previous_addresses() {
        let snapshot = snapshot();
        assert_eq!(find_address(&snapshot, 0x1000), Ok(0));
        assert_eq!(find_address(&snapshot, 0x2000), Ok(1));
        assert_eq!(
            find_address(&snapshot, 0xdead),
            Err("Address 0xdead has no retained record in this selection.".into())
        );
        assert_eq!(total(&snapshot, true), 4);
        assert_eq!(total(&snapshot, false), 1);
    }

    #[test]
    fn allocation_hotspot_sorting_covers_every_metric_and_tie_breaker() {
        let sorts = [
            AllocationSort::Allocations,
            AllocationSort::AllocatedBytes,
            AllocationSort::AverageBytes,
            AllocationSort::MaximumBytes,
            AllocationSort::LiveAllocations,
            AllocationSort::LiveBytes,
        ];
        assert_eq!(sorts.map(sort_index), [0, 1, 2, 3, 4, 5]);
        let left = hotspot_row([1, 2, 3, 4, 5, 6]);
        let cases = [
            hotspot_row([2, 2, 3, 4, 5, 6]),
            hotspot_row([1, 3, 3, 4, 5, 6]),
            hotspot_row([1, 2, 4, 4, 5, 6]),
            hotspot_row([1, 2, 3, 5, 5, 6]),
            hotspot_row([1, 2, 3, 4, 6, 6]),
            hotspot_row([1, 2, 3, 4, 5, 7]),
        ];
        for (sort, right) in sorts.into_iter().zip(cases) {
            let ascending = AllocationViewState {
                sort,
                descending: false,
                ..view(false)
            };
            assert_eq!(compare_hotspots(&left, &right, ascending), Ordering::Less);
            assert_eq!(
                compare_hotspots(
                    &left,
                    &right,
                    AllocationViewState {
                        descending: true,
                        ..ascending
                    },
                ),
                Ordering::Greater
            );
        }
        let allocated_tie = hotspot_row([2, 3, 1, 1, 1, 1]);
        let more_allocated = hotspot_row([1, 4, 1, 1, 1, 1]);
        assert_eq!(
            compare_hotspots(
                &allocated_tie,
                &more_allocated,
                AllocationViewState {
                    sort: AllocationSort::MaximumBytes,
                    descending: false,
                    ..view(false)
                },
            ),
            Ordering::Less
        );
        assert_eq!(
            compare_hotspots(
                &allocated_tie,
                &more_allocated,
                AllocationViewState {
                    sort: AllocationSort::MaximumBytes,
                    descending: true,
                    ..view(false)
                },
            ),
            Ordering::Greater
        );
        let allocation_tie = hotspot_row([2, 3, 1, 1, 1, 1]);
        let more_allocations = hotspot_row([3, 3, 1, 1, 1, 1]);
        assert_eq!(
            compare_hotspots(
                &allocation_tie,
                &more_allocations,
                AllocationViewState {
                    sort: AllocationSort::MaximumBytes,
                    descending: false,
                    ..view(false)
                },
            ),
            Ordering::Less
        );
        assert_eq!(
            compare_hotspots(
                &allocation_tie,
                &more_allocations,
                AllocationViewState {
                    sort: AllocationSort::MaximumBytes,
                    descending: true,
                    ..view(false)
                },
            ),
            Ordering::Greater
        );
    }

    #[test]
    fn allocation_hotspot_columns_render_every_metric() {
        let row = hotspot_row([1, 2, 3, 4, 5, 6]);
        let columns = hotspot_columns(100);
        assert_eq!(columns.len(), 7);
        assert_eq!(
            columns.iter().map(|column| column.heading).collect::<Vec<_>>(),
            [
                "Allocations",
                "Allocated",
                "Average",
                "Maximum",
                "Unmatched",
                "Unmatched B",
                "Location",
            ]
        );
        assert_eq!(
            columns.iter().map(|column| (column.format)(&row)).collect::<Vec<_>>(),
            ["1", "2 B", "3 B", "4 B", "5", "6 B", "src/lib.rs:1"]
        );
        assert_eq!(
            columns.iter().map(|column| (column.width, column.sortable)).collect::<Vec<_>>(),
            [(13, true), (12, true), (12, true), (12, true), (13, true), (12, true), (18, false),]
        );
        assert_eq!(hotspot_columns(40).last().unwrap().width, 0);
    }

    #[test]
    fn allocation_rendering_exposes_records_hotspots_stacks_and_unavailable_messages() {
        let snapshot = snapshot();
        let areas = [Rect::new(0, 0, 110, 8), Rect::new(0, 8, 110, 12)];
        for (events, expected_fingerprint) in [(true, 17_340_995_075_001_134_018), (false, 9_376_609_684_969_642_641)] {
            let rendered = render(Some(&snapshot), None, areas, view(events));
            assert_eq!(fingerprint(&rendered), expected_fingerprint);
            if events {
                assert!(rendered.contains("Retained allocation/resize/free records"));
                assert!(rendered.contains("alloc ·"));
                assert!(rendered.contains("Operation detail / stack"));
                assert!(rendered.contains("Captured operation stack"));
            } else {
                assert!(rendered.contains("Hotspots"));
                assert!(rendered.contains("Unmatched"));
                assert!(rendered.contains("Stack Trace"));
                assert!(rendered.contains("app::frame_"));
            }
        }

        let rendered = render(None, Some("capture failed"), areas, view(false));
        assert_eq!(fingerprint(&rendered), 7_506_180_688_428_481_184);
        assert_eq!(rendered.matches("capture failed").count(), 2);

        let empty = prepared_snapshot(Vec::new(), Vec::new());
        let rendered = render(Some(&empty), None, areas, view(true));
        assert!(rendered.contains("Retained allocation/resize/free records"));
        assert_eq!(rendered.matches("No retained allocation, resize, or free records.").count(), 2);
    }

    #[test]
    fn allocation_rendering_handles_partial_layouts_empty_rows_and_default_errors() {
        let snapshot = snapshot();
        let top_only = [Rect::new(0, 0, 110, 8), Rect::default()];
        let rendered = render(Some(&snapshot), None, top_only, view(true));
        assert!(rendered.contains("Retained allocation/resize/free records"));
        assert!(!rendered.contains("Operation detail / stack"));

        let bottom_only = [Rect::default(), Rect::new(0, 0, 110, 8)];
        let rendered = render(None, None, bottom_only, view(false));
        assert_eq!(rendered.matches("Take a snapshot to inspect recorded allocations.").count(), 1);
        assert!(rendered.contains("Stack Trace"));

        let mut terminal = Terminal::new(TestBackend::new(110, 20)).unwrap();
        let mut cached = None;
        terminal
            .draw(|frame| {
                assert_eq!(
                    draw_record_detail(frame, Rect::new(0, 0, 110, 8), &snapshot, None, &mut cached, view(true),),
                    Ok(())
                );
            })
            .unwrap();
        let rendered = output(&terminal);
        assert!(rendered.contains("No retained allocation, resize, or free records."));
        assert!(rendered.contains("Stack Trace"));
        assert_eq!(terminal.backend().buffer()[(0, 0)].style().fg, Some(Color::Cyan));

        let mut terminal = Terminal::new(TestBackend::new(110, 20)).unwrap();
        terminal
            .draw(|frame| {
                assert_eq!(
                    draw_hotspot_detail(frame, Rect::new(0, 0, 110, 8), &snapshot, None, &mut cached, view(false),),
                    Ok(())
                );
            })
            .unwrap();
        let rendered = output(&terminal);
        assert!(rendered.contains("Select an allocation hotspot."));
        assert!(rendered.contains("Stack Trace"));
        assert_eq!(terminal.backend().buffer()[(0, 0)].style().fg, Some(Color::Cyan));

        let mut terminal = Terminal::new(TestBackend::new(110, 20)).unwrap();
        terminal
            .draw(|frame| {
                draw(
                    frame,
                    &MouseRows::default(),
                    [Rect::new(0, 0, 110, 8), Rect::new(0, 8, 110, 12)],
                    None,
                    Some("capture failed"),
                    view(false),
                );
            })
            .unwrap();
        assert_eq!(terminal.backend().buffer()[(0, 0)].style().fg, Some(Color::Cyan));
    }

    #[test]
    fn allocation_rendering_propagates_missing_capture_model_errors() {
        for events in [true, false] {
            let mut snapshot = snapshot();
            snapshot.filter_index = None;
            let rendered = render(
                Some(&snapshot),
                None,
                [Rect::new(0, 0, 110, 8), Rect::new(0, 8, 110, 12)],
                view(events),
            );
            assert_eq!(rendered.matches("This snapshot has no capture model.").count(), 2);
        }

        for events in [true, false] {
            let mut snapshot = snapshot();
            snapshot.filter_index = None;
            let rendered = render(Some(&snapshot), None, [Rect::new(0, 0, 110, 8), Rect::default()], view(events));
            assert!(!rendered.contains("This snapshot has no capture model."));
            assert!(rendered.contains(if events {
                "Retained allocation/resize/free records"
            } else {
                "Hotspots"
            }));
        }
    }

    #[test]
    fn allocation_details_use_allocation_filtering_and_scroll_exact_frames() {
        let snapshot = repeated_hotspot_snapshot("rallocator::internal");
        let rendered = render(
            Some(&snapshot),
            None,
            [Rect::new(0, 0, 110, 8), Rect::new(0, 8, 110, 12)],
            view(false),
        );
        assert_eq!(rendered.matches("No application frames after filtering").count(), 2);
        assert!(!rendered.contains("rallocator::internal"));

        let snapshot = multi_frame_snapshot();
        let rendered = render(
            Some(&snapshot),
            None,
            [Rect::new(0, 0, 110, 4), Rect::new(0, 4, 110, 5)],
            AllocationViewState {
                stack_scroll: 2,
                stack_filter: AllocationStackFilter::All,
                ..view(false)
            },
        );
        assert!(rendered.contains("  2  app::frame_102 (allocation.rs:3)"));
        assert!(rendered.contains("  3  app::frame_103 (allocation.rs:4)"));
        assert!(rendered.contains("  4  app::frame_104 (allocation.rs:5)"));
        assert!(!rendered.contains("  1  app::frame_101"));
        assert!(!rendered.contains("  5  app::frame_105"));
    }

    #[test]
    fn allocation_rendering_reloads_hotspots_for_sort_and_width_changes() {
        let snapshot = mixed_hotspot_snapshot();
        let areas = [Rect::new(0, 0, 110, 8), Rect::new(0, 8, 110, 12)];
        let by_count = render(
            Some(&snapshot),
            None,
            areas,
            AllocationViewState {
                sort: AllocationSort::Allocations,
                descending: true,
                ..view(false)
            },
        );
        assert!(by_count.find("app::many_small").unwrap() < by_count.find("app::one_large").unwrap());

        let by_bytes = render(
            Some(&snapshot),
            None,
            areas,
            AllocationViewState {
                sort: AllocationSort::AllocatedBytes,
                descending: true,
                ..view(false)
            },
        );
        assert!(by_bytes.find("app::one_large").unwrap() < by_bytes.find("app::many_small").unwrap());

        let by_live_bytes = render(
            Some(&snapshot),
            None,
            [Rect::new(0, 0, 110, 8), Rect::new(0, 8, 70, 12)],
            AllocationViewState {
                sort: AllocationSort::LiveBytes,
                descending: true,
                ..view(false)
            },
        );
        assert!(by_live_bytes.contains("Unmatched B▼"));
        assert!(by_live_bytes.contains("app::one_large"));
        assert_eq!(fingerprint(&by_live_bytes), 16_752_970_448_581_250_982);
    }

    #[test]
    fn allocation_stack_detail_cache_reuses_only_the_matching_stack() {
        let mut snapshot = snapshot();
        let stack_ids = snapshot
            .model()
            .allocations()
            .records()
            .take(2)
            .map(|record| record.stack_id().unwrap())
            .collect::<Vec<_>>();
        let mut cached = None;

        assert_eq!(
            detail(&snapshot, &mut cached, Some(&stack_ids[0]), true)
                .unwrap()
                .frames(AllocationStackFilter::Application),
            ["app::frame_100 (frame_100.rs:256)"]
        );
        assert_eq!(
            detail(&snapshot, &mut cached, Some(&stack_ids[1]), true)
                .unwrap()
                .frames(AllocationStackFilter::Application),
            ["app::frame_200 (frame_200.rs:512)"]
        );

        snapshot.filter_index = None;
        assert_eq!(
            detail(&snapshot, &mut cached, Some(&stack_ids[1]), true)
                .unwrap()
                .frames(AllocationStackFilter::Application),
            ["app::frame_200 (frame_200.rs:512)"]
        );
    }

    #[test]
    fn allocation_record_detail_uses_allocation_frame_filtering() {
        let snapshot = repeated_hotspot_snapshot("rallocator::internal");
        let rendered = render(
            Some(&snapshot),
            None,
            [Rect::new(0, 0, 110, 8), Rect::new(0, 8, 110, 12)],
            view(true),
        );
        assert!(rendered.contains("No application frames after filtering"));
        assert!(!rendered.contains("rallocator::internal"));
    }

    #[test]
    fn allocation_rendering_reports_a_poisoned_query_cache() {
        let snapshot = snapshot();
        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _guard = snapshot.ui.allocations.lock().unwrap();
            panic!("poison allocation query cache");
        }));

        let rendered = render(
            Some(&snapshot),
            None,
            [Rect::new(0, 0, 110, 8), Rect::new(0, 8, 110, 12)],
            view(false),
        );
        assert_eq!(rendered.matches("The allocation cache is unavailable after a panic:").count(), 2);
    }
}
