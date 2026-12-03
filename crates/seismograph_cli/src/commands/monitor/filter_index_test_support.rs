// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use seismograph::recorder::event::{Address, Event};
use seismograph::snapshot::DecodedSnapshot;
use seismograph_rallocator::callers::{AddressLookup, Event as AllocationEvent};

use super::super::data::{AllocationSnapshot, PrimitiveSnapshot, ThreadSnapshot};
use super::super::filter::StackProvenance;
use super::{AllocatorSource, FilterIndex, IndexedAllocation, IndexedEvent, Selection, Stack, StackId, model_header};

impl FilterIndex {
    pub(in super::super) fn new(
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
        Self::with_test_inputs(model, allocator, addresses, deallocated, None)
    }

    pub(super) fn with_test_inputs(
        model: seismograph_model::Model,
        mut allocator: Option<AllocatorSource>,
        addresses: Vec<AddressLookup>,
        deallocated: HashSet<(u64, u64)>,
        allocation_identities: Option<crate::allocation_identities::Identities>,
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
        intern(Vec::new());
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
                IndexedEvent {
                    thread_id: event.thread_id(),
                    sequence: event.sequence(),
                    timestamp: event.timestamp(),
                    kind: event.kind(),
                    payload: event.payload(),
                    stack: intern(addresses),
                }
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
        let header = model_header(&model);
        Self {
            model,
            addresses,
            test: super::FilterTestState {
                header,
                events,
                stacks,
                allocator,
                allocations,
                retained_allocation_events,
                deallocated,
                allocation_identities,
            },
        }
    }

    fn event_indices<'a>(&'a self, selection: Option<&'a Selection>) -> impl Iterator<Item = usize> + 'a {
        selection
            .is_none()
            .then_some(0..self.test.events.len())
            .into_iter()
            .flatten()
            .chain(selection.into_iter().flat_map(|selection| selection.events.iter().copied()))
    }

    fn allocation_indices<'a>(&'a self, selection: Option<&'a Selection>) -> impl Iterator<Item = usize> + 'a {
        selection
            .is_none()
            .then_some(0..self.test.allocations.len())
            .into_iter()
            .flatten()
            .chain(selection.into_iter().flat_map(|selection| selection.allocations.iter().copied()))
    }

    fn events(
        &self,
        selection: Option<&Selection>,
        include: impl Fn(&IndexedEvent) -> bool,
        stacks: bool,
    ) -> seismograph::recorder::event::Events {
        let mut events = self.test.header.events.clone();
        events.events = self
            .event_indices(selection)
            .map(|index| self.test.events[index])
            .filter(include)
            .map(|event| {
                if stacks {
                    event.restore(&self.test.stacks)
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
                .map(|index| self.test.events[index].thread_id)
                .collect::<HashSet<_>>();
            events.threads.retain(|thread| visible.contains(&thread.thread_id));
        }
        events
    }

    pub(in super::super) fn primitives(&self, selection: Option<&Selection>) -> PrimitiveSnapshot {
        let kinds = super::super::data::PrimitiveKind::PRIMITIVES
            .into_iter()
            .flat_map(super::super::data::PrimitiveKind::operations)
            .map(|operation| operation.event_kind())
            .collect::<HashSet<_>>();
        let mut events = self.events(selection, |event| kinds.contains(&event.kind), true);
        let snapshot = PrimitiveSnapshot::from_events(events.total_events, events.lost_events, &events.events, &self.addresses);
        super::super::snapshot::release_stacks(&mut events.events, |event| drop(std::mem::take(&mut event.call_stack)));
        snapshot
    }

    pub(in super::super) fn threads(&self, selection: Option<&Selection>) -> ThreadSnapshot {
        let mut events = self.events(selection, |_| true, true);
        let snapshot = ThreadSnapshot::from_events_with_identities(&events, &self.addresses, self.test.allocation_identities.as_ref());
        super::super::snapshot::release_stacks(&mut events.events, |event| drop(std::mem::take(&mut event.call_stack)));
        snapshot
    }

    pub(in super::super) fn allocations(&self, selection: Option<&Selection>) -> Option<AllocationSnapshot> {
        let source = self.test.allocator.as_ref()?;
        let mut events = self.allocation_events(selection);
        let mut snapshot = AllocationSnapshot::from_snapshot_with_events(source, &self.test.deallocated, &events);
        if !selection.is_some_and(|selection| selection.active) {
            snapshot.retained_events = self.test.retained_allocation_events;
        }
        super::super::snapshot::release_stacks(&mut events, |event| drop(std::mem::take(&mut event.call_stack)));
        Some(snapshot)
    }

    fn allocation_events(&self, selection: Option<&Selection>) -> Vec<AllocationEvent> {
        self.allocation_indices(selection)
            .map(|index| {
                let allocation = &self.test.allocations[index];
                let mut event = allocation.event.clone();
                event.call_stack = self.test.stacks[allocation.stack.0].addresses.to_vec();
                event
            })
            .collect()
    }
}
