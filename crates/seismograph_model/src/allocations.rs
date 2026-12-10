// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Canonical allocation lifetimes, records, owners, and stack groups.

use std::sync::Arc;

use foldhash::{HashMap, HashMapExt};
use seismograph::recorder::alloc::{Allocation, AllocationId, HeapId, HeapKind, Reallocation};
use seismograph::recorder::event::{Address, EventKind, EventPayload, EventSequence};
use seismograph::recorder::thread::{ThreadId, ThreadLog};

use crate::capture::Storage;
use crate::operations::Operation;
use crate::{CallSite, EventId};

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
    records: RecordStorage,
    lifetimes: Box<[Lifetime]>,
    hotspots: Box<[Hotspot]>,
    owners: Box<[Owner]>,
}

enum RecordStorage {
    All(Arc<Vec<Record>>),
    Selected { all: Arc<Vec<Record>>, indices: Vec<u32> },
}

impl RecordStorage {
    fn all_slice(&self) -> &Arc<Vec<Record>> {
        match self {
            Self::All(all) | Self::Selected { all, .. } => all,
        }
    }

    fn iter(&self) -> RecordsIter<'_> {
        match self {
            Self::All(all) => RecordsIter::All(all.iter()),
            Self::Selected { all, indices } => RecordsIter::Selected {
                all: all.as_slice(),
                indices: indices.iter(),
            },
        }
    }

    fn record(&self, event_id: &EventId) -> Option<&Record> {
        let target = event_id.get();
        match self {
            Self::All(all) => all
                .binary_search_by_key(&target, |record| record.event_id.get())
                .ok()
                .map(|index| &all[index]),
            Self::Selected { all, indices } => indices
                .binary_search_by_key(&target, |&index| {
                    all[usize::try_from(index).expect("u32 fits in usize")].event_id.get()
                })
                .ok()
                .map(|position| &all[usize::try_from(indices[position]).expect("u32 fits in usize")]),
        }
    }
}

enum RecordsIter<'a> {
    All(std::slice::Iter<'a, Record>),
    Selected {
        all: &'a [Record],
        indices: std::slice::Iter<'a, u32>,
    },
}

impl<'a> Iterator for RecordsIter<'a> {
    type Item = &'a Record;

    fn next(&mut self) -> Option<Self::Item> {
        match self {
            Self::All(iter) => iter.next(),
            Self::Selected { all, indices } => indices
                .next()
                .map(|&index| &all[usize::try_from(index).expect("u32 fits in usize")]),
        }
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        let len = self.len();
        (len, Some(len))
    }
}

impl ExactSizeIterator for RecordsIter<'_> {
    fn len(&self) -> usize {
        match self {
            Self::All(iter) => iter.len(),
            Self::Selected { indices, .. } => indices.len(),
        }
    }
}

enum LifetimeRecordIndices {
    One(u32),
    Two([u32; 2]),
    Many(Box<[u32]>),
}

impl LifetimeRecordIndices {
    fn as_slice(&self) -> &[u32] {
        match self {
            Self::One(index) => std::slice::from_ref(index),
            Self::Two(indices) => indices.as_slice(),
            Self::Many(indices) => indices,
        }
    }

    fn len(&self) -> usize {
        self.as_slice().len()
    }
}

enum LifetimeRecordBuilder {
    One(u32),
    Two([u32; 2]),
    Many(Vec<u32>),
}

impl LifetimeRecordBuilder {
    fn push(slot: &mut Option<Self>, index: u32) {
        match slot {
            None => *slot = Some(Self::One(index)),
            Some(Self::One(first)) => *slot = Some(Self::Two([*first, index])),
            Some(Self::Two([first, second])) => *slot = Some(Self::Many(vec![*first, *second, index])),
            Some(Self::Many(indices)) => indices.push(index),
        }
    }

    fn finish(self) -> LifetimeRecordIndices {
        match self {
            Self::One(index) => LifetimeRecordIndices::One(index),
            Self::Two(indices) => LifetimeRecordIndices::Two(indices),
            Self::Many(indices) => LifetimeRecordIndices::Many(indices.into_boxed_slice()),
        }
    }
}

/// One retained allocation, resize, or deallocation operation.
pub struct Record {
    event_id: EventId,
    lifetime_id: LifetimeId,
    lifetime_index: u32,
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
    records_chronological: bool,
    final_size: u64,
    storage: Arc<Vec<Record>>,
    records: LifetimeRecordIndices,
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
    event_indices: Vec<u32>,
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
    last_pos: u32,
    chronological_in_source_order: bool,
}

impl Builder {
    pub(crate) const fn new() -> Self {
        Self { event_indices: Vec::new() }
    }

    pub(crate) fn observe_index(&mut self, index: usize) {
        self.event_indices
            .push(u32::try_from(index).expect("retained event count was validated to fit in 32 bits"));
    }

    pub(crate) fn finish(self, storage: &Arc<Storage>) -> Model {
        debug_assert!(self.event_indices.is_sorted());
        let event_count = self.event_indices.len();
        let positions = chronological_positions(&self.event_indices, storage);

        // #[gamma::skip(literal.int_decrement, literal.int_increment, literal.int_to_zero, literal.int_to_one, iter.min_to_max, tag = "equivalent", reason = "This value only provides an initial HashMap capacity hint; it does not affect retained records or lifetime correlation.")]
        let mut pending = HashMap::<CorrelationKey, usize>::with_capacity(event_count.min(4096));
        // #[gamma::skip(arith.div_to_mul, arith.div_to_rem, literal.int_decrement, literal.int_increment, tag = "equivalent", reason = "These divisions only provide allocation capacity hints; they do not affect retained records or lifetime correlation.")]
        let mut lifetime_builders = Vec::<LifetimeBuilder>::with_capacity(event_count / 2);
        let mut lifetime_by_pos = vec![u32::MAX; event_count];
        let recorder_names = storage
            .thread_logs
            .iter()
            .filter(|thread| !thread.name.is_empty())
            .map(|thread| (thread.thread_id, Arc::<str>::from(thread.name.as_str())))
            .collect::<HashMap<_, _>>();
        let mut actor_names = HashMap::<ThreadId, Arc<str>>::with_capacity(recorder_names.len());
        let mut last_actor_pair: Option<(ThreadId, ThreadId)> = None;

        for position in positions {
            let pos = usize::try_from(position).expect("u32 fits in usize");
            let index = usize::try_from(self.event_indices[pos]).expect("u32 fits in usize");
            let event = &storage.events[index];
            let Some(input) = allocation_input(event.kind, event.payload) else {
                continue;
            };
            let old_key = (input.allocation.allocation_id, input.old_address);
            let allocation_recorded = event.kind == EventKind::Allocation;
            let existing = if allocation_recorded { None } else { pending.remove(&old_key) };
            let lifetime_index = if let Some(lifetime_index) = existing {
                let lifetime = &mut lifetime_builders[lifetime_index];
                // #[gamma::skip(cond.always_true, relational.le_to_lt, tag = "equivalent", reason = "chronological_in_source_order is an optimization hint for task_history; marking a lifetime non-chronological only falls back to sorting with identical output.")]
                if position <= lifetime.last_pos {
                    lifetime.chronological_in_source_order = false;
                }
                // #[gamma::skip(stmt.delete_assign, tag = "equivalent", reason = "last_pos only feeds the chronological_in_source_order optimization hint; falling back to sorting produces identical output.")]
                lifetime.last_pos = position;
                // #[gamma::skip(cond.always_true, tag = "equivalent", reason = "When keys[0] == keys[1], old_key was already removed from pending above, so the extra lookup returns None.")]
                if lifetime.keys[0] != lifetime.keys[1] {
                    let other_key = if lifetime.keys[0] == old_key {
                        lifetime.keys[1]
                    } else {
                        lifetime.keys[0]
                    };
                    if pending.get(&other_key) == Some(&lifetime_index) {
                        pending.remove(&other_key);
                    }
                }
                // #[gamma::skip(call_result.default, tag = "equivalent", reason = "update_lifetime_state returns unit; replacing only its return value preserves all state mutations.")]
                update_lifetime_state(lifetime, lifetime_index, event.kind, old_key, &input, &mut pending);
                lifetime_index
            } else {
                let lifetime_index = lifetime_builders.len();
                let mut lifetime = LifetimeBuilder {
                    id: source_lifetime_id(index),
                    origin_index: index,
                    origin_thread_id: event.thread_id,
                    allocation_recorded,
                    keys: [old_key; 2],
                    resized_size: None,
                    origin_size: input.allocation.size,
                    deallocated: false,
                    last_pos: position,
                    // #[gamma::skip(literal.bool_flip, tag = "equivalent", reason = "chronological_in_source_order is an optimization hint for task_history; starting false only falls back to sorting with identical output.")]
                    chronological_in_source_order: true,
                };
                // #[gamma::skip(call_result.default, tag = "equivalent", reason = "update_lifetime_state returns unit; replacing only its return value preserves all state mutations.")]
                update_lifetime_state(&mut lifetime, lifetime_index, event.kind, old_key, &input, &mut pending);
                lifetime_builders.push(lifetime);
                lifetime_index
            };
            lifetime_by_pos[pos] = u32::try_from(lifetime_index).expect("lifetime count cannot exceed validated event count");

            // #[gamma::skip(cond.always_true, tag = "equivalent", reason = "When recorder_names is empty, the inner lookup returns None and inserts nothing into actor_names.")]
            if !recorder_names.is_empty() {
                let actor_thread_id = if input.allocation.event_thread_id.get() == 0 {
                    event.thread_id
                } else {
                    ThreadId::new(input.allocation.event_thread_id.get())
                };
                // #[gamma::skip(cond.always_true, tag = "equivalent", reason = "last_actor_pair is a fast-path cache avoiding repeated map lookups for consecutive events from the same thread pair.")]
                if last_actor_pair != Some((event.thread_id, actor_thread_id)) {
                    // #[gamma::skip(stmt.delete_assign, assign_value.default, option.some_to_none, tag = "equivalent", reason = "last_actor_pair is a fast-path cache; omitting updates only repeats identical map lookups.")]
                    last_actor_pair = Some((event.thread_id, actor_thread_id));
                    if let Some(name) = recorder_names.get(&event.thread_id)
                        && actor_names
                            .get(&actor_thread_id)
                            // #[gamma::skip(logical.and_remove_left, logical.and_remove_right, logical.and_to_or, tag = "equivalent", reason = "Both checks skip redundant clones of an identical thread name; inserting an equal Arc<str> preserves actor_names.")]
                            .is_none_or(|current| !Arc::ptr_eq(current, name) && current.as_ref() != name.as_ref())
                    {
                        actor_names.insert(actor_thread_id, Arc::clone(name));
                    }
                }
            }
        }

        Model::from_correlated(&self.event_indices, &lifetime_by_pos, &lifetime_builders, &actor_names, storage)
    }

    pub(crate) fn finish_selected(self, storage: &Arc<Storage>, full: &Model, record_by_event: &[u32]) -> Model {
        let all = full.records.all_slice();
        let mut selected_indices = Vec::with_capacity(self.event_indices.len());
        let mut lifetime_pairs = Vec::<(u32, u32)>::with_capacity(self.event_indices.len());
        for raw_index in self.event_indices {
            let record_index = record_by_event[usize::try_from(raw_index).expect("u32 fits in usize")];
            if record_index != u32::MAX {
                selected_indices.push(record_index);
                let lifetime_index = all[usize::try_from(record_index).expect("u32 fits in usize")].lifetime_index;
                lifetime_pairs.push((lifetime_index, record_index));
            }
        }

        lifetime_pairs.sort_unstable();
        let mut lifetimes = Vec::new();
        for group in lifetime_pairs.chunk_by(|left, right| left.0 == right.0) {
            let lifetime_index = group[0].0;
            // #[gamma::skip(match_arm.never_matches, tag = "equivalent", reason = "One, Two, and Many are internal storage representations exposing the exact same slice of record indices.")]
            let records = match group {
                [(_, first)] => LifetimeRecordIndices::One(*first),
                [(_, first), (_, second)] => LifetimeRecordIndices::Two([*first, *second]),
                slice => LifetimeRecordIndices::Many(slice.iter().map(|&(_, idx)| idx).collect::<Vec<_>>().into_boxed_slice()),
            };
            let full_lifetime = &full.lifetimes[usize::try_from(lifetime_index).expect("u32 fits in usize")];
            lifetimes.push(Lifetime {
                id: full_lifetime.id.clone(),
                origin_event_id: full_lifetime.origin_event_id.clone(),
                origin_thread_id: full_lifetime.origin_thread_id,
                allocation_recorded: full_lifetime.allocation_recorded,
                deallocated: full_lifetime.deallocated,
                // #[gamma::skip(bool_expr.negate, tag = "equivalent", reason = "Filtered models project task_history from the full capture rather than calling append_allocation_histories, so records_chronological on filtered lifetimes is never read.")]
                records_chronological: full_lifetime.records_chronological,
                final_size: full_lifetime.final_size,
                storage: Arc::clone(all),
                records,
            });
        }
        let lifetimes = lifetimes.into_boxed_slice();
        let records = RecordStorage::Selected {
            all: Arc::clone(all),
            indices: selected_indices,
        };
        let mut hotspot_acc = HotspotAccumulator::new(storage.stacks.len());
        let mut summary = Summary {
            records: u64::try_from(records.iter().len()).unwrap_or(
                // #[gamma::skip(expr.decrement, tag = "unreachable", reason = "usize is at most 64 bits on every Rust target, so this conversion fallback cannot execute.")]
                u64::MAX,
            ),
            lifetimes: u64::try_from(lifetimes.len()).unwrap_or(
                // #[gamma::skip(expr.decrement, tag = "unreachable", reason = "usize is at most 64 bits on every Rust target, so this conversion fallback cannot execute.")]
                u64::MAX,
            ),
            ..Summary::default()
        };
        for record in records.iter() {
            match record.operation {
                Operation::Allocation => {
                    summary.allocations = summary.allocations.saturating_add(1);
                    summary.allocated_bytes = summary.allocated_bytes.saturating_add(record.size);
                    hotspot_acc.observe(record);
                }
                Operation::Reallocation => {
                    summary.reallocations = summary.reallocations.saturating_add(1);
                }
                _ => {
                    summary.deallocations = summary.deallocations.saturating_add(1);
                }
            }
        }
        let mut owner_acc = OwnerAccumulator::new(&storage.thread_logs);
        for lifetime in &lifetimes {
            if !lifetime.deallocated {
                summary.live_bytes = summary.live_bytes.saturating_add(lifetime.final_size);
            }
            if lifetime.allocation_recorded
                && let Some(origin) = lifetime.records().find(|record| record.operation == Operation::Allocation)
            {
                owner_acc.observe(lifetime.origin_thread_id, origin.size, lifetime.deallocated, lifetime.final_size);
            }
        }
        let hotspots = hotspot_acc.finish();
        let owners = owner_acc.finish();
        Model {
            summary,
            records,
            lifetimes,
            hotspots,
            owners,
        }
    }
}

fn chronological_positions(event_indices: &[u32], storage: &Storage) -> Vec<u32> {
    let events = &storage.events;
    // #[gamma::skip(cond.always_false, cond.always_true, cond.negate, option.is_some_to_is_none, tag = "equivalent", reason = "Both branches sort by the exact same (timestamp, thread_id, sequence, position) total order; the clock branch only avoids materializing thread and sequence when timestamps rarely tie.")]
    if storage.clock.ticks_per_second().is_some() {
        let mut chronological = event_indices
            .iter()
            .enumerate()
            .map(|(position, &raw_index)| {
                let index = usize::try_from(raw_index).expect("u32 fits in usize");
                let position = u32::try_from(position).expect("retained event count was validated to fit in 32 bits");
                (events[index].timestamp.ticks(), position)
            })
            .collect::<Vec<_>>();
        let cmp_key = |&(ticks_a, pos_a): &(u64, u32), &(ticks_b, pos_b): &(u64, u32)| {
            ticks_a.cmp(&ticks_b).then_with(|| {
                let ev_a =
                    &events[usize::try_from(event_indices[usize::try_from(pos_a).expect("u32 fits in usize")]).expect("u32 fits in usize")];
                let ev_b =
                    &events[usize::try_from(event_indices[usize::try_from(pos_b).expect("u32 fits in usize")]).expect("u32 fits in usize")];
                ev_a.thread_id
                    .get()
                    .cmp(&ev_b.thread_id.get())
                    .then_with(|| ev_a.sequence.get().cmp(&ev_b.sequence.get()))
                    .then_with(|| pos_a.cmp(&pos_b))
            })
        };
        // #[gamma::skip(cond.always_true, relational.ne_to_eq, ordering.greater_to_less, tag = "equivalent", reason = "Pre-checking sortedness only skips a no-op sort when chronological is already ordered.")]
        if !chronological.is_sorted_by(|a, b| cmp_key(a, b) != std::cmp::Ordering::Greater) {
            chronological.sort_unstable_by(cmp_key);
        }
        chronological.into_iter().map(|(_, pos)| pos).collect()
    } else {
        let mut chronological = event_indices
            .iter()
            .enumerate()
            .map(|(position, &raw_index)| {
                let event = &events[usize::try_from(raw_index).expect("u32 fits in usize")];
                let position = u32::try_from(position).expect("retained event count was validated to fit in 32 bits");
                (event.timestamp.ticks(), event.thread_id.get(), event.sequence.get(), position)
            })
            .collect::<Vec<_>>();
        // #[gamma::skip(cond.always_true, tag = "equivalent", reason = "Pre-checking sortedness only skips a no-op sort when chronological is already ordered.")]
        if !chronological.is_sorted() {
            chronological.sort_unstable();
        }
        chronological.into_iter().map(|(_, _, _, pos)| pos).collect()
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

fn update_lifetime_state(
    lifetime: &mut LifetimeBuilder,
    lifetime_index: usize,
    kind: EventKind,
    old_key: CorrelationKey,
    input: &AllocationInput,
    pending: &mut HashMap<CorrelationKey, usize>,
) {
    if kind == EventKind::Deallocation {
        lifetime.deallocated = true;
    } else if input.resize.is_some() {
        // #[gamma::skip(collection.reverse_array, tag = "equivalent", reason = "Both correlation keys are inserted with the same lifetime index, so reversing their temporary order cannot change the pending map.")]
        lifetime.keys = [
            (input.allocation.allocation_id, input.allocation.address),
            (AllocationId::new(input.allocation.address.get()), input.allocation.address),
        ];
        lifetime.resized_size = Some(input.allocation.size);
        pending.insert(lifetime.keys[0], lifetime_index);
        pending.insert(lifetime.keys[1], lifetime_index);
    } else {
        pending.insert(old_key, lifetime_index);
    }
}

struct HotspotAccumulator {
    by_stack: Vec<Option<Hotspot>>,
    by_other: HashMap<CallSite, Hotspot>,
}

impl HotspotAccumulator {
    // #[gamma::skip(parameter.default_shadow, tag = "equivalent", reason = "by_stack is a direct-indexed optimization over by_other; zeroing stack_count routes stack call sites through by_other with identical sorted output.")]
    fn new(stack_count: usize) -> Self {
        Self {
            // #[gamma::skip(literal.int_increment, range.exclusive_to_inclusive, expr.increment, tag = "equivalent", reason = "Unused trailing None slots in by_stack are skipped by flatten, and missing slots fall back to by_other with identical sorted output.")]
            by_stack: (0..stack_count).map(|_| None).collect(),
            by_other: HashMap::new(),
        }
    }

    fn observe(&mut self, record: &Record) {
        let group = if let Some(stack_id) = record.call_site.stack_id()
            && let Ok(slot) = usize::try_from(stack_id.get())
            && let Some(entry) = self.by_stack.get_mut(slot)
        {
            entry.get_or_insert_with(|| Hotspot {
                call_site: record.call_site.clone(),
                allocations: 0,
                allocated_bytes: 0,
                maximum_bytes: 0,
                live_allocations: 0,
                live_bytes: 0,
            })
        } else if let Some(group) = self.by_other.get_mut(&record.call_site) {
            group
        } else {
            self.by_other.entry(record.call_site.clone()).or_insert_with(|| Hotspot {
                call_site: record.call_site.clone(),
                allocations: 0,
                allocated_bytes: 0,
                maximum_bytes: 0,
                live_allocations: 0,
                live_bytes: 0,
            })
        };
        group.call_site.merge_location(record.call_site.location());
        group.allocations = group.allocations.saturating_add(1);
        group.allocated_bytes = group.allocated_bytes.saturating_add(record.size);
        group.maximum_bytes = group.maximum_bytes.max(record.size);
        if !record.deallocated {
            group.live_allocations = group.live_allocations.saturating_add(1);
            group.live_bytes = group.live_bytes.saturating_add(record.final_size);
        }
    }

    fn finish(self) -> Box<[Hotspot]> {
        let mut result = Vec::new();
        // #[gamma::skip(cond.always_true, tag = "equivalent", reason = "Extending and sorting an empty by_other map is a no-op.")]
        if !self.by_other.is_empty() {
            result.extend(self.by_other.into_values());
            result.sort_unstable_by(|left, right| left.call_site.cmp(&right.call_site));
        }
        // CallSite ordering places Unknown and Location before Stack, and stacks in StackId order.
        result.extend(self.by_stack.into_iter().flatten());
        result.into_boxed_slice()
    }
}

struct OwnerEntry {
    thread_id: ThreadId,
    allocated: Box<[u64; 65]>,
    live: Box<[u64; 65]>,
}

struct OwnerAccumulator {
    slots: HashMap<ThreadId, usize>,
    last: Option<(ThreadId, usize)>,
    entries: Vec<OwnerEntry>,
}

impl OwnerAccumulator {
    fn new(logs: &[ThreadLog]) -> Self {
        let mut slots = HashMap::with_capacity(logs.len());
        let mut entries = Vec::with_capacity(logs.len());
        for log in logs {
            // #[gamma::skip(stmt.delete_call, tag = "equivalent", reason = "Pre-seeding thread slots from logs only avoids dynamic insertion for known threads; observe inserts any missing thread_id on demand.")]
            slots.entry(log.thread_id).or_insert_with(|| {
                let slot = entries.len();
                entries.push(OwnerEntry {
                    thread_id: log.thread_id,
                    allocated: Box::new([0_u64; 65]),
                    live: Box::new([0_u64; 65]),
                });
                slot
            });
        }
        Self {
            slots,
            last: None,
            entries,
        }
    }

    fn observe(&mut self, thread_id: ThreadId, origin_size: u64, deallocated: bool, final_size: u64) {
        let slot = if let Some((last_id, last_slot)) = self.last
            && last_id == thread_id
        {
            last_slot
        } else {
            let slot = *self.slots.entry(thread_id).or_insert_with(|| {
                let slot = self.entries.len();
                self.entries.push(OwnerEntry {
                    thread_id,
                    allocated: Box::new([0_u64; 65]),
                    live: Box::new([0_u64; 65]),
                });
                slot
            });
            // #[gamma::skip(stmt.delete_assign, option.some_to_none, tag = "equivalent", reason = "self.last is a single-entry cache avoiding repeated slot lookups for consecutive events from the same thread.")]
            self.last = Some((thread_id, slot));
            slot
        };
        let entry = &mut self.entries[slot];
        let origin_bucket = size_bucket(origin_size);
        entry.allocated[origin_bucket] = entry.allocated[origin_bucket].saturating_add(1);
        if !deallocated {
            let live_bucket = size_bucket(final_size);
            entry.live[live_bucket] = entry.live[live_bucket].saturating_add(1);
        }
    }

    fn finish(mut self) -> Box<[Owner]> {
        self.entries.sort_unstable_by_key(|entry| entry.thread_id);
        self.entries
            .into_iter()
            .map(|entry| Owner {
                thread_id: entry.thread_id,
                allocated_histogram: entry.allocated,
                live_histogram: entry.live,
            })
            .collect::<Vec<_>>()
            .into_boxed_slice()
    }
}

fn order_and_remap_lifetimes(lifetime_builders: &[LifetimeBuilder]) -> (Vec<(u32, u32)>, Vec<u32>) {
    let lifetime_count = lifetime_builders.len();
    let mut order = lifetime_builders
        .iter()
        .enumerate()
        .map(|(index, lifetime)| {
            (
                u32::try_from(lifetime.origin_index).expect("origin index fits in 32 bits"),
                u32::try_from(index).expect("lifetime count fits in 32 bits"),
            )
        })
        .collect::<Vec<_>>();
    // #[gamma::skip(cond.always_true, tag = "equivalent", reason = "Pre-checking sortedness only skips a no-op sort when origin indices are already ordered.")]
    if !order.is_sorted_by_key(|&(origin_index, _)| origin_index) {
        order.sort_unstable_by_key(|&(origin_index, _)| origin_index);
    }
    let mut remap = vec![0_u32; lifetime_count];
    for (sorted_index, &(_, original_index)) in order.iter().enumerate() {
        remap[usize::try_from(original_index).expect("u32 fits in usize")] =
            u32::try_from(sorted_index).expect("lifetime count fits in 32 bits");
    }
    (order, remap)
}

fn build_lifetimes(
    order: Vec<(u32, u32)>,
    lifetime_records: Vec<Option<LifetimeRecordBuilder>>,
    lifetime_builders: &[LifetimeBuilder],
    records_arc: &Arc<Vec<Record>>,
    logs: &[ThreadLog],
    summary: &mut Summary,
) -> (Box<[Lifetime]>, Box<[Owner]>) {
    let mut owner_acc = OwnerAccumulator::new(logs);
    let lifetimes = order
        .into_iter()
        .zip(lifetime_records)
        .map(|((_, original_index), record_indices)| {
            let lifetime = &lifetime_builders[usize::try_from(original_index).expect("u32 fits in usize")];
            let final_size = lifetime.resized_size.unwrap_or(lifetime.origin_size);
            if !lifetime.deallocated {
                summary.live_bytes = summary.live_bytes.saturating_add(final_size);
            }
            if lifetime.allocation_recorded {
                owner_acc.observe(lifetime.origin_thread_id, lifetime.origin_size, lifetime.deallocated, final_size);
            }
            Lifetime {
                id: LifetimeId(lifetime.id),
                origin_event_id: EventId::from_index(lifetime.origin_index)
                    .expect("allocation source positions were validated while capture storage was built"),
                origin_thread_id: lifetime.origin_thread_id,
                allocation_recorded: lifetime.allocation_recorded,
                deallocated: lifetime.deallocated,
                records_chronological: lifetime.chronological_in_source_order,
                final_size,
                storage: Arc::clone(records_arc),
                records: record_indices
                    .expect("every correlated lifetime contains at least one record")
                    .finish(),
            }
        })
        .collect::<Vec<_>>()
        .into_boxed_slice();
    (lifetimes, owner_acc.finish())
}

fn resolve_actor_name(
    actor_names: &HashMap<ThreadId, Arc<str>>,
    last_actor_name: &mut Option<(ThreadId, Option<Arc<str>>)>,
    actor_thread_id: ThreadId,
) -> Option<Arc<str>> {
    // #[gamma::skip(cond.always_false, tag = "equivalent", reason = "When actor_names is empty, the lookup path also returns None.")]
    if actor_names.is_empty() {
        None
    } else if let Some((cached_tid, cached_name)) = last_actor_name
        && *cached_tid == actor_thread_id
    {
        cached_name.clone()
    } else {
        let looked_up = actor_names.get(&actor_thread_id).cloned();
        // #[gamma::skip(stmt.delete_assign, assign_value.default, option.some_to_none, tag = "equivalent", reason = "last_actor_name is a single-entry cache avoiding repeated map lookups for consecutive records from the same actor.")]
        *last_actor_name = Some((actor_thread_id, looked_up.clone()));
        looked_up
    }
}

fn size_bucket(size: u64) -> usize {
    (u64::BITS - size.leading_zeros()) as usize
}

impl Model {
    fn from_correlated(
        event_indices: &[u32],
        lifetime_by_pos: &[u32],
        lifetime_builders: &[LifetimeBuilder],
        actor_names: &HashMap<ThreadId, Arc<str>>,
        storage: &Storage,
    ) -> Self {
        let lifetime_count = lifetime_builders.len();
        let (order, remap) = order_and_remap_lifetimes(lifetime_builders);

        // #[gamma::skip(range.exclusive_to_inclusive, tag = "equivalent", reason = "zip with order only consumes lifetime_count entries, so one trailing None slot is never read.")]
        let mut lifetime_records: Vec<Option<LifetimeRecordBuilder>> = (0..lifetime_count).map(|_| None).collect();
        let mut records = Vec::with_capacity(event_indices.len());
        let mut hotspot_acc = HotspotAccumulator::new(storage.stacks.len());
        let mut summary = Summary {
            lifetimes: u64::try_from(lifetime_count).unwrap_or(
                // #[gamma::skip(expr.decrement, tag = "unreachable", reason = "usize is at most 64 bits on every Rust target, so this conversion fallback cannot execute.")]
                u64::MAX,
            ),
            ..Summary::default()
        };
        let mut last_actor_name: Option<(ThreadId, Option<Arc<str>>)> = None;
        for (&raw_index, &raw_lifetime_index) in event_indices.iter().zip(lifetime_by_pos.iter()) {
            if raw_lifetime_index == u32::MAX {
                continue;
            }
            let index = usize::try_from(raw_index).expect("u32 fits in usize");
            let event = &storage.events[index];
            let input = allocation_input(event.kind, event.payload)
                .expect("correlated allocation positions were already validated by allocation_input");
            let lifetime = &lifetime_builders[usize::try_from(raw_lifetime_index).expect("u32 fits in usize")];
            let sorted_lifetime_index = remap[usize::try_from(raw_lifetime_index).expect("u32 fits in usize")];
            let actor_thread_id = if input.allocation.event_thread_id.get() == 0 {
                event.thread_id
            } else {
                ThreadId::new(input.allocation.event_thread_id.get())
            };
            let actor_name = resolve_actor_name(actor_names, &mut last_actor_name, actor_thread_id);
            let operation =
                Operation::from_event_kind(event.kind).expect("allocation input is selected only for supported allocation operations");
            let record_index = u32::try_from(records.len()).expect("record count fits in 32 bits");
            let record = Record {
                event_id: EventId::from_index(index).expect("allocation source positions were validated while capture storage was built"),
                lifetime_id: LifetimeId(lifetime.id),
                lifetime_index: sorted_lifetime_index,
                operation,
                recorder_thread_id: event.thread_id,
                actor_thread_id,
                actor_name,
                sequence: event.sequence,
                address: input.allocation.address,
                previous_address: input.resize.map(|resize| resize.old_address),
                size: input.allocation.size,
                alignment: input.allocation.alignment,
                previous_size: input.resize.map(|resize| resize.old_size),
                final_size: lifetime.resized_size.unwrap_or(lifetime.origin_size),
                allocation_recorded: lifetime.allocation_recorded,
                deallocated: lifetime.deallocated,
                call_site: event.call_site.clone(),
                heap_id: input.allocation.heap_id,
                heap_kind: input.allocation.heap_kind,
                freed_after_heap_release: input.allocation.freed_after_heap_release,
            };
            match operation {
                Operation::Allocation => {
                    summary.allocations = summary.allocations.saturating_add(1);
                    summary.allocated_bytes = summary.allocated_bytes.saturating_add(record.size);
                    hotspot_acc.observe(&record);
                }
                Operation::Reallocation => {
                    summary.reallocations = summary.reallocations.saturating_add(1);
                }
                _ => {
                    summary.deallocations = summary.deallocations.saturating_add(1);
                }
            }
            records.push(record);
            LifetimeRecordBuilder::push(
                &mut lifetime_records[usize::try_from(sorted_lifetime_index).expect("u32 fits in usize")],
                record_index,
            );
        }
        summary.records = u64::try_from(records.len()).unwrap_or(
            // #[gamma::skip(expr.decrement, tag = "unreachable", reason = "usize is at most 64 bits on every Rust target, so this conversion fallback cannot execute.")]
            u64::MAX,
        );

        let records_arc = Arc::new(records);
        let (lifetimes, owners) = build_lifetimes(
            order,
            lifetime_records,
            lifetime_builders,
            &records_arc,
            &storage.thread_logs,
            &mut summary,
        );
        let hotspots = hotspot_acc.finish();
        Self {
            summary,
            records: RecordStorage::All(records_arc),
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
        self.records.record(event_id)
    }

    /// Iterates records in original source order.
    #[must_use]
    pub fn records(&self) -> impl ExactSizeIterator<Item = &Record> {
        self.records.iter()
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

    fn record_at(&self, index: u32) -> &Record {
        &self.storage[usize::try_from(index).expect("u32 fits in usize")]
    }

    pub(crate) const fn records_are_chronological(&self) -> bool {
        self.records_chronological
    }

    /// Iterates records in original source order without identity lookups.
    #[must_use]
    pub fn records(&self) -> impl ExactSizeIterator<Item = &Record> {
        self.records.as_slice().iter().map(|&index| self.record_at(index))
    }
}

impl Hotspot {
    /// Returns the unified call-site identity for this group.
    #[must_use]
    pub const fn call_site(&self) -> &CallSite {
        &self.call_site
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
    use std::sync::Arc;

    use seismograph::recorder::alloc::{HeapId, HeapKind};
    use seismograph::recorder::event::{Address, EventSequence};
    use seismograph::recorder::thread::ThreadId;

    use super::{HotspotAccumulator, Lifetime, LifetimeId, LifetimeRecordIndices, OwnerAccumulator, Record, size_bucket};
    use crate::operations::Operation;
    use crate::{CallSite, EventId, StackId};

    fn record(index: usize, operation: Operation, size: u64, final_size: u64, deallocated: bool) -> Record {
        Record {
            event_id: EventId::from_index(index).unwrap(),
            lifetime_id: LifetimeId(u64::try_from(index).unwrap() + 1),
            lifetime_index: 0,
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
        }
    }

    #[test]
    fn size_buckets_cover_zero_powers_and_the_maximum() {
        assert_eq!([0, 1, 2, 8, 16, u64::MAX].map(size_bucket), [0, 1, 2, 4, 5, 64]);
    }

    #[test]
    fn hotspot_and_owner_helpers_count_from_zero_and_skip_missing_origins() {
        let first = record(0, Operation::Allocation, 8, 8, false);
        let second = record(1, Operation::Allocation, 16, 16, true);
        let mut zero = record(2, Operation::Allocation, 0, 0, false);
        zero.call_site = CallSite::from_stack(StackId::from_index(0).unwrap());
        let missing = record(3, Operation::Deallocation, 4, 4, true);
        let same_bucket = record(4, Operation::Allocation, 8, 8, false);
        let storage = Arc::new(vec![first, second, zero, missing, same_bucket]);
        let mut hotspot_acc = HotspotAccumulator::new(1);
        for rec in &storage[..3] {
            hotspot_acc.observe(rec);
        }
        let groups = hotspot_acc.finish();
        assert_eq!(groups.len(), 2);
        let populated = groups.iter().find(|group| group.call_site().stack_id().is_none()).unwrap();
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
        let zero = groups.iter().find(|group| group.call_site().stack_id().is_some()).unwrap();
        assert_eq!((zero.allocations(), zero.maximum_bytes()), (1, 0));

        let lifetimes = [
            Lifetime {
                id: LifetimeId(4),
                origin_event_id: storage[3].event_id(),
                origin_thread_id: ThreadId::new(1),
                allocation_recorded: false,
                deallocated: true,
                records_chronological: true,
                final_size: 4,
                storage: Arc::clone(&storage),
                records: LifetimeRecordIndices::One(3),
            },
            Lifetime {
                id: LifetimeId(1),
                origin_event_id: storage[0].event_id(),
                origin_thread_id: ThreadId::new(1),
                allocation_recorded: true,
                deallocated: false,
                records_chronological: true,
                final_size: 8,
                storage: Arc::clone(&storage),
                records: LifetimeRecordIndices::One(0),
            },
            Lifetime {
                id: LifetimeId(5),
                origin_event_id: storage[4].event_id(),
                origin_thread_id: ThreadId::new(1),
                allocation_recorded: true,
                deallocated: false,
                records_chronological: true,
                final_size: 8,
                storage: Arc::clone(&storage),
                records: LifetimeRecordIndices::One(4),
            },
        ];
        let mut owner_acc = OwnerAccumulator::new(&[]);
        for lifetime in lifetimes.iter().filter(|lt| lt.allocation_recorded) {
            if let Some(origin) = lifetime.records().find(|r| r.operation == Operation::Allocation) {
                owner_acc.observe(lifetime.origin_thread_id, origin.size, lifetime.deallocated, lifetime.final_size);
            }
        }
        let owners = owner_acc.finish();
        assert_eq!(owners.len(), 1);
        assert_eq!(owners[0].allocated_histogram()[4], 2);
        assert_eq!(owners[0].live_histogram()[4], 2);
    }
}
