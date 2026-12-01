// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Canonical allocation lifetimes, records, owners, and stack groups.

use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;

use seismograph::recorder::alloc::{Allocation, AllocationId, HeapId, HeapKind, Reallocation};
use seismograph::recorder::event::{Address, EventKind, EventPayload, EventSequence};
use seismograph::recorder::thread::{ThreadId, ThreadLog};

use crate::build::{EventObservation, EventObserver};
use crate::capture::Storage;
use crate::operations::Operation;
use crate::{EventId, StackId};

type CorrelationKey = (AllocationId, Address);

/// Capture-scoped identity of one correlated allocation lifetime.
#[derive(Clone, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct LifetimeId(u64);

impl LifetimeId {
    pub(crate) const fn from_raw(value: u64) -> Self {
        Self(value)
    }

    /// Returns one plus the source position of the retained lifetime origin.
    #[must_use]
    pub const fn get(&self) -> u64 {
        self.0
    }
}

/// Summary of the allocation domain.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct Summary {
    records: u64,
    lifetimes: u64,
    allocations: u64,
    reallocations: u64,
    deallocations: u64,
    allocated_bytes: u64,
    live_bytes: u64,
}

impl Summary {
    /// Returns retained allocation, resize, and deallocation records.
    #[must_use]
    pub const fn records(&self) -> u64 {
        self.records
    }

    /// Returns canonical retained lifetimes.
    #[must_use]
    pub const fn lifetimes(&self) -> u64 {
        self.lifetimes
    }

    /// Returns retained allocation origins.
    #[must_use]
    pub const fn allocations(&self) -> u64 {
        self.allocations
    }

    /// Returns retained successful resizes.
    #[must_use]
    pub const fn reallocations(&self) -> u64 {
        self.reallocations
    }

    /// Returns retained deallocations.
    #[must_use]
    pub const fn deallocations(&self) -> u64 {
        self.deallocations
    }

    /// Returns allocated bytes with saturation at [`u64::MAX`].
    #[must_use]
    pub const fn allocated_bytes(&self) -> u64 {
        self.allocated_bytes
    }

    /// Returns final bytes for retained lifetimes without a retained free.
    ///
    /// Missing endpoints mean that this value is retained lower-bound evidence,
    /// not proof of currently live memory.
    #[must_use]
    pub const fn live_bytes(&self) -> u64 {
        self.live_bytes
    }
}

/// One immutable allocation domain.
pub struct Model {
    summary: Summary,
    records: Box<[Arc<Record>]>,
    lifetimes: Box<[Lifetime]>,
    hotspots: Box<[Hotspot]>,
    owners: Box<[Owner]>,
}

/// One retained allocation, resize, or deallocation operation.
pub struct Record {
    event_id: EventId,
    lifetime_id: LifetimeId,
    operation: Operation,
    recorder_thread_id: ThreadId,
    actor_thread_id: ThreadId,
    actor_name: Option<String>,
    sequence: EventSequence,
    address: Address,
    previous_address: Option<Address>,
    size: u64,
    alignment: u64,
    previous_size: Option<u64>,
    final_size: u64,
    allocation_recorded: bool,
    deallocated: bool,
    stack_id: Option<StackId>,
    heap_id: HeapId,
    heap_kind: HeapKind,
    freed_after_heap_release: bool,
}

/// One canonical retained allocation lifetime.
pub struct Lifetime {
    id: LifetimeId,
    origin_event_id: EventId,
    origin_thread_id: ThreadId,
    allocation_recorded: bool,
    deallocated: bool,
    final_size: u64,
    records: Box<[Arc<Record>]>,
}

/// Allocation-origin records grouped by one exact raw stack identity.
pub struct Hotspot {
    stack_id: Option<StackId>,
    allocations: u64,
    allocated_bytes: u64,
    maximum_bytes: u64,
    live_allocations: u64,
    live_bytes: u64,
}

/// Per-recorder allocation ownership summary.
pub struct Owner {
    thread_id: ThreadId,
    allocated_histogram: Box<[u64]>,
    live_histogram: Box<[u64]>,
}

pub(crate) struct Builder {
    event_indices: Vec<usize>,
}

struct LifetimeBuilder {
    origin_index: usize,
    origin_thread_id: ThreadId,
    allocation_recorded: bool,
    keys: [CorrelationKey; 2],
    resized_size: Option<u64>,
    origin_size: u64,
    deallocated: bool,
    record_indices: Vec<usize>,
}

struct ProjectedRecord {
    index: usize,
    lifetime_id: u64,
    operation: Operation,
    recorder_thread_id: ThreadId,
    actor_thread_id: ThreadId,
    sequence: EventSequence,
    address: Address,
    previous_address: Option<Address>,
    size: u64,
    alignment: u64,
    previous_size: Option<u64>,
    stack_id: Option<StackId>,
    heap_id: HeapId,
    heap_kind: HeapKind,
    freed_after_heap_release: bool,
}

impl Builder {
    pub(crate) const fn new() -> Self {
        Self { event_indices: Vec::new() }
    }

    pub(crate) fn finish(self, storage: &Arc<Storage>) -> Model {
        let mut chronological = self.event_indices.clone();
        chronological.sort_by_key(|&index| {
            let event = &storage.events[index];
            (event.timestamp.ticks(), event.thread_id.get(), event.sequence.get(), index)
        });

        let mut pending = HashMap::<CorrelationKey, u64>::new();
        let mut lifetime_builders = BTreeMap::<u64, LifetimeBuilder>::new();
        let mut projected = Vec::with_capacity(self.event_indices.len());
        let recorder_names = storage
            .thread_logs
            .iter()
            .filter(|thread| !thread.name.is_empty())
            .map(|thread| (thread.thread_id, thread.name.as_str()))
            .collect::<HashMap<_, _>>();
        let mut actor_names = HashMap::<ThreadId, String>::new();

        for index in chronological {
            let event = &storage.events[index];
            let Some(input) = allocation_input(event.kind, event.payload) else {
                continue;
            };
            let old_key = (input.allocation.allocation_id, input.old_address);
            let lifetime_id = if event.kind == EventKind::Allocation {
                source_lifetime_id(index)
            } else {
                pending.get(&old_key).copied().unwrap_or_else(|| source_lifetime_id(index))
            };
            let lifetime = lifetime_builders.entry(lifetime_id).or_insert_with(|| LifetimeBuilder {
                origin_index: index,
                origin_thread_id: event.thread_id,
                allocation_recorded: event.kind == EventKind::Allocation,
                keys: [old_key; 2],
                resized_size: None,
                origin_size: input.allocation.size,
                deallocated: false,
                record_indices: Vec::new(),
            });
            remove_keys(&mut pending, lifetime, lifetime_id);
            if event.kind == EventKind::Deallocation {
                lifetime.deallocated = true;
            } else if input.resize.is_some() {
                lifetime.keys = [
                    (input.allocation.allocation_id, input.allocation.address),
                    (AllocationId::new(input.allocation.address.get()), input.allocation.address),
                ];
                lifetime.resized_size = Some(input.allocation.size);
                for key in lifetime.keys {
                    pending.insert(key, lifetime_id);
                }
            } else {
                pending.insert(old_key, lifetime_id);
            }
            lifetime.record_indices.push(index);

            let actor_thread_id = if input.allocation.event_thread_id.get() == 0 {
                event.thread_id
            } else {
                ThreadId::new(input.allocation.event_thread_id.get())
            };
            if let Some(name) = recorder_names.get(&event.thread_id) {
                actor_names.insert(actor_thread_id, (*name).to_owned());
            }
            projected.push(ProjectedRecord {
                index,
                lifetime_id,
                operation: Operation::from_event_kind(event.kind)
                    .expect("allocation input is selected only for supported allocation operations"),
                recorder_thread_id: event.thread_id,
                actor_thread_id,
                sequence: event.sequence,
                address: input.allocation.address,
                previous_address: input.resize.map(|resize| resize.old_address),
                size: input.allocation.size,
                alignment: input.allocation.alignment,
                previous_size: input.resize.map(|resize| resize.old_size),
                stack_id: event.stack.clone(),
                heap_id: input.allocation.heap_id,
                heap_kind: input.allocation.heap_kind,
                freed_after_heap_release: input.allocation.freed_after_heap_release,
            });
        }

        let lifetime_facts = lifetime_builders
            .iter()
            .map(|(&id, lifetime)| {
                (
                    id,
                    (
                        lifetime.allocation_recorded,
                        lifetime.deallocated,
                        lifetime.resized_size.unwrap_or(lifetime.origin_size),
                    ),
                )
            })
            .collect::<HashMap<_, _>>();
        projected.sort_unstable_by_key(|record| record.index);
        let records = projected
            .into_iter()
            .map(|record| {
                let (allocation_recorded, deallocated, final_size) = lifetime_facts[&record.lifetime_id];
                Arc::new(Record {
                    event_id: EventId::from_index(record.index)
                        .expect("allocation source positions were validated while capture storage was built"),
                    lifetime_id: LifetimeId(record.lifetime_id),
                    operation: record.operation,
                    recorder_thread_id: record.recorder_thread_id,
                    actor_thread_id: record.actor_thread_id,
                    actor_name: actor_names.get(&record.actor_thread_id).cloned(),
                    sequence: record.sequence,
                    address: record.address,
                    previous_address: record.previous_address,
                    size: record.size,
                    alignment: record.alignment,
                    previous_size: record.previous_size,
                    final_size,
                    allocation_recorded,
                    deallocated,
                    stack_id: record.stack_id,
                    heap_id: record.heap_id,
                    heap_kind: record.heap_kind,
                    freed_after_heap_release: record.freed_after_heap_release,
                })
            })
            .collect::<Vec<_>>();
        let by_event = records
            .iter()
            .map(|record| {
                (
                    usize::try_from(record.event_id.get()).expect("source positions fit usize"),
                    Arc::clone(record),
                )
            })
            .collect::<HashMap<_, _>>();
        let lifetimes = lifetime_builders
            .into_iter()
            .map(|(id, mut lifetime)| {
                lifetime.record_indices.sort_unstable();
                let records = lifetime
                    .record_indices
                    .into_iter()
                    .filter_map(|index| by_event.get(&index).cloned())
                    .collect::<Vec<_>>()
                    .into_boxed_slice();
                Lifetime {
                    id: LifetimeId(id),
                    origin_event_id: EventId::from_index(lifetime.origin_index)
                        .expect("allocation source positions were validated while capture storage was built"),
                    origin_thread_id: lifetime.origin_thread_id,
                    allocation_recorded: lifetime.allocation_recorded,
                    deallocated: lifetime.deallocated,
                    final_size: lifetime.resized_size.unwrap_or(lifetime.origin_size),
                    records,
                }
            })
            .collect::<Vec<_>>()
            .into_boxed_slice();
        let hotspots = hotspots(&records, &lifetimes);
        let owners = owners(&storage.thread_logs, &lifetimes);
        let summary = summary(&records, &lifetimes);
        Model {
            summary,
            records: records.into_boxed_slice(),
            lifetimes,
            hotspots,
            owners,
        }
    }

    pub(crate) fn finish_selected(self, storage: &Arc<Storage>, full: &Model) -> Model {
        let mut records = self
            .event_indices
            .into_iter()
            .filter_map(|index| {
                full.records
                    .binary_search_by_key(&u64::try_from(index).unwrap_or(u64::MAX), |record| record.event_id.get())
                    .ok()
                    .map(|position| Arc::clone(&full.records[position]))
            })
            .collect::<Vec<_>>();
        records.sort_unstable_by_key(|record| record.event_id.get());

        let mut selected_by_lifetime = BTreeMap::<LifetimeId, Vec<Arc<Record>>>::new();
        for record in &records {
            selected_by_lifetime
                .entry(record.lifetime_id.clone())
                .or_default()
                .push(Arc::clone(record));
        }
        let lifetimes = selected_by_lifetime
            .into_iter()
            .filter_map(|(id, records)| {
                let full_lifetime = full
                    .lifetimes
                    .binary_search_by_key(&id.get(), |lifetime| lifetime.id.get())
                    .ok()
                    .map(|position| &full.lifetimes[position])?;
                Some(Lifetime {
                    id,
                    origin_event_id: full_lifetime.origin_event_id.clone(),
                    origin_thread_id: full_lifetime.origin_thread_id,
                    allocation_recorded: full_lifetime.allocation_recorded,
                    deallocated: full_lifetime.deallocated,
                    final_size: full_lifetime.final_size,
                    records: records.into_boxed_slice(),
                })
            })
            .collect::<Vec<_>>()
            .into_boxed_slice();
        let hotspots = hotspots(&records, &lifetimes);
        let owners = owners(&storage.thread_logs, &lifetimes);
        let summary = summary(&records, &lifetimes);
        Model {
            summary,
            records: records.into_boxed_slice(),
            lifetimes,
            hotspots,
            owners,
        }
    }
}

impl EventObserver for Builder {
    fn observe(&mut self, event: EventObservation) {
        if matches!(
            event.kind,
            EventKind::Allocation | EventKind::Reallocation | EventKind::Deallocation
        ) {
            self.event_indices.push(event.index);
        }
    }
}

struct AllocationInput {
    allocation: Allocation,
    old_address: Address,
    resize: Option<ResizeInput>,
}

#[derive(Clone, Copy)]
struct ResizeInput {
    old_address: Address,
    old_size: u64,
}

fn allocation_input(kind: EventKind, payload: EventPayload) -> Option<AllocationInput> {
    match (kind, payload) {
        (EventKind::Allocation | EventKind::Deallocation, EventPayload::Allocation(allocation)) => Some(AllocationInput {
            old_address: allocation.address,
            allocation,
            resize: None,
        }),
        (EventKind::Reallocation, EventPayload::Reallocation(resize)) => Some(resize_input(resize)),
        _ => None,
    }
}

fn resize_input(resize: Reallocation) -> AllocationInput {
    AllocationInput {
        allocation: Allocation {
            allocation_id: resize.allocation_id,
            event_thread_id: seismograph::recorder::alloc::EventThreadId::new(0),
            heap_id: resize.heap_id,
            heap_kind: resize.heap_kind,
            freed_after_heap_release: false,
            address: resize.new_address,
            size: resize.new_size,
            alignment: resize.alignment,
        },
        old_address: resize.old_address,
        resize: Some(ResizeInput {
            old_address: resize.old_address,
            old_size: resize.old_size,
        }),
    }
}

fn source_lifetime_id(index: usize) -> u64 {
    u64::try_from(index).unwrap_or(u64::MAX).saturating_add(1)
}

fn remove_keys(pending: &mut HashMap<CorrelationKey, u64>, lifetime: &LifetimeBuilder, identity: u64) {
    for key in lifetime.keys {
        if pending.get(&key) == Some(&identity) {
            pending.remove(&key);
        }
    }
}

fn summary(records: &[Arc<Record>], lifetimes: &[Lifetime]) -> Summary {
    let mut summary = Summary {
        records: u64::try_from(records.len()).unwrap_or(u64::MAX),
        lifetimes: u64::try_from(lifetimes.len()).unwrap_or(u64::MAX),
        ..Summary::default()
    };
    for record in records {
        match record.operation {
            Operation::Allocation => {
                summary.allocations = summary.allocations.saturating_add(1);
                summary.allocated_bytes = summary.allocated_bytes.saturating_add(record.size);
            }
            Operation::Reallocation => summary.reallocations = summary.reallocations.saturating_add(1),
            Operation::Deallocation => summary.deallocations = summary.deallocations.saturating_add(1),
            _ => {}
        }
    }
    summary.live_bytes = lifetimes
        .iter()
        .filter(|lifetime| !lifetime.deallocated)
        .fold(0_u64, |total, lifetime| total.saturating_add(lifetime.final_size));
    summary
}

fn hotspots(records: &[Arc<Record>], lifetimes: &[Lifetime]) -> Box<[Hotspot]> {
    let lifetime_by_id = lifetimes
        .iter()
        .map(|lifetime| (lifetime.id.get(), lifetime))
        .collect::<HashMap<_, _>>();
    let mut groups = BTreeMap::<Option<StackId>, Hotspot>::new();
    for record in records.iter().filter(|record| record.operation == Operation::Allocation) {
        let group = groups.entry(record.stack_id.clone()).or_insert_with(|| Hotspot {
            stack_id: record.stack_id.clone(),
            allocations: 0,
            allocated_bytes: 0,
            maximum_bytes: 0,
            live_allocations: 0,
            live_bytes: 0,
        });
        group.allocations = group.allocations.saturating_add(1);
        group.allocated_bytes = group.allocated_bytes.saturating_add(record.size);
        group.maximum_bytes = group.maximum_bytes.max(record.size);
        if let Some(lifetime) = lifetime_by_id
            .get(&record.lifetime_id.get())
            .filter(|lifetime| !lifetime.deallocated)
        {
            group.live_allocations = group.live_allocations.saturating_add(1);
            group.live_bytes = group.live_bytes.saturating_add(lifetime.final_size);
        }
    }
    groups.into_values().collect::<Vec<_>>().into_boxed_slice()
}

fn owners(logs: &[ThreadLog], lifetimes: &[Lifetime]) -> Box<[Owner]> {
    let mut histograms = logs
        .iter()
        .map(|log| (log.thread_id, (vec![0_u64; 65], vec![0_u64; 65])))
        .collect::<BTreeMap<_, _>>();
    for lifetime in lifetimes.iter().filter(|lifetime| lifetime.allocation_recorded) {
        let Some(origin) = lifetime.records.iter().find(|record| record.operation == Operation::Allocation) else {
            continue;
        };
        let (allocated, live) = histograms
            .entry(lifetime.origin_thread_id)
            .or_insert_with(|| (vec![0_u64; 65], vec![0_u64; 65]));
        allocated[size_bucket(origin.size)] = allocated[size_bucket(origin.size)].saturating_add(1);
        if !lifetime.deallocated {
            live[size_bucket(lifetime.final_size)] = live[size_bucket(lifetime.final_size)].saturating_add(1);
        }
    }
    histograms
        .into_iter()
        .map(|(thread_id, (allocated_histogram, live_histogram))| Owner {
            thread_id,
            allocated_histogram: allocated_histogram.into_boxed_slice(),
            live_histogram: live_histogram.into_boxed_slice(),
        })
        .collect::<Vec<_>>()
        .into_boxed_slice()
}

fn size_bucket(size: u64) -> usize {
    (u64::BITS - size.leading_zeros()) as usize
}

impl Model {
    /// Returns allocation-domain totals.
    #[must_use]
    pub const fn summary(&self) -> &Summary {
        &self.summary
    }

    /// Finds one allocation record by its original source event identity.
    #[must_use]
    pub fn record(&self, event_id: &EventId) -> Option<&Record> {
        self.records
            .binary_search_by_key(&event_id.get(), |record| record.event_id.get())
            .ok()
            .map(|index| self.records[index].as_ref())
    }

    /// Iterates records in original source order.
    #[must_use]
    pub fn records(&self) -> impl ExactSizeIterator<Item = &Record> {
        self.records.iter().map(Arc::as_ref)
    }

    /// Returns canonical lifetimes in origin identity order.
    #[must_use]
    pub fn lifetimes(&self) -> &[Lifetime] {
        &self.lifetimes
    }

    /// Returns allocation-origin stack groups in raw stack identity order.
    #[must_use]
    pub fn hotspots(&self) -> &[Hotspot] {
        &self.hotspots
    }

    /// Returns per-recorder allocation ownership summaries.
    #[must_use]
    pub fn owners(&self) -> &[Owner] {
        &self.owners
    }

    /// Finds one canonical lifetime.
    #[must_use]
    pub fn lifetime(&self, id: &LifetimeId) -> Option<&Lifetime> {
        self.lifetimes
            .binary_search_by_key(&id.get(), |lifetime| lifetime.id.get())
            .ok()
            .map(|index| &self.lifetimes[index])
    }
}

impl Record {
    /// Returns the original source event identity.
    #[must_use]
    pub fn event_id(&self) -> EventId {
        self.event_id.clone()
    }

    /// Returns the canonical allocation lifetime identity.
    #[must_use]
    pub fn lifetime_id(&self) -> LifetimeId {
        self.lifetime_id.clone()
    }

    /// Returns the allocation operation.
    #[must_use]
    pub const fn operation(&self) -> Operation {
        self.operation
    }

    /// Returns the recorder thread that owns the sequence number.
    #[must_use]
    pub const fn recorder_thread_id(&self) -> ThreadId {
        self.recorder_thread_id
    }

    /// Returns the producer-correlated actor thread.
    #[must_use]
    pub const fn actor_thread_id(&self) -> ThreadId {
        self.actor_thread_id
    }

    /// Returns the producer-correlated actor name, when known.
    #[must_use]
    pub fn actor_name(&self) -> Option<&str> {
        self.actor_name.as_deref()
    }

    /// Returns the recorder-local sequence number.
    #[must_use]
    pub const fn sequence(&self) -> EventSequence {
        self.sequence
    }

    /// Returns the current address after this operation.
    #[must_use]
    pub const fn address(&self) -> Address {
        self.address
    }

    /// Returns the previous address for a resize.
    #[must_use]
    pub const fn previous_address(&self) -> Option<Address> {
        self.previous_address
    }

    /// Returns the current requested size after this operation.
    #[must_use]
    pub const fn size(&self) -> u64 {
        self.size
    }

    /// Returns the requested allocation alignment.
    #[must_use]
    pub const fn alignment(&self) -> u64 {
        self.alignment
    }

    /// Returns the previous requested size for a resize.
    #[must_use]
    pub const fn previous_size(&self) -> Option<u64> {
        self.previous_size
    }

    /// Returns the final retained size for the complete lifetime.
    #[must_use]
    pub const fn final_size(&self) -> u64 {
        self.final_size
    }

    /// Returns whether the complete capture retains an allocation origin.
    #[must_use]
    pub const fn allocation_recorded(&self) -> bool {
        self.allocation_recorded
    }

    /// Returns whether the complete capture retains a deallocation.
    #[must_use]
    pub const fn deallocated(&self) -> bool {
        self.deallocated
    }

    /// Returns the exact raw stack identity, when present.
    #[must_use]
    pub fn stack_id(&self) -> Option<StackId> {
        self.stack_id.clone()
    }

    /// Returns the allocator heap identity.
    #[must_use]
    pub const fn heap_id(&self) -> HeapId {
        self.heap_id
    }

    /// Returns the allocator heap kind.
    #[must_use]
    pub const fn heap_kind(&self) -> HeapKind {
        self.heap_kind
    }

    /// Returns whether a bump heap was released before this free.
    #[must_use]
    pub const fn freed_after_heap_release(&self) -> bool {
        self.freed_after_heap_release
    }
}

impl Lifetime {
    /// Returns the canonical lifetime identity.
    #[must_use]
    pub fn id(&self) -> LifetimeId {
        self.id.clone()
    }

    /// Returns the retained origin event.
    #[must_use]
    pub fn origin_event_id(&self) -> EventId {
        self.origin_event_id.clone()
    }

    /// Returns the recorder thread that owns the retained origin.
    #[must_use]
    pub const fn origin_thread_id(&self) -> ThreadId {
        self.origin_thread_id
    }

    /// Returns whether the retained origin is an allocation event.
    #[must_use]
    pub const fn allocation_recorded(&self) -> bool {
        self.allocation_recorded
    }

    /// Returns whether the complete capture retains a deallocation.
    #[must_use]
    pub const fn deallocated(&self) -> bool {
        self.deallocated
    }

    /// Returns the final retained requested size.
    #[must_use]
    pub const fn final_size(&self) -> u64 {
        self.final_size
    }

    /// Iterates records in original source order without identity lookups.
    #[must_use]
    pub fn records(&self) -> impl ExactSizeIterator<Item = &Record> {
        self.records.iter().map(Arc::as_ref)
    }
}

impl Hotspot {
    /// Returns the exact raw stack identity, including the no-stack group.
    #[must_use]
    pub fn stack_id(&self) -> Option<StackId> {
        self.stack_id.clone()
    }

    /// Returns allocation origins in this group.
    #[must_use]
    pub const fn allocations(&self) -> u64 {
        self.allocations
    }

    /// Returns allocated bytes with saturation at [`u64::MAX`].
    #[must_use]
    pub const fn allocated_bytes(&self) -> u64 {
        self.allocated_bytes
    }

    /// Returns the largest allocation origin.
    #[must_use]
    pub const fn maximum_bytes(&self) -> u64 {
        self.maximum_bytes
    }

    /// Returns allocation origins whose retained lifetime has no retained free.
    #[must_use]
    pub const fn live_allocations(&self) -> u64 {
        self.live_allocations
    }

    /// Returns final bytes without a retained free for this stack group.
    #[must_use]
    pub const fn live_bytes(&self) -> u64 {
        self.live_bytes
    }
}

impl Owner {
    /// Returns the recorder thread identity.
    #[must_use]
    pub const fn thread_id(&self) -> ThreadId {
        self.thread_id
    }

    /// Returns allocation-origin counts by size bucket.
    #[must_use]
    pub fn allocated_histogram(&self) -> &[u64] {
        &self.allocated_histogram
    }

    /// Returns retained no-free lifetime counts by final-size bucket.
    #[must_use]
    pub fn live_histogram(&self) -> &[u64] {
        &self.live_histogram
    }
}

impl std::fmt::Debug for Model {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Model").field("summary", &self.summary).finish_non_exhaustive()
    }
}

impl std::fmt::Debug for Record {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Record")
            .field("event_id", &self.event_id)
            .field("lifetime_id", &self.lifetime_id)
            .field("operation", &self.operation)
            .finish_non_exhaustive()
    }
}

impl std::fmt::Debug for Lifetime {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Lifetime")
            .field("id", &self.id)
            .field("origin_event_id", &self.origin_event_id)
            .field("records", &self.records.len())
            .finish_non_exhaustive()
    }
}

impl std::fmt::Debug for Hotspot {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Hotspot")
            .field("stack_id", &self.stack_id)
            .field("allocations", &self.allocations)
            .finish_non_exhaustive()
    }
}

impl std::fmt::Debug for Owner {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Owner").field("thread_id", &self.thread_id).finish_non_exhaustive()
    }
}
