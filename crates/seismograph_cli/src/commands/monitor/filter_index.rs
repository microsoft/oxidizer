// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, OnceLock};

#[cfg(test)]
use seismograph::recorder::event::{Address, Event, EventKind, EventPayload, EventSequence, EventTimestamp, Events};
#[cfg(test)]
use seismograph::recorder::thread::ThreadId;
#[cfg(test)]
use seismograph::snapshot::DecodedSnapshot;
use seismograph_rallocator::callers::{AddressLookup, Event as AllocationEvent, EventKind as AllocationEventKind};

use super::data::{AllocationCounters, CaptureMetadata, CapturedSnapshot, MemorySnapshot};
#[cfg(test)]
use super::data::{AllocationSnapshot, PrimitiveSnapshot, ThreadSnapshot};
use super::filter::{FilterSpec, Match, StackProvenance};
use crate::allocator_view::Snapshot as AllocatorSource;

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(super) struct FilterCounts {
    pub(super) total: u64,
    pub(super) shown: u64,
    pub(super) unknown: u64,
}

impl FilterCounts {
    fn observe(&mut self, filter: &FilterSpec, classification: Match) -> bool {
        self.total += 1;
        self.unknown += u64::from(classification == Match::Unknown);
        let shown = filter.accepts(&classification);
        self.shown += u64::from(shown);
        shown
    }

    fn unfiltered(total: usize) -> Self {
        let total = u64::try_from(total).unwrap_or(u64::MAX);
        Self {
            total,
            shown: total,
            unknown: 0,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(super) struct FilterSummary {
    pub(super) active: bool,
    pub(super) events: FilterCounts,
    pub(super) allocations: FilterCounts,
    pub(super) tasks: FilterCounts,
}

#[derive(Clone, Copy, Debug, Default, Eq, Hash, PartialEq)]
struct StackId(usize);

struct Stack {
    addresses: Arc<[u64]>,
    provenance: StackProvenance,
}

#[cfg(test)]
#[derive(Clone, Copy)]
struct IndexedEvent {
    thread_id: ThreadId,
    sequence: EventSequence,
    timestamp: EventTimestamp,
    kind: EventKind,
    payload: EventPayload,
    stack: StackId,
}

#[cfg(test)]
impl IndexedEvent {
    fn restore(self, stacks: &[Stack]) -> Event {
        Event {
            thread_id: self.thread_id,
            sequence: self.sequence,
            timestamp: self.timestamp,
            kind: self.kind,
            payload: self.payload,
            call_stack: stacks[self.stack.0].addresses.iter().copied().map(Address::new).collect(),
        }
    }
}

struct IndexedAllocation {
    event: AllocationEvent,
    stack: StackId,
}

#[cfg(test)]
fn events_header(model: &seismograph_model::Model) -> Events {
    let capture = model.capture();
    Events {
        clock: capture.clock(),
        total_events: capture.total_events(),
        lost_events: capture.lost_events(),
        recording: capture.recording(),
        threads: capture.thread_logs().to_vec(),
        events: Vec::new(),
    }
}

#[cfg(test)]
fn model_header(model: &seismograph_model::Model) -> DecodedSnapshot {
    DecodedSnapshot {
        capture_duration_nanos: model.capture().capture_duration_nanos(),
        events: events_header(model),
        sources: Vec::new(),
        symbols: Vec::new(),
    }
}

pub(super) struct Selection {
    #[cfg(test)]
    events: Vec<usize>,
    allocations: Vec<usize>,
    active: bool,
    view: seismograph_model::View,
}

impl Selection {
    pub(super) fn view(&self) -> &seismograph_model::View {
        &self.view
    }
}

/// Shared capture model and allocator replay input. A selection keeps allocator
/// ordinals and owns an eager pure-model view.
pub(super) struct FilterIndex {
    model: seismograph_model::Model,
    #[cfg(test)]
    header: DecodedSnapshot,
    #[cfg(test)]
    events: Vec<IndexedEvent>,
    stacks: Vec<Stack>,
    addresses: Vec<AddressLookup>,
    allocator: Option<AllocatorSource>,
    allocations: Vec<IndexedAllocation>,
    retained_allocation_events: u64,
    deallocated: HashSet<(u64, u64)>,
    #[cfg(test)]
    allocation_identities: Option<crate::allocation_identities::Identities>,
}

impl FilterIndex {
    pub(super) fn address_lookups(&self) -> &[AddressLookup] {
        &self.addresses
    }

    #[cfg(test)]
    pub(super) fn new(
        mut decoded: DecodedSnapshot,
        allocator: Option<AllocatorSource>,
        _runtime: Option<seismograph_runtime::snapshot::Snapshot>,
        addresses: Vec<AddressLookup>,
        deallocated: HashSet<(u64, u64)>,
    ) -> Self {
        if decoded.symbols.is_empty() {
            decoded.symbols = addresses
                .iter()
                .map(|lookup| seismograph::snapshot::Symbol {
                    address: Address::new(lookup.address),
                    name: lookup.symbol.clone(),
                    filename: lookup.filename.clone(),
                    line: lookup.line,
                    column: lookup.column,
                })
                .collect();
        }
        let model = seismograph_model::Model::from_snapshot(decoded).unwrap();
        Self::with_model(model, allocator, addresses, deallocated, None)
    }

    pub(super) fn with_model(
        model: seismograph_model::Model,
        mut allocator: Option<AllocatorSource>,
        addresses: Vec<AddressLookup>,
        deallocated: HashSet<(u64, u64)>,
        _allocation_identities: Option<crate::allocation_identities::Identities>,
    ) -> Self {
        let lookups = addresses
            .iter()
            .map(|lookup| (lookup.address, lookup.symbol.as_deref()))
            .collect::<HashMap<_, _>>();
        let mut stacks = Vec::new();
        let mut interned = HashMap::<Arc<[u64]>, StackId>::new();
        let mut intern = |addresses: Vec<u64>| {
            if let Some(id) = interned.get(addresses.as_slice()) {
                return *id;
            }

            let id = StackId(stacks.len());
            let provenance = StackProvenance::from_symbols(addresses.iter().map(|address| lookups.get(address).copied().flatten()));
            let addresses: Arc<[u64]> = addresses.into();
            interned.insert(Arc::clone(&addresses), id);
            stacks.push(Stack { addresses, provenance });
            id
        };
        // Stack zero represents missing provenance for partial lifecycle records.
        intern(Vec::new());
        #[cfg(test)]
        let events = model
            .capture()
            .events()
            .iter()
            .map(|event| {
                let addresses = event
                    .stack()
                    .unwrap_or_default()
                    .iter()
                    .map(|address| address.get())
                    .collect::<Vec<_>>();
                let stack = intern(addresses);
                let indexed = IndexedEvent {
                    thread_id: event.thread_id(),
                    sequence: event.sequence(),
                    timestamp: event.timestamp(),
                    kind: event.kind(),
                    payload: event.payload(),
                    stack,
                };
                indexed
            })
            .collect();
        let mut retained_allocation_events = 0;
        let allocations = allocator
            .as_mut()
            .and_then(|source| source.callers.as_mut())
            .map_or_else(Vec::new, |callers| {
                retained_allocation_events = u64::try_from(callers.events.len()).unwrap_or(u64::MAX);
                std::mem::take(&mut callers.events)
                    .into_iter()
                    .map(|mut event| {
                        let stack = intern(std::mem::take(&mut event.call_stack));
                        IndexedAllocation { event, stack }
                    })
                    .collect()
            });
        Self {
            #[cfg(test)]
            header: model_header(&model),
            model,
            #[cfg(test)]
            events,
            stacks,
            addresses,
            allocator,
            allocations,
            retained_allocation_events,
            deallocated,
            #[cfg(test)]
            allocation_identities: _allocation_identities,
        }
    }

    pub(super) fn unfiltered_summary(&self) -> FilterSummary {
        FilterSummary {
            active: false,
            events: FilterCounts::unfiltered(self.model.capture().events().len()),
            allocations: FilterCounts::unfiltered(
                self.allocations
                    .iter()
                    .filter(|allocation| allocation.event.kind == AllocationEventKind::Allocated)
                    .count(),
            ),
            tasks: FilterCounts::unfiltered(usize::try_from(self.model.runtime().summary().tasks).unwrap_or(usize::MAX)),
        }
    }

    pub(super) fn render(self: &Arc<Self>, filter: &FilterSpec) -> Box<CapturedSnapshot> {
        let view = self
            .model
            .filter(filter)
            .expect("the complete model validated every event used by a filtered view");
        let matches = self
            .stacks
            .iter()
            .map(|stack| filter.classify(&stack.provenance))
            .collect::<Vec<_>>();
        let mut summary = FilterSummary {
            active: filter.is_active(),
            ..FilterSummary::default()
        };
        let model_summary = view.selection();
        summary.events = FilterCounts {
            total: model_summary.events.reported,
            shown: model_summary.events.selected,
            unknown: model_summary.events.unknown,
        };
        summary.tasks = FilterCounts {
            total: model_summary.tasks.reported,
            shown: model_summary.tasks.selected,
            unknown: model_summary.tasks.unknown,
        };
        #[cfg(test)]
        let events = view
            .capture()
            .events()
            .iter()
            .filter_map(|event| usize::try_from(event.id().get()).ok())
            .collect();
        let allocations = self
            .allocations
            .iter()
            .enumerate()
            .filter_map(|(index, allocation)| {
                let shown = if allocation.event.kind == AllocationEventKind::Allocated {
                    summary.allocations.observe(filter, matches[allocation.stack.0])
                } else {
                    filter.accepts(&matches[allocation.stack.0])
                };
                shown.then_some(index)
            })
            .collect();
        self.capture_with_selection(
            Some(Selection {
                #[cfg(test)]
                events,
                allocations,
                active: filter.is_active(),
                view,
            }),
            summary,
        )
    }

    pub(super) fn capture(self: &Arc<Self>) -> Box<CapturedSnapshot> {
        self.capture_with_selection(None, self.unfiltered_summary())
    }

    fn capture_with_selection(self: &Arc<Self>, selection: Option<Selection>, filter_summary: FilterSummary) -> Box<CapturedSnapshot> {
        let metadata = self.metadata(selection.as_ref());
        let view = selection
            .as_ref()
            .map_or_else(|| self.model.view(), |selection| selection.view().clone());
        Box::new(CapturedSnapshot {
            view,
            #[cfg(test)]
            native: self.allocator.as_ref().and_then(|source| source.native.clone()),
            #[cfg(test)]
            mimalloc: self.allocator.as_ref().and_then(|source| source.mimalloc.clone()),
            memory: OnceLock::new(),
            #[cfg(test)]
            allocations: OnceLock::new(),
            heap_error: super::snapshot::heap_error(self.allocator.as_ref()),
            #[cfg(test)]
            primitives: OnceLock::new(),
            #[cfg(test)]
            io: OnceLock::new(),
            #[cfg(test)]
            cache: OnceLock::new(),
            hotspots: OnceLock::new(),
            #[cfg(test)]
            threads: OnceLock::new(),
            selection,
            metadata,
            captured_at: None,
            captured_instant: None,
            filter_index: Some(Arc::clone(self)),
            filter_summary,
            ui: super::data::UiQueries::default(),
        })
    }

    #[cfg(test)]
    fn event_indices<'a>(&'a self, selection: Option<&'a Selection>) -> impl Iterator<Item = usize> + 'a {
        selection
            .is_none()
            .then_some(0..self.events.len())
            .into_iter()
            .flatten()
            .chain(selection.into_iter().flat_map(|selection| selection.events.iter().copied()))
    }

    fn allocation_indices<'a>(&'a self, selection: Option<&'a Selection>) -> impl Iterator<Item = usize> + 'a {
        selection
            .is_none()
            .then_some(0..self.allocations.len())
            .into_iter()
            .flatten()
            .chain(selection.into_iter().flat_map(|selection| selection.allocations.iter().copied()))
    }

    fn metadata(&self, selection: Option<&Selection>) -> CaptureMetadata {
        let active = selection.is_some_and(|selection| selection.active);
        let allocation_counters = self.allocator.as_ref().map(|source| {
            let callers = source.callers.as_ref();
            AllocationCounters {
                thread_count: callers.map_or(0, |callers| callers.threads.len() as u64),
                total_events: callers.map_or(0, |callers| callers.total_events),
                retained_events: if active {
                    self.allocation_indices(selection).count() as u64
                } else {
                    self.retained_allocation_events
                },
                lost_events: callers.map_or(0, |callers| callers.lost_events),
            }
        });
        CaptureMetadata { allocation_counters }
    }

    #[cfg(test)]
    fn events(
        &self,
        selection: Option<&Selection>,
        include: impl Fn(&IndexedEvent) -> bool,
        stacks: bool,
    ) -> seismograph::recorder::event::Events {
        let mut events = self.header.events.clone();
        events.events = self
            .event_indices(selection)
            .map(|index| self.events[index])
            .filter(include)
            .map(|event| {
                if stacks {
                    event.restore(&self.stacks)
                } else {
                    Event {
                        thread_id: event.thread_id,
                        sequence: event.sequence,
                        timestamp: event.timestamp,
                        kind: event.kind,
                        payload: event.payload,
                        call_stack: Vec::new(),
                    }
                }
            })
            .collect();
        if selection.is_some_and(|selection| selection.active) {
            let visible = self
                .event_indices(selection)
                .map(|index| self.events[index].thread_id)
                .collect::<HashSet<_>>();
            events.threads.retain(|thread| visible.contains(&thread.thread_id));
        }
        events
    }

    #[cfg(test)]
    pub(super) fn primitives(&self, selection: Option<&Selection>) -> PrimitiveSnapshot {
        let kinds = super::data::PrimitiveKind::PRIMITIVES
            .into_iter()
            .flat_map(super::data::PrimitiveKind::operations)
            .map(|operation| operation.event_kind())
            .collect::<HashSet<_>>();
        let mut events = self.events(selection, |event| kinds.contains(&event.kind), true);
        let snapshot = PrimitiveSnapshot::from_events(events.total_events, events.lost_events, &events.events, &self.addresses);
        super::snapshot::release_stacks(&mut events.events, |event| drop(std::mem::take(&mut event.call_stack)));
        snapshot
    }

    #[cfg(test)]
    pub(super) fn threads(&self, selection: Option<&Selection>) -> ThreadSnapshot {
        let mut events = self.events(selection, |_| true, true);
        let snapshot = ThreadSnapshot::from_events_with_identities(&events, &self.addresses, self.allocation_identities.as_ref());
        super::snapshot::release_stacks(&mut events.events, |event| drop(std::mem::take(&mut event.call_stack)));
        snapshot
    }

    pub(super) fn memory(&self, selection: Option<&Selection>) -> Option<MemorySnapshot> {
        let source = self.allocator.as_ref().filter(|source| source.allocator_state_available)?;
        let mut events = self.allocation_events(selection);
        let snapshot = MemorySnapshot::from_snapshot_with_events(source, &self.deallocated, &events);
        super::snapshot::release_stacks(&mut events, |event| drop(std::mem::take(&mut event.call_stack)));
        Some(snapshot)
    }

    #[cfg(test)]
    pub(super) fn allocations(&self, selection: Option<&Selection>) -> Option<AllocationSnapshot> {
        let source = self.allocator.as_ref()?;
        let mut events = self.allocation_events(selection);
        let mut snapshot = AllocationSnapshot::from_snapshot_with_events(source, &self.deallocated, &events);
        if !selection.is_some_and(|selection| selection.active) {
            snapshot.retained_events = self.retained_allocation_events;
        }
        super::snapshot::release_stacks(&mut events, |event| drop(std::mem::take(&mut event.call_stack)));
        Some(snapshot)
    }

    fn allocation_events(&self, selection: Option<&Selection>) -> Vec<AllocationEvent> {
        self.allocation_indices(selection)
            .map(|index| {
                let allocation = &self.allocations[index];
                let mut event = allocation.event.clone();
                event.call_stack = self.stacks[allocation.stack.0].addresses.to_vec();
                event
            })
            .collect()
    }
}
