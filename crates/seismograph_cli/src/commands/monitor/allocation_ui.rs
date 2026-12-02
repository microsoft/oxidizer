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
    if areas.iter().all(|area| area.is_empty()) {
        return;
    }
    let result = snapshot
        .ok_or_else(|| unavailable.unwrap_or("Take a snapshot to inspect recorded allocations.").to_owned())
        .and_then(|snapshot| draw_capture(frame, mouse, areas, snapshot, view));
    if let Err(error) = result {
        for (area, title) in areas.into_iter().zip(["Allocation Hotspots", "Stack Trace"]) {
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
        let page = records.load(
            Source::single(0),
            0,
            false,
            || model.records().map(|record| RecordRow::new(model, record)).collect(),
            |left, right| left.ordinal.cmp(&right.ordinal),
            view.selected,
        );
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
        let filter_key = u64::from(view.stack_filter == AllocationStackFilter::Application);
        let page = hotspots.load(
            Source::single(filter_key),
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
    use seismograph::recorder::alloc::{Allocation, AllocationId, EventThreadId, HeapId, HeapKind};
    use seismograph::recorder::event::{Address, Event, EventKind, EventPayload, EventSequence, EventTimestamp, Events};
    use seismograph::recorder::thread::ThreadId;

    use super::*;

    #[test]
    fn allocation_origin_uses_the_lifetime_recorder_thread() {
        let snapshot = super::super::snapshot::prepare(seismograph::snapshot::DecodedSnapshot {
            events: Events {
                events: vec![Event {
                    thread_id: ThreadId::new(11),
                    sequence: EventSequence::new(1),
                    timestamp: EventTimestamp::from_ticks(1),
                    kind: EventKind::Allocation,
                    payload: EventPayload::Allocation(Allocation {
                        allocation_id: AllocationId::new(5),
                        event_thread_id: EventThreadId::new(22),
                        heap_id: HeapId::new(9),
                        heap_kind: HeapKind::General,
                        freed_after_heap_release: false,
                        address: Address::new(0x1000),
                        size: 64,
                        alignment: 16,
                    }),
                    call_stack: Vec::new(),
                }],
                ..Events::default()
            },
            ..seismograph::snapshot::DecodedSnapshot::default()
        })
        .unwrap();
        let allocations = snapshot.model().allocations();
        let row = RecordRow::new(allocations, allocations.records().next().unwrap());
        assert_eq!((row.actor_thread, row.origin), (22, 11));
        assert!(row.details()[1].contains("origin recorder log 11"));
    }
}
