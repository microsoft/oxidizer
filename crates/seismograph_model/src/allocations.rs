// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Canonical allocation lifetimes, records, owners, and stack groups.

use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;

use seismograph::Location;
use seismograph::recorder::alloc::{Allocation, AllocationId, HeapId, HeapKind, Reallocation};
use seismograph::recorder::event::{Address, EventKind, EventPayload, EventSequence};
use seismograph::recorder::thread::{ThreadId, ThreadLog};

use crate::build::{EventObservation, EventObserver};
use crate::capture::Storage;
use crate::operations::Operation;
use crate::{CallSite, EventId, StackId};

type CorrelationKey = (AllocationId, Address);

/// Capture-scoped identity of one correlated allocation lifetime.
#[derive(Clone, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct LifetimeId(u64);

impl LifetimeId {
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
    actor_name: Option<Arc<str>>,
    sequence: EventSequence,
    address: Address,
    previous_address: Option<Address>,
    size: u64,
    alignment: u64,
    previous_size: Option<u64>,
    final_size: u64,
    allocation_recorded: bool,
    deallocated: bool,
    call_site: CallSite,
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

/// Allocation-origin records grouped by call-site identity.
pub struct Hotspot {
    call_site: CallSite,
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
    id: u64,
    origin_index: usize,
    origin_thread_id: ThreadId,
    allocation_recorded: bool,
    keys: [CorrelationKey; 2],
    resized_size: Option<u64>,
    origin_size: u64,
    deallocated: bool,
    record_count: usize,
}

struct ProjectedRecord {
    index: usize,
    lifetime_index: usize,
    operation: Operation,
    recorder_thread_id: ThreadId,
    actor_thread_id: ThreadId,
    sequence: EventSequence,
    address: Address,
    previous_address: Option<Address>,
    size: u64,
    alignment: u64,
    previous_size: Option<u64>,
    call_site: CallSite,
    heap_id: HeapId,
    heap_kind: HeapKind,
    freed_after_heap_release: bool,
}

impl Builder {
    pub(crate) const fn new() -> Self {
        Self { event_indices: Vec::new() }
    }

    pub(crate) fn finish(self, storage: &Arc<Storage>) -> Model {
        let mut chronological = self.event_indices;
        chronological.sort_by_key(|&index| {
            let event = &storage.events[index];
            (event.timestamp.ticks(), event.thread_id.get(), event.sequence.get(), index)
        });

        // #[gamma::skip(arith.div_to_mul, arith.div_to_rem, literal.int_decrement, literal.int_increment, tag = "equivalent", reason = "These divisions only provide allocation capacity hints; they do not affect retained records or lifetime correlation.")]
        let mut pending = HashMap::<CorrelationKey, usize>::with_capacity(chronological.len() / 2);
        // #[gamma::skip(arith.div_to_mul, arith.div_to_rem, literal.int_decrement, literal.int_increment, tag = "equivalent", reason = "These divisions only provide allocation capacity hints; they do not affect retained records or lifetime correlation.")]
        let mut lifetime_by_id = HashMap::<u64, usize>::with_capacity(chronological.len() / 2);
        // #[gamma::skip(arith.div_to_mul, arith.div_to_rem, literal.int_decrement, literal.int_increment, tag = "equivalent", reason = "These divisions only provide allocation capacity hints; they do not affect retained records or lifetime correlation.")]
        let mut lifetime_builders = Vec::<LifetimeBuilder>::with_capacity(chronological.len() / 2);
        let mut projected = Vec::with_capacity(chronological.len());
        let recorder_names = storage
            .thread_logs
            .iter()
            .filter(|thread| !thread.name.is_empty())
            .map(|thread| (thread.thread_id, thread.name.as_str()))
            .collect::<HashMap<_, _>>();
        let mut actor_names = HashMap::<ThreadId, Arc<str>>::with_capacity(storage.thread_logs.len());

        for index in chronological {
            let event = &storage.events[index];
            let Some(input) = allocation_input(event.kind, event.payload) else {
                continue;
            };
            let old_key = (input.allocation.allocation_id, input.old_address);
            let id = source_lifetime_id(index);
            let allocation_recorded = event.kind == EventKind::Allocation;
            let existing = if allocation_recorded {
                None
            } else {
                pending.get(&old_key).or_else(|| lifetime_by_id.get(&id)).copied()
            };
            let lifetime_index = existing.unwrap_or_else(|| {
                let lifetime_index = lifetime_builders.len();
                lifetime_builders.push(LifetimeBuilder {
                    id,
                    origin_index: index,
                    origin_thread_id: event.thread_id,
                    allocation_recorded,
                    keys: [old_key; 2],
                    resized_size: None,
                    origin_size: input.allocation.size,
                    deallocated: false,
                    // #[gamma::skip(literal.int_increment, tag = "equivalent", reason = "record_count is used only as a Vec capacity hint when the already determined records are grouped.")]
                    record_count: 0,
                });
                // #[gamma::skip(expr.decrement, expr.increment, stmt.delete_call, tag = "equivalent", reason = "Each source event index is unique, so a later event's source-derived ID can never equal an earlier lifetime origin ID; this insertion and its key/index values cannot correlate a distinct event.")]
                lifetime_by_id.insert(id, lifetime_index);
                lifetime_index
            });
            let lifetime = &mut lifetime_builders[lifetime_index];
            remove_keys(&mut pending, lifetime, lifetime_index);
            if event.kind == EventKind::Deallocation {
                lifetime.deallocated = true;
            } else if input.resize.is_some() {
                // #[gamma::skip(collection.reverse_array, tag = "equivalent", reason = "Both correlation keys are inserted with the same lifetime index, so reversing their temporary order cannot change the pending map.")]
                lifetime.keys = [
                    (input.allocation.allocation_id, input.allocation.address),
                    (AllocationId::new(input.allocation.address.get()), input.allocation.address),
                ];
                lifetime.resized_size = Some(input.allocation.size);
                for key in lifetime.keys {
                    pending.insert(key, lifetime_index);
                }
            } else {
                pending.insert(old_key, lifetime_index);
            }
            // #[gamma::skip(stmt.delete_assign, literal.int_decrement, literal.int_increment, tag = "equivalent", reason = "record_count is used only as a Vec capacity hint when the already determined records are grouped.")]
            lifetime.record_count += 1;

            let actor_thread_id = if input.allocation.event_thread_id.get() == 0 {
                event.thread_id
            } else {
                ThreadId::new(input.allocation.event_thread_id.get())
            };
            if let Some(name) = recorder_names.get(&event.thread_id)
                && actor_names.get(&actor_thread_id).is_none_or(|current| current.as_ref() != *name)
            {
                actor_names.insert(actor_thread_id, Arc::<str>::from(*name));
            }
            projected.push(ProjectedRecord {
                index,
                lifetime_index,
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
                call_site: event.call_site.clone(),
                heap_id: input.allocation.heap_id,
                heap_kind: input.allocation.heap_kind,
                freed_after_heap_release: input.allocation.freed_after_heap_release,
            });
        }

        Model::from_projected_records(projected, lifetime_builders, &actor_names, &storage.thread_logs)
    }

    pub(crate) fn finish_selected(self, storage: &Arc<Storage>, full: &Model) -> Model {
        let mut records = Vec::with_capacity(self.event_indices.len());
        let mut position = 0;
        for index in self.event_indices {
            let event_id = u64::try_from(index).unwrap_or(
                // #[gamma::skip(expr.decrement, tag = "unreachable", reason = "usize is at most 64 bits on every Rust target, so this conversion fallback cannot execute.")]
                u64::MAX,
            );
            // #[gamma::skip(cond.negate, tag = "timeout", reason = "Negating this merge condition keeps it true after position reaches the end, where short-circuiting avoids indexing and the loop increments forever.")]
            while position < full.records.len() && full.records[position].event_id.get() < event_id {
                // #[gamma::skip(literal.int_decrement, stmt.delete_assign, tag = "timeout", reason = "Without a positive increment, a selected event after the current full record can never advance the merge cursor and the loop necessarily fails to terminate.")]
                position += 1;
            }
            if full.records.get(position).is_some_and(|record| record.event_id.get() == event_id) {
                records.push(Arc::clone(&full.records[position]));
            }
        }

        // #[gamma::skip(arith.div_to_mul, arith.div_to_rem, literal.int_decrement, literal.int_increment, tag = "equivalent", reason = "This division only provides a HashMap capacity hint; it does not affect selected lifetime contents.")]
        let mut selected_by_lifetime = HashMap::<u64, Vec<Arc<Record>>>::with_capacity(records.len() / 2);
        for record in &records {
            selected_by_lifetime
                .entry(record.lifetime_id.get())
                .or_default()
                .push(Arc::clone(record));
        }
        let lifetimes = full
            .lifetimes
            .iter()
            .filter_map(|full_lifetime| {
                let records = selected_by_lifetime.remove(&full_lifetime.id.get())?;
                Some(Lifetime {
                    id: full_lifetime.id.clone(),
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
        let hotspots = hotspots(&records);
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
        // #[gamma::skip(cond.always_true, tag = "equivalent", reason = "finish revalidates every retained index with allocation_input and discards every non-allocation kind or malformed payload.")]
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
        allocation: Allocation::new(
            resize.allocation_id,
            seismograph::recorder::alloc::EventThreadId::new(0),
            resize.heap_id,
            resize.heap_kind,
            resize.new_address,
        )
        .size(resize.new_size)
        .alignment(resize.alignment),
        old_address: resize.old_address,
        resize: Some(ResizeInput {
            old_address: resize.old_address,
            old_size: resize.old_size,
        }),
    }
}

fn source_lifetime_id(index: usize) -> u64 {
    u64::try_from(index)
        .unwrap_or(
            // #[gamma::skip(expr.decrement, tag = "unreachable", reason = "usize is at most 64 bits on every Rust target, so this conversion fallback cannot execute.")]
            u64::MAX,
        )
        .saturating_add(1)
}

fn remove_keys(pending: &mut HashMap<CorrelationKey, usize>, lifetime: &LifetimeBuilder, identity: usize) {
    for key in lifetime.keys {
        if pending.get(&key) == Some(&identity) {
            pending.remove(&key);
        }
    }
}

fn summary(records: &[Arc<Record>], lifetimes: &[Lifetime]) -> Summary {
    let mut summary = Summary {
        records: u64::try_from(records.len()).unwrap_or(
            // #[gamma::skip(expr.decrement, tag = "unreachable", reason = "usize is at most 64 bits on every Rust target, so this conversion fallback cannot execute.")]
            u64::MAX,
        ),
        lifetimes: u64::try_from(lifetimes.len()).unwrap_or(
            // #[gamma::skip(expr.decrement, tag = "unreachable", reason = "usize is at most 64 bits on every Rust target, so this conversion fallback cannot execute.")]
            u64::MAX,
        ),
        ..Summary::default()
    };
    for record in records {
        summary.allocations = summary
            .allocations
            .saturating_add(u64::from(record.operation == Operation::Allocation));
        summary.reallocations = summary
            .reallocations
            .saturating_add(u64::from(record.operation == Operation::Reallocation));
        summary.deallocations = summary
            .deallocations
            .saturating_add(u64::from(record.operation == Operation::Deallocation));
        summary.allocated_bytes = summary
            .allocated_bytes
            .saturating_add(record.size.saturating_mul(u64::from(record.operation == Operation::Allocation)));
    }
    summary.live_bytes = lifetimes
        .iter()
        .filter(|lifetime| !lifetime.deallocated)
        .fold(0_u64, |total, lifetime| total.saturating_add(lifetime.final_size));
    summary
}

fn hotspots(records: &[Arc<Record>]) -> Box<[Hotspot]> {
    let mut groups = BTreeMap::<CallSite, Hotspot>::new();
    for record in records.iter().filter(|record| record.operation == Operation::Allocation) {
        let group = groups.entry(record.call_site.clone()).or_insert_with(|| Hotspot {
            call_site: record.call_site.clone(),
            allocations: 0,
            allocated_bytes: 0,
            maximum_bytes: 0,
            live_allocations: 0,
            live_bytes: 0,
        });
        group.call_site.merge_location(record.call_site.location());
        group.allocations = group.allocations.saturating_add(1);
        group.allocated_bytes = group.allocated_bytes.saturating_add(record.size);
        group.maximum_bytes = group.maximum_bytes.max(record.size);
        if !record.deallocated {
            group.live_allocations = group.live_allocations.saturating_add(1);
            group.live_bytes = group.live_bytes.saturating_add(record.final_size);
        }
    }
    groups.into_values().collect::<Vec<_>>().into_boxed_slice()
}

fn owners(logs: &[ThreadLog], lifetimes: &[Lifetime]) -> Box<[Owner]> {
    let mut histograms = logs
        .iter()
        .map(|log| (log.thread_id, (vec![0_u64; 65], vec![0_u64; 65])))
        .collect::<BTreeMap<_, _>>();
    // #[gamma::skip(iter.remove_filter, tag = "equivalent", reason = "A lifetime without an allocation origin cannot contain a record whose operation is Allocation, so the immediately following find rejects the same lifetimes.")]
    for lifetime in lifetimes.iter().filter(|lifetime| lifetime.allocation_recorded) {
        let Some(origin) = lifetime.records.iter().find(|record| record.operation == Operation::Allocation) else {
            // #[gamma::skip(loop.continue_to_break, tag = "unreachable", reason = "The loop filters for allocation_recorded, an invariant set only when the lifetime contains its allocation-origin record, so this fallback cannot execute.")]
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
    fn from_projected_records(
        mut projected: Vec<ProjectedRecord>,
        lifetime_builders: Vec<LifetimeBuilder>,
        actor_names: &HashMap<ThreadId, Arc<str>>,
        thread_logs: &[ThreadLog],
    ) -> Self {
        projected.sort_unstable_by_key(|record| record.index);
        let mut lifetime_records = lifetime_builders
            .iter()
            .map(|lifetime| Vec::with_capacity(lifetime.record_count))
            .collect::<Vec<_>>();
        let mut records = Vec::with_capacity(projected.len());
        for projected in projected {
            let lifetime = &lifetime_builders[projected.lifetime_index];
            let record = Arc::new(Record {
                event_id: EventId::from_index(projected.index)
                    .expect("allocation source positions were validated while capture storage was built"),
                lifetime_id: LifetimeId(lifetime.id),
                operation: projected.operation,
                recorder_thread_id: projected.recorder_thread_id,
                actor_thread_id: projected.actor_thread_id,
                actor_name: actor_names.get(&projected.actor_thread_id).cloned(),
                sequence: projected.sequence,
                address: projected.address,
                previous_address: projected.previous_address,
                size: projected.size,
                alignment: projected.alignment,
                previous_size: projected.previous_size,
                final_size: lifetime.resized_size.unwrap_or(lifetime.origin_size),
                allocation_recorded: lifetime.allocation_recorded,
                deallocated: lifetime.deallocated,
                call_site: projected.call_site,
                heap_id: projected.heap_id,
                heap_kind: projected.heap_kind,
                freed_after_heap_release: projected.freed_after_heap_release,
            });
            lifetime_records[projected.lifetime_index].push(Arc::clone(&record));
            records.push(record);
        }
        let mut lifetime_builders = lifetime_builders.into_iter().zip(lifetime_records).collect::<Vec<_>>();
        lifetime_builders.sort_unstable_by_key(|(lifetime, _)| lifetime.id);
        let lifetimes = lifetime_builders
            .into_iter()
            .map(|(lifetime, records)| Lifetime {
                id: LifetimeId(lifetime.id),
                origin_event_id: EventId::from_index(lifetime.origin_index)
                    .expect("allocation source positions were validated while capture storage was built"),
                origin_thread_id: lifetime.origin_thread_id,
                allocation_recorded: lifetime.allocation_recorded,
                deallocated: lifetime.deallocated,
                final_size: lifetime.resized_size.unwrap_or(lifetime.origin_size),
                records: records.into_boxed_slice(),
            })
            .collect::<Vec<_>>()
            .into_boxed_slice();
        let hotspots = hotspots(&records);
        let owners = owners(thread_logs, &lifetimes);
        let summary = summary(&records, &lifetimes);
        Self {
            summary,
            records: records.into_boxed_slice(),
            lifetimes,
            hotspots,
            owners,
        }
    }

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

    /// Returns the unified call-site identity for this record.
    #[must_use]
    pub const fn call_site(&self) -> &CallSite {
        &self.call_site
    }

    /// Returns the exact raw stack identity, when present.
    #[must_use]
    pub fn stack_id(&self) -> Option<StackId> {
        self.call_site.stack_id()
    }

    /// Returns the recorded source location, when captured.
    #[must_use]
    pub fn location(&self) -> Option<&Location> {
        self.call_site.location()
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
    /// Returns the unified call-site identity for this group.
    #[must_use]
    pub const fn call_site(&self) -> &CallSite {
        &self.call_site
    }

    /// Returns the exact raw stack identity, including the no-stack group.
    #[must_use]
    pub fn stack_id(&self) -> Option<StackId> {
        self.call_site.stack_id()
    }

    /// Returns the recorded source location for this group, when captured.
    #[must_use]
    pub fn location(&self) -> Option<&Location> {
        self.call_site.location()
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
            .field("call_site", &self.call_site)
            .field("allocations", &self.allocations)
            .finish_non_exhaustive()
    }
}

impl std::fmt::Debug for Owner {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Owner").field("thread_id", &self.thread_id).finish_non_exhaustive()
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;
    use std::sync::Arc;

    use seismograph::recorder::alloc::{AllocationId, HeapId, HeapKind};
    use seismograph::recorder::event::{Address, EventSequence};
    use seismograph::recorder::thread::ThreadId;

    use super::{Lifetime, LifetimeBuilder, LifetimeId, Record, hotspots, owners, remove_keys, size_bucket};
    use crate::operations::Operation;
    use crate::{CallSite, EventId, StackId};

    fn record(index: usize, operation: Operation, size: u64, final_size: u64, deallocated: bool) -> Arc<Record> {
        Arc::new(Record {
            event_id: EventId::from_index(index).unwrap(),
            lifetime_id: LifetimeId(u64::try_from(index).unwrap() + 1),
            operation,
            recorder_thread_id: ThreadId::new(1),
            actor_thread_id: ThreadId::new(1),
            actor_name: None,
            sequence: EventSequence::new(u64::try_from(index).unwrap()),
            address: Address::new(u64::try_from(index).unwrap() + 1),
            previous_address: None,
            size,
            alignment: 8,
            previous_size: None,
            final_size,
            allocation_recorded: operation == Operation::Allocation,
            deallocated,
            call_site: CallSite::unknown(),
            heap_id: HeapId::new(1),
            heap_kind: HeapKind::General,
            freed_after_heap_release: false,
        })
    }

    #[test]
    fn size_buckets_cover_zero_powers_and_the_maximum() {
        assert_eq!([0, 1, 2, 8, 16, u64::MAX].map(size_bucket), [0, 1, 2, 4, 5, 64]);
    }

    #[test]
    fn removing_lifetime_keys_preserves_keys_reassigned_to_another_lifetime() {
        let first = (AllocationId::new(1), Address::new(10));
        let reassigned = (AllocationId::new(2), Address::new(20));
        let lifetime = LifetimeBuilder {
            id: 1,
            origin_index: 0,
            origin_thread_id: ThreadId::new(1),
            allocation_recorded: true,
            keys: [first, reassigned],
            resized_size: None,
            origin_size: 1,
            deallocated: false,
            record_count: 0,
        };
        let mut pending = HashMap::from([(first, 3), (reassigned, 4)]);
        remove_keys(&mut pending, &lifetime, 3);
        assert!(!pending.contains_key(&first));
        assert_eq!(pending.get(&reassigned), Some(&4));
    }

    #[test]
    fn hotspot_and_owner_helpers_count_from_zero_and_skip_missing_origins() {
        let first = record(0, Operation::Allocation, 8, 8, false);
        let second = record(1, Operation::Allocation, 16, 16, true);
        let mut zero = record(2, Operation::Allocation, 0, 0, false);
        Arc::get_mut(&mut zero).unwrap().call_site = CallSite::from_stack(StackId::from_index(0).unwrap());
        let groups = hotspots(&[Arc::clone(&first), Arc::clone(&second), zero]);
        assert_eq!(groups.len(), 2);
        let populated = groups.iter().find(|group| group.stack_id().is_none()).unwrap();
        assert_eq!(
            (
                populated.allocations(),
                populated.allocated_bytes(),
                populated.maximum_bytes(),
                populated.live_allocations(),
                populated.live_bytes(),
            ),
            (2, 24, 16, 1, 8)
        );
        let zero = groups.iter().find(|group| group.stack_id().is_some()).unwrap();
        assert_eq!((zero.allocations(), zero.maximum_bytes()), (1, 0));

        let missing = record(3, Operation::Deallocation, 4, 4, true);
        let same_bucket = record(4, Operation::Allocation, 8, 8, false);
        let lifetimes = [
            Lifetime {
                id: LifetimeId(4),
                origin_event_id: missing.event_id(),
                origin_thread_id: ThreadId::new(1),
                allocation_recorded: false,
                deallocated: true,
                final_size: 4,
                records: vec![missing].into_boxed_slice(),
            },
            Lifetime {
                id: LifetimeId(1),
                origin_event_id: first.event_id(),
                origin_thread_id: ThreadId::new(1),
                allocation_recorded: true,
                deallocated: false,
                final_size: 8,
                records: vec![first].into_boxed_slice(),
            },
            Lifetime {
                id: LifetimeId(5),
                origin_event_id: same_bucket.event_id(),
                origin_thread_id: ThreadId::new(1),
                allocation_recorded: true,
                deallocated: false,
                final_size: 8,
                records: vec![same_bucket].into_boxed_slice(),
            },
        ];
        let owners = owners(&[], &lifetimes);
        assert_eq!(owners.len(), 1);
        assert_eq!(owners[0].allocated_histogram()[4], 2);
        assert_eq!(owners[0].live_histogram()[4], 2);
    }
}
