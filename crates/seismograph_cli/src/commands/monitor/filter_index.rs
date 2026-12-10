// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

#[cfg(test)]
use std::collections::HashSet;
use std::sync::{Arc, OnceLock};

#[cfg(test)]
use seismograph::recorder::event::{Address, Event, EventKind, EventPayload, EventSequence, EventTimestamp, Events};
#[cfg(test)]
use seismograph::recorder::thread::ThreadId;
#[cfg(test)]
use seismograph::snapshot::DecodedSnapshot;
use seismograph_rallocator::callers::AddressLookup;
#[cfg(test)]
use seismograph_rallocator::callers::Event as AllocationEvent;

#[cfg(test)]
use super::data::TestState;
use super::data::{AllocationCounters, CaptureMetadata, CapturedSnapshot};
use super::filter::FilterSpec;
#[cfg(test)]
use super::filter::StackProvenance;
#[cfg(test)]
use crate::allocator_view::Snapshot as AllocatorSource;

#[cfg(test)]
#[path = "filter_index_test_support.rs"]
mod test_support;

#[cfg(test)]
#[derive(Clone, Copy, Debug, Default, Eq, Hash, PartialEq)]
struct StackId(usize);

#[cfg(test)]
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
        Event::new(self.thread_id, self.sequence, self.kind, self.payload)
            .timestamp(self.timestamp)
            .call_stack(stacks[self.stack.0].addresses.iter().copied().map(Address::new).collect())
    }
}

#[cfg(test)]
struct IndexedAllocation {
    event: AllocationEvent,
    stack: StackId,
}

#[cfg(test)]
fn events_header(model: &seismograph_model::Model) -> Events {
    let capture = model.capture();
    let summary = capture.events().summary();
    {
        let mut value = Events::new();
        value.clock = capture.clock();
        value.total_events = summary.reported.unwrap_or(0);
        value.lost_events = summary.lost.unwrap_or(0);
        value.recording = capture.recording();
        value.threads = capture.thread_logs().to_vec();
        value.events = Vec::new();
        value
    }
}

#[cfg(test)]
fn model_header(model: &seismograph_model::Model) -> DecodedSnapshot {
    {
        let mut value = DecodedSnapshot::new();
        value.events = events_header(model);
        value.sources = Vec::new();
        value.symbols = Vec::new();
        value.capture_duration = std::time::Duration::from_nanos(model.capture().capture_duration_nanos());
        value
    }
}

#[cfg(test)]
pub(super) struct Selection {
    events: Vec<usize>,
    allocations: Vec<usize>,
    active: bool,
}

/// Shared capture model used to build filtered models.
pub(super) struct FilterIndex {
    model: seismograph_model::Model,
    addresses: Vec<AddressLookup>,
    #[cfg(test)]
    test: FilterTestState,
}

#[cfg(test)]
struct FilterTestState {
    header: DecodedSnapshot,
    events: Vec<IndexedEvent>,
    stacks: Vec<Stack>,
    allocator: Option<AllocatorSource>,
    allocations: Vec<IndexedAllocation>,
    retained_allocation_events: u64,
    deallocated: HashSet<(u64, u64)>,
    allocation_identities: Option<crate::allocation_identities::Identities>,
}

impl FilterIndex {
    pub(super) fn address_lookups(&self) -> &[AddressLookup] {
        &self.addresses
    }

    pub(super) fn with_model(model: seismograph_model::Model, addresses: Vec<AddressLookup>) -> Self {
        #[cfg(test)]
        {
            let mut allocator = Some(
                crate::allocator_sources::decode(model.capture().sources())
                    .expect("model construction validated allocator source payloads"),
            );
            let callers = crate::allocation_identities::callers(&model);
            let source = allocator.as_mut().expect("initialized above");
            source.callers = Some(callers);
            source.addresses.clone_from(&addresses);
            let deallocated = super::data::deallocated_allocations(source);
            Self::with_test_inputs(model, allocator, addresses, deallocated, None)
        }
        #[cfg(not(test))]
        Self { model, addresses }
    }

    pub(super) fn render(self: &Arc<Self>, filter: &FilterSpec) -> Box<CapturedSnapshot> {
        let model = self
            .model
            .filter(filter)
            .expect("the complete model validated every event used by a filtered model");
        #[cfg(test)]
        let events = model
            .capture()
            .events()
            .iter()
            .filter_map(|event| usize::try_from(event.id().get()).ok())
            .collect();
        #[cfg(test)]
        let matches = self
            .test
            .stacks
            .iter()
            .map(|stack| filter.classify(&stack.provenance))
            .collect::<Vec<_>>();
        #[cfg(test)]
        let allocations = self
            .test
            .allocations
            .iter()
            .enumerate()
            .filter_map(|(index, allocation)| filter.accepts(matches[allocation.stack.0]).then_some(index))
            .collect();
        self.capture_with_model(
            model,
            #[cfg(test)]
            Some(Selection {
                events,
                allocations,
                active: filter.is_active(),
            }),
        )
    }

    pub(super) fn capture(self: &Arc<Self>) -> Box<CapturedSnapshot> {
        self.capture_with_model(
            self.model.clone(),
            #[cfg(test)]
            None,
        )
    }

    fn capture_with_model(
        self: &Arc<Self>,
        model: seismograph_model::Model,
        #[cfg(test)] selection: Option<Selection>,
    ) -> Box<CapturedSnapshot> {
        let metadata = Self::metadata(&model);
        let heap_error = super::snapshot::heap_error(&model);
        Box::new(CapturedSnapshot {
            model,
            #[cfg(test)]
            test: TestState {
                native: self.test.allocator.as_ref().and_then(|source| source.native.clone()),
                mimalloc: self.test.allocator.as_ref().and_then(|source| source.mimalloc.clone()),
                allocations: OnceLock::new(),
                primitives: OnceLock::new(),
                io: OnceLock::new(),
                cache: OnceLock::new(),
                threads: OnceLock::new(),
                selection,
            },
            heap_error,
            hotspots: OnceLock::new(),
            metadata,
            captured_at: None,
            captured_instant: None,
            filter_index: Some(Arc::clone(self)),
            ui: super::data::UiQueries::default(),
        })
    }

    fn metadata(model: &seismograph_model::Model) -> CaptureMetadata {
        let events = model.capture().events().summary();
        CaptureMetadata {
            allocation_counters: Some(AllocationCounters {
                // usize always fits in u64 on every supported Rust target.
                // #[gamma::skip(expr.decrement, reason = "The u64::MAX fallback is unreachable because usize is never wider than u64.")]
                thread_count: u64::try_from(model.allocations().owners().len()).unwrap_or(u64::MAX),
                // Complete models always retain the source-reported event total.
                // #[gamma::skip(literal.int_increment, reason = "Model::from_snapshot always constructs the complete event collection with reported = Some(total_events).")]
                total_events: events.reported.unwrap_or(0),
                // usize always fits in u64 on every supported Rust target.
                // #[gamma::skip(expr.decrement, reason = "The u64::MAX fallback is unreachable because usize is never wider than u64.")]
                retained_events: u64::try_from(model.allocations().records().len()).unwrap_or(u64::MAX),
                // Complete models always retain the source-reported overwritten-event total.
                // #[gamma::skip(literal.int_increment, reason = "Model::from_snapshot always constructs the complete event collection with lost = Some(lost_events).")]
                lost_events: events.lost.unwrap_or(0),
            }),
        }
    }
}
