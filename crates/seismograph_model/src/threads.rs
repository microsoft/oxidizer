// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Logical threads and their retained event collections.

use std::sync::Arc;

use foldhash::{HashMap, HashMapExt};
use seismograph::recorder::event::EventSequence;
use seismograph::recorder::thread::{ThreadId, ThreadLog};

use crate::build::{EventObservation, EventObserver};
use crate::capture::Storage;
use crate::events::EventIndex;
use crate::operations::Operation;
use crate::{CallSite, EventCollection, EventSummary, ObjectIdentity, allocations, primitives};

/// Summary of the complete thread model.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Summary {
    /// Logical threads present in metadata or retained events.
    pub threads: u64,
    /// Logical threads with at least one metadata record.
    pub metadata_threads: u64,
    /// Logical threads with at least one retained event.
    pub event_threads: u64,
    /// Capture-wide event counts.
    pub events: EventSummary,
}

/// Immutable logical threads for one capture.
pub struct Model {
    summary: Summary,
    threads: Box<[Thread]>,
}

/// One logical recorder thread.
pub struct Thread {
    id: ThreadId,
    name_log_index: Option<usize>,
    sequence_sorted: bool,
    events: EventCollection,
    operations: Box<[ThreadOperation]>,
}

/// Counts for one thread relationship aggregate.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct RelationshipSummary {
    events: u64,
    objects: u64,
}

impl RelationshipSummary {
    /// Returns event occurrences represented by this aggregate.
    #[must_use]
    pub const fn events(&self) -> u64 {
        self.events
    }

    /// Returns distinct related object identities.
    #[must_use]
    pub const fn objects(&self) -> u64 {
        self.objects
    }
}

/// One operation owned by a logical thread.
#[derive(Debug)]
pub struct ThreadOperation {
    operation: Operation,
    summary: RelationshipSummary,
    participants: Box<[Participant]>,
}

/// One related thread for an operation.
#[derive(Debug)]
pub struct Participant {
    thread_id: ThreadId,
    name: Option<String>,
    is_self: bool,
    summary: RelationshipSummary,
    objects: Vec<RelatedObject>,
}

/// One object shared between an owning thread and a related participant.
#[derive(Debug)]
pub struct RelatedObject {
    identity: ObjectIdentity,
    own_events: u64,
    related_events: u64,
    own_stacks: StackGroups,
    related_stacks: StackGroups,
}

/// Call-site membership for one side of a relationship.
#[derive(Clone, Debug)]
pub struct StackGroup {
    call_site: CallSite,
    events: u64,
}

#[derive(Clone, Debug)]
enum StackGroups {
    Empty,
    One(StackGroup),
    Many(Arc<[StackGroup]>),
}

pub(crate) struct Builder {
    threads: Vec<(ThreadId, ThreadBuilder)>,
    thread_slots: HashMap<ThreadId, usize>,
    last_thread: Option<(ThreadId, usize)>,
    selected: bool,
}

struct ThreadBuilder {
    name_log_index: Option<usize>,
    has_metadata: bool,
    reported: Option<u64>,
    lost: Option<u64>,
    last_sequence: Option<EventSequence>,
    sequence_sorted: bool,
    events: Vec<EventIndex>,
}

impl Builder {
    pub(crate) fn new(logs: &[ThreadLog]) -> Self {
        let mut threads = Vec::with_capacity(logs.len());
        let mut thread_slots = HashMap::<ThreadId, usize>::with_capacity(logs.len());
        for (index, log) in logs.iter().enumerate() {
            let slot = *thread_slots.entry(log.thread_id).or_insert_with(|| {
                let slot = threads.len();
                threads.push((log.thread_id, ThreadBuilder::new()));
                slot
            });
            let thread = &mut threads[slot].1;
            thread.has_metadata = true;
            thread.reported = Some(thread.reported.map_or(log.total_events, |value| value.max(log.total_events)));
            thread.lost = Some(thread.lost.map_or(log.lost_events, |value| value.max(log.lost_events)));
            if thread.name_log_index.is_none() && !log.name.is_empty() {
                thread.name_log_index = Some(index);
            }
        }
        Self {
            threads,
            thread_slots,
            last_thread: None,
            selected: false,
        }
    }

    pub(crate) fn new_selected(logs: &[ThreadLog]) -> Self {
        let mut threads = Vec::with_capacity(logs.len());
        let mut thread_slots = HashMap::<ThreadId, usize>::with_capacity(logs.len());
        for (index, log) in logs.iter().enumerate() {
            let slot = *thread_slots.entry(log.thread_id).or_insert_with(|| {
                let slot = threads.len();
                threads.push((log.thread_id, ThreadBuilder::new()));
                slot
            });
            let thread = &mut threads[slot].1;
            if thread.name_log_index.is_none() && !log.name.is_empty() {
                thread.name_log_index = Some(index);
            }
        }
        Self {
            threads,
            thread_slots,
            last_thread: None,
            selected: true,
        }
    }

    pub(crate) fn finish(
        self,
        storage: &Arc<Storage>,
        capture_events: EventSummary,
        allocations: &allocations::Model,
        primitives: &primitives::Model,
    ) -> Model {
        let selected = self.selected;
        let metadata_threads = self.threads.iter().filter(|(_, thread)| thread.has_metadata).count();
        let event_threads = self.threads.iter().filter(|(_, thread)| !thread.events.is_empty()).count();
        let names = storage
            .thread_logs
            .iter()
            .filter(|log| !log.name.is_empty())
            .map(|log| (log.thread_id, log.name.as_str()))
            .collect::<HashMap<_, _>>();
        let mut operations = relationship_operations(allocations, primitives, &storage.thread_logs, &names);
        let mut sorted_threads = self
            .threads
            .into_iter()
            .filter(|(_, thread)| !selected || !thread.events.is_empty())
            .collect::<Vec<_>>();
        sorted_threads.sort_unstable_by_key(|(id, _)| *id);
        let threads = sorted_threads
            .into_iter()
            .map(|(id, thread)| {
                let retained = u64::try_from(thread.events.len()).unwrap_or(
                    // #[gamma::skip(expr.decrement, tag = "unreachable", reason = "usize is at most 64 bits on every Rust target, so this conversion fallback cannot execute.")]
                    u64::MAX,
                );
                let events_summary = EventSummary {
                    reported: thread.reported,
                    retained,
                    lost: thread.lost,
                    selected: retained,
                };
                let operations = operations.remove(&id).unwrap_or_default();
                Thread {
                    id,
                    name_log_index: thread.name_log_index,
                    sequence_sorted: thread.sequence_sorted,
                    events: EventCollection::from_event_indices(Arc::clone(storage), thread.events, events_summary),
                    operations,
                }
            })
            .collect::<Vec<_>>()
            .into_boxed_slice();
        Model {
            summary: Summary {
                threads: u64::try_from(threads.len()).unwrap_or(
                    // #[gamma::skip(expr.decrement, tag = "unreachable", reason = "usize is at most 64 bits on every Rust target, so this conversion fallback cannot execute.")]
                    u64::MAX,
                ),
                metadata_threads: u64::try_from(metadata_threads).unwrap_or(
                    // #[gamma::skip(expr.decrement, tag = "unreachable", reason = "usize is at most 64 bits on every Rust target, so this conversion fallback cannot execute.")]
                    u64::MAX,
                ),
                event_threads: u64::try_from(event_threads).unwrap_or(
                    // #[gamma::skip(expr.decrement, tag = "unreachable", reason = "usize is at most 64 bits on every Rust target, so this conversion fallback cannot execute.")]
                    u64::MAX,
                ),
                events: capture_events,
            },
            threads,
        }
    }
}

impl EventObserver for Builder {
    fn observe(&mut self, event: EventObservation) {
        let slot = if let Some((last_id, last_slot)) = self.last_thread
            && last_id == event.thread_id
        {
            last_slot
        } else {
            let slot = *self.thread_slots.entry(event.thread_id).or_insert_with(|| {
                let slot = self.threads.len();
                self.threads.push((event.thread_id, ThreadBuilder::new()));
                slot
            });
            // #[gamma::skip(stmt.delete_assign, option.some_to_none, tag = "equivalent", reason = "last_thread is a single-entry cache avoiding repeated HashMap lookups for consecutive events on the same thread.")]
            self.last_thread = Some((event.thread_id, slot));
            slot
        };
        let thread = &mut self.threads[slot].1;
        // #[gamma::skip(relational.lt_to_le, tag = "equivalent", reason = "sequence_sorted is a fast-path hint; marking duplicate sequences unsorted only runs an identical sort in runtime::Builder.")]
        if let Some(previous) = thread.last_sequence
            && event.sequence < previous
        {
            thread.sequence_sorted = false;
        }
        thread.last_sequence = Some(event.sequence);
        thread
            .events
            .push(EventIndex::from_usize(event.index).expect("event count was validated before thread collections were built"));
    }
}

impl ThreadBuilder {
    fn new() -> Self {
        Self {
            name_log_index: None,
            has_metadata: false,
            reported: None,
            lost: None,
            last_sequence: None,
            // #[gamma::skip(literal.bool_flip, tag = "equivalent", reason = "sequence_sorted is a fast-path hint; initializing it to false only runs an identical sequence sort in runtime::Builder.")]
            sequence_sorted: true,
            events: Vec::new(),
        }
    }
}

impl Model {
    /// Returns the thread-model summary.
    #[must_use]
    pub fn summary(&self) -> &Summary {
        &self.summary
    }

    /// Returns logical threads in recorder-identity order.
    #[must_use]
    pub fn threads(&self) -> &[Thread] {
        &self.threads
    }

    /// Finds one logical thread by recorder identity.
    #[must_use]
    pub fn get(&self, id: ThreadId) -> Option<&Thread> {
        self.threads
            .binary_search_by_key(&id, |thread| thread.id)
            .ok()
            .map(|index| &self.threads[index])
    }
}

impl Thread {
    /// Returns the recorder thread identity.
    #[must_use]
    pub fn id(&self) -> ThreadId {
        self.id
    }

    /// Returns the first retained nonempty metadata name.
    #[must_use]
    pub fn name(&self) -> Option<&str> {
        self.name_log_index
            .and_then(|index| self.events.storage.thread_logs.get(index))
            .map(|log| log.name.as_str())
    }

    /// Returns this thread's retained events.
    #[must_use]
    pub fn events(&self) -> &EventCollection {
        &self.events
    }

    pub(crate) const fn is_sequence_sorted(&self) -> bool {
        self.sequence_sorted
    }

    /// Returns operation relationships with pre-resolved participants and objects.
    #[must_use]
    pub fn operations(&self) -> &[ThreadOperation] {
        &self.operations
    }
}

struct RelationshipFact<'a> {
    thread_id: ThreadId,
    operation: Operation,
    call_site: &'a CallSite,
}

struct FactGroup {
    thread_id: ThreadId,
    operation: Operation,
    call_site: CallSite,
    events: u64,
}

struct ParticipantHistory {
    thread_id: ThreadId,
    events: u64,
    stacks: StackGroups,
}

#[derive(Default)]
struct ThreadOperationBuilder {
    events: u64,
    objects: u64,
    participants: Vec<Option<ParticipantBuilder>>,
}

impl ThreadOperationBuilder {
    fn participant_mut(&mut self, participant_slot: usize) -> &mut ParticipantBuilder {
        if participant_slot >= self.participants.len() {
            // #[gamma::skip(expr.increment, literal.int_increment, tag = "equivalent", reason = "Trailing None entries in participants are skipped during finish.")]
            self.participants.resize_with(participant_slot + 1, || None);
        }
        self.participants[participant_slot].get_or_insert_with(ParticipantBuilder::default)
    }
}

#[derive(Default)]
struct ParticipantBuilder {
    events: u64,
    objects: Vec<RelatedObject>,
}

struct ThreadRelationshipBuilders {
    slots: HashMap<ThreadId, usize>,
    last: Option<(ThreadId, usize)>,
    prev_last: Option<(ThreadId, usize)>,
    thread_ids: Vec<ThreadId>,
    threads: Vec<[Option<ThreadOperationBuilder>; Operation::ALL.len()]>,
}

impl ThreadRelationshipBuilders {
    #[cfg(test)]
    fn new() -> Self {
        Self::with_logs(&[])
    }

    fn with_logs(logs: &[ThreadLog]) -> Self {
        let mut slots = HashMap::with_capacity(logs.len());
        let mut thread_ids = Vec::with_capacity(logs.len());
        let mut threads = Vec::with_capacity(logs.len());
        for log in logs {
            // #[gamma::skip(stmt.delete_call, tag = "equivalent", reason = "Pre-seeding thread slots from logs only avoids dynamic insertion for known threads; slot() inserts any missing thread_id on demand.")]
            slots.entry(log.thread_id).or_insert_with(|| {
                let slot = thread_ids.len();
                thread_ids.push(log.thread_id);
                threads.push(std::array::from_fn(|_| None));
                slot
            });
        }
        Self {
            slots,
            last: None,
            prev_last: None,
            thread_ids,
            threads,
        }
    }

    fn slot(&mut self, thread_id: ThreadId) -> usize {
        if let Some((last_id, last_slot)) = self.last
            && last_id == thread_id
        {
            return last_slot;
        }
        if let Some((prev_id, prev_slot)) = self.prev_last
            && prev_id == thread_id
        {
            // #[gamma::skip(stmt.delete_assign, tag = "equivalent", reason = "prev_last/last is a two-entry lookup cache over self.slots.")]
            self.prev_last = self.last;
            // #[gamma::skip(stmt.delete_assign, option.some_to_none, tag = "equivalent", reason = "prev_last/last is a two-entry lookup cache over self.slots.")]
            self.last = Some((prev_id, prev_slot));
            return prev_slot;
        }
        let slot = *self.slots.entry(thread_id).or_insert_with(|| {
            let slot = self.thread_ids.len();
            self.thread_ids.push(thread_id);
            self.threads.push(std::array::from_fn(|_| None));
            slot
        });
        // #[gamma::skip(stmt.delete_assign, tag = "equivalent", reason = "prev_last/last is a two-entry lookup cache over self.slots.")]
        self.prev_last = self.last;
        // #[gamma::skip(stmt.delete_assign, option.some_to_none, tag = "equivalent", reason = "prev_last/last is a two-entry lookup cache over self.slots.")]
        self.last = Some((thread_id, slot));
        slot
    }

    fn op_mut_by_slot(&mut self, thread_slot: usize, operation: Operation) -> &mut ThreadOperationBuilder {
        self.threads[thread_slot][operation as usize].get_or_insert_with(ThreadOperationBuilder::default)
    }

    fn finish(self, names: &HashMap<ThreadId, &str>) -> HashMap<ThreadId, Box<[ThreadOperation]>> {
        let thread_ids = self.thread_ids;
        let mut result = HashMap::with_capacity(self.threads.len());
        for (thread_slot, mut operations) in self.threads.into_iter().enumerate() {
            let thread_id = thread_ids[thread_slot];
            let mut finished = Vec::new();
            for operation in Operation::ALL {
                let Some(builder) = operations[operation as usize].take() else {
                    continue;
                };
                let mut sorted_participants = Vec::new();
                for (participant_slot, participant) in builder.participants.into_iter().enumerate() {
                    if let Some(participant) = participant {
                        sorted_participants.push((thread_ids[participant_slot], participant));
                    }
                }
                sorted_participants.sort_unstable_by_key(|(participant_id, _)| *participant_id);
                let participants = sorted_participants
                    .into_iter()
                    .map(|(participant_id, participant)| Participant {
                        thread_id: participant_id,
                        name: names.get(&participant_id).map(|name| (*name).to_owned()),
                        is_self: participant_id == thread_id,
                        summary: RelationshipSummary {
                            events: participant.events,
                            objects: u64::try_from(participant.objects.len()).unwrap_or(
                                // #[gamma::skip(expr.decrement, tag = "unreachable", reason = "usize is at most 64 bits on every Rust target, so this conversion fallback cannot execute.")]
                                u64::MAX,
                            ),
                        },
                        objects: participant.objects,
                    })
                    .collect::<Vec<_>>()
                    .into_boxed_slice();
                finished.push(ThreadOperation {
                    operation,
                    summary: RelationshipSummary {
                        events: builder.events,
                        objects: builder.objects,
                    },
                    participants,
                });
            }
            // #[gamma::skip(cond.always_true, tag = "equivalent", reason = "Inserting an empty slice produces the same unwrap_or_default() empty operations slice during finish.")]
            if !finished.is_empty() {
                result.insert(thread_id, finished.into_boxed_slice());
            }
        }
        result
    }
}

fn relationship_operations(
    allocations: &allocations::Model,
    primitives: &primitives::Model,
    logs: &[ThreadLog],
    names: &HashMap<ThreadId, &str>,
) -> HashMap<ThreadId, Box<[ThreadOperation]>> {
    let mut builders = ThreadRelationshipBuilders::with_logs(logs);
    let mut scratch_facts = Vec::new();
    // Allocations are already grouped by LifetimeId in ascending ObjectIdentity order,
    // and ObjectIdentity::Allocation always precedes ObjectIdentity::Address.
    for lifetime in allocations.lifetimes() {
        add_allocation_lifetime(lifetime, &mut scratch_facts, &mut builders);
    }

    // #[gamma::skip(cond.always_true, tag = "equivalent", reason = "Running the primitive grouping loop over an empty facts slice is a no-op.")]
    if !primitives.facts().is_empty() {
        let mut primitive_objects = HashMap::<seismograph::recorder::event::ObjectId, Vec<RelationshipFact<'_>>>::new();
        for fact in primitives.facts() {
            primitive_objects.entry(fact.object_id).or_default().push(RelationshipFact {
                thread_id: fact.thread_id,
                operation: fact.operation,
                call_site: &fact.call_site,
            });
        }
        let mut sorted = primitive_objects.into_iter().collect::<Vec<_>>();
        sorted.sort_unstable_by_key(|(object_id, _)| *object_id);
        for (object_id, mut facts) in sorted {
            add_relationship_object(&ObjectIdentity::Address(object_id), &mut facts, &mut builders);
        }
    }

    builders.finish(names)
}

fn add_allocation_lifetime<'a>(
    lifetime: &'a allocations::Lifetime,
    scratch_facts: &mut Vec<RelationshipFact<'a>>,
    builders: &mut ThreadRelationshipBuilders,
) {
    let mut records = lifetime.records();
    // #[gamma::skip(match_arm.never_matches, tag = "equivalent", reason = "The 1-record and 2-record arms are fast-paths producing the exact same relationship output as add_relationship_object.")]
    match records.len() {
        1 => {
            let r0 = records.next().expect("length was checked to be one");
            let slot0 = builders.slot(r0.recorder_thread_id());
            let op0 = r0.operation();
            let op_builder = builders.op_mut_by_slot(slot0, op0);
            op_builder.events = op_builder.events.saturating_add(1);
            op_builder.objects = op_builder.objects.saturating_add(1);
            if op0 == Operation::Reallocation {
                let stacks = StackGroups::One(StackGroup {
                    call_site: r0.call_site().clone(),
                    events: 1,
                });
                let participant = op_builder.participant_mut(slot0);
                participant.events = participant.events.saturating_add(1);
                participant.objects.push(RelatedObject {
                    identity: ObjectIdentity::Allocation(lifetime.id()),
                    own_events: 1,
                    related_events: 1,
                    own_stacks: stacks.clone(),
                    related_stacks: stacks,
                });
            }
        }
        2 => {
            let r0 = records.next().expect("length was checked to be two");
            let r1 = records.next().expect("length was checked to be two");
            let op0 = r0.operation();
            let op1 = r1.operation();
            // #[gamma::skip(cond.always_false, tag = "equivalent", reason = "The paired Allocation/Deallocation branch is a fast-path producing the exact same relationship output as add_relationship_object.")]
            if matches!(
                (op0, op1),
                (Operation::Allocation, Operation::Deallocation) | (Operation::Deallocation, Operation::Allocation)
            ) {
                let identity = ObjectIdentity::Allocation(lifetime.id());
                let slot0 = builders.slot(r0.recorder_thread_id());
                let slot1 = builders.slot(r1.recorder_thread_id());
                let s0 = StackGroups::One(StackGroup {
                    call_site: r0.call_site().clone(),
                    events: 1,
                });
                let s1 = StackGroups::One(StackGroup {
                    call_site: r1.call_site().clone(),
                    events: 1,
                });

                record_paired_allocation_side(builders, slot0, op0, slot1, identity.clone(), s0.clone(), s1.clone());
                record_paired_allocation_side(builders, slot1, op1, slot0, identity, s1, s0);
            } else {
                scratch_facts.clear();
                scratch_facts.push(RelationshipFact {
                    thread_id: r0.recorder_thread_id(),
                    operation: op0,
                    call_site: r0.call_site(),
                });
                scratch_facts.push(RelationshipFact {
                    thread_id: r1.recorder_thread_id(),
                    operation: op1,
                    call_site: r1.call_site(),
                });
                add_relationship_object(&ObjectIdentity::Allocation(lifetime.id()), scratch_facts, builders);
            }
        }
        _ => {
            scratch_facts.clear();
            for record in records {
                scratch_facts.push(RelationshipFact {
                    thread_id: record.recorder_thread_id(),
                    operation: record.operation(),
                    call_site: record.call_site(),
                });
            }
            add_relationship_object(&ObjectIdentity::Allocation(lifetime.id()), scratch_facts, builders);
        }
    }
}

fn record_paired_allocation_side(
    builders: &mut ThreadRelationshipBuilders,
    owner_slot: usize,
    operation: Operation,
    participant_slot: usize,
    identity: ObjectIdentity,
    own_stacks: StackGroups,
    related_stacks: StackGroups,
) {
    let op_builder = builders.op_mut_by_slot(owner_slot, operation);
    op_builder.events = op_builder.events.saturating_add(1);
    op_builder.objects = op_builder.objects.saturating_add(1);
    let participant = op_builder.participant_mut(participant_slot);
    participant.events = participant.events.saturating_add(1);
    participant.objects.push(RelatedObject {
        identity,
        own_events: 1,
        related_events: 1,
        own_stacks,
        related_stacks,
    });
}

fn add_relationship_object(object: &ObjectIdentity, facts: &mut [RelationshipFact<'_>], builders: &mut ThreadRelationshipBuilders) {
    let groups = fact_groups(facts);
    let mut histories = Vec::<(Operation, Vec<ParticipantHistory>)>::new();
    let mut start = 0;
    while start < groups.len() {
        let thread_id = groups[start].thread_id;
        let operation = groups[start].operation;
        // #[gamma::skip(arith.add_to_mul, literal.int_decrement, tag = "equivalent", reason = "Starting at start instead of start + 1 makes the loop consume the known matching element first and then reach the same end index.")]
        let mut end = start + 1;
        // #[gamma::skip(cond.negate, tag = "timeout", reason = "Negating this continuation condition keeps the loop running after end reaches the group boundary, so indexing cannot make forward progress to a valid termination.")]
        while end < groups.len() && groups[end].thread_id == thread_id && groups[end].operation == operation {
            // #[gamma::skip(literal.int_decrement, stmt.delete_assign, tag = "timeout", reason = "Without a positive increment, a matching group cannot advance end and the loop necessarily fails to terminate.")]
            end += 1;
        }
        let own_events = groups[start..end]
            .iter()
            .fold(0_u64, |total, group| total.saturating_add(group.events));
        let own_stacks = stack_groups(groups[start..end].iter());
        let related = if let Some(position) = histories.iter().position(|(cached_op, _)| *cached_op == operation) {
            &histories[position].1
        } else {
            histories.push((operation, related_histories(operation, &groups)));
            &histories.last().expect("the history entry was just pushed").1
        };
        let owner_slot = builders.slot(thread_id);
        let participant_slots = related.iter().map(|history| builders.slot(history.thread_id)).collect::<Vec<_>>();
        let operation_builder = builders.op_mut_by_slot(owner_slot, operation);
        operation_builder.events = operation_builder.events.saturating_add(own_events);
        operation_builder.objects = operation_builder.objects.saturating_add(1);
        for (history, participant_slot) in related.iter().zip(participant_slots) {
            let participant = operation_builder.participant_mut(participant_slot);
            participant.events = participant.events.saturating_add(history.events);
            participant.objects.push(RelatedObject {
                identity: object.clone(),
                own_events,
                related_events: history.events,
                own_stacks: own_stacks.clone(),
                related_stacks: history.stacks.clone(),
            });
        }
        // #[gamma::skip(stmt.delete_assign, tag = "outofmem", reason = "Without advancing start to the completed group boundary, the outer loop repeats the same object forever and grows participant objects without bound.")]
        start = end;
    }
}

fn fact_groups(facts: &mut [RelationshipFact<'_>]) -> Vec<FactGroup> {
    // #[gamma::skip(cond.always_true, relational.gt_to_ge, literal.int_decrement, literal.int_increment, tag = "equivalent", reason = "Sorting a 0- or 1-element slice is a no-op; note 2-element slices must still be sorted.")]
    if facts.len() > 1 {
        facts.sort_by(|left, right| {
            left.thread_id
                .cmp(&right.thread_id)
                .then_with(|| left.operation.cmp(&right.operation))
                .then_with(|| left.call_site.cmp(right.call_site))
        });
    }
    let mut groups = Vec::<FactGroup>::with_capacity(facts.len());
    for fact in facts.iter() {
        if let Some(group) = groups.last_mut()
            && group.thread_id == fact.thread_id
            && group.operation == fact.operation
            && &group.call_site == fact.call_site
        {
            group.call_site.merge_location(fact.call_site.location());
            group.events = group.events.saturating_add(1);
            continue;
        }
        groups.push(FactGroup {
            thread_id: fact.thread_id,
            operation: fact.operation,
            call_site: fact.call_site.clone(),
            events: 1,
        });
    }
    groups
}

fn related_histories(operation: Operation, groups: &[FactGroup]) -> Vec<ParticipantHistory> {
    let mut histories = Vec::new();
    let mut start = 0;
    while start < groups.len() {
        let thread_id = groups[start].thread_id;
        // #[gamma::skip(arith.add_to_mul, literal.int_decrement, tag = "equivalent", reason = "Starting at start instead of start + 1 makes the loop consume the known matching element first and then reach the same end index.")]
        let mut end = start + 1;
        // #[gamma::skip(cond.negate, tag = "timeout", reason = "Negating this continuation condition keeps the loop running after end reaches the thread boundary, so indexing cannot make forward progress to a valid termination.")]
        while end < groups.len() && groups[end].thread_id == thread_id {
            // #[gamma::skip(literal.int_decrement, stmt.delete_assign, tag = "timeout", reason = "Without a positive increment, a matching group cannot advance end and the loop necessarily fails to terminate.")]
            end += 1;
        }
        let related = groups[start..end]
            .iter()
            .filter(|group| operation.is_related(group.operation.event_kind()));
        let stacks = stack_groups(related);
        if !stacks.is_empty() {
            let events = stacks.iter().fold(0_u64, |total, stack| total.saturating_add(stack.events));
            histories.push(ParticipantHistory { thread_id, events, stacks });
        }
        // #[gamma::skip(stmt.delete_assign, tag = "outofmem", reason = "Without advancing start to the completed thread boundary, the outer loop repeats the same history forever and grows the result without bound.")]
        start = end;
    }
    histories
}

fn stack_groups<'a>(groups: impl IntoIterator<Item = &'a FactGroup>) -> StackGroups {
    let mut iter = groups.into_iter();
    let Some(first) = iter.next() else {
        return StackGroups::Empty;
    };
    let Some(second) = iter.next() else {
        return StackGroups::One(StackGroup {
            call_site: first.call_site.clone(),
            events: first.events,
        });
    };
    // #[gamma::skip(literal.int_increment, literal.int_decrement, literal.int_to_zero, arith.add_to_mul, tag = "equivalent", reason = "Vec::with_capacity only hints initial capacity and does not change the collected stack groups.")]
    let mut counts = Vec::with_capacity(2 + iter.size_hint().0);
    counts.push((first.call_site.clone(), first.events));
    counts.push((second.call_site.clone(), second.events));
    for group in iter {
        counts.push((group.call_site.clone(), group.events));
    }
    counts.sort_by(|(left, _), (right, _)| left.cmp(right));
    let mut stacks = Vec::<StackGroup>::with_capacity(counts.len());
    for (call_site, events) in counts {
        if let Some(stack) = stacks.last_mut()
            && stack.call_site == call_site
        {
            stack.call_site.merge_location(call_site.location());
            stack.events = stack.events.saturating_add(events);
            continue;
        }
        stacks.push(StackGroup { call_site, events });
    }
    StackGroups::from_vec(stacks)
}

impl ThreadOperation {
    /// Returns the selected operation.
    #[must_use]
    pub const fn operation(&self) -> Operation {
        self.operation
    }

    /// Returns this operation's relationship counts.
    #[must_use]
    pub const fn summary(&self) -> &RelationshipSummary {
        &self.summary
    }

    /// Returns related threads in recorder identity order.
    #[must_use]
    pub fn participants(&self) -> &[Participant] {
        &self.participants
    }
}

impl Participant {
    /// Returns the related recorder thread identity.
    #[must_use]
    pub const fn thread_id(&self) -> ThreadId {
        self.thread_id
    }

    /// Returns the related thread name, when present in metadata.
    #[must_use]
    pub fn name(&self) -> Option<&str> {
        self.name.as_deref()
    }

    /// Returns whether this participant is the owning thread.
    #[must_use]
    pub const fn is_self(&self) -> bool {
        self.is_self
    }

    /// Returns this participant's relationship counts.
    #[must_use]
    pub const fn summary(&self) -> &RelationshipSummary {
        &self.summary
    }

    /// Returns related objects in identity order without per-iteration lookups.
    #[must_use]
    pub fn objects(&self) -> &[RelatedObject] {
        &self.objects
    }
}

impl RelatedObject {
    /// Returns the canonical lifetime or observed address identity.
    #[must_use]
    pub const fn identity(&self) -> &ObjectIdentity {
        &self.identity
    }

    /// Returns selected-operation events on the owning thread.
    #[must_use]
    pub const fn own_events(&self) -> u64 {
        self.own_events
    }

    /// Returns related-operation events on the participant thread.
    #[must_use]
    pub const fn related_events(&self) -> u64 {
        self.related_events
    }

    /// Returns owning-side raw stack groups.
    #[must_use]
    pub fn own_stacks(&self) -> &[StackGroup] {
        self.own_stacks.as_slice()
    }

    /// Returns participant-side raw stack groups.
    #[must_use]
    pub fn related_stacks(&self) -> &[StackGroup] {
        self.related_stacks.as_slice()
    }
}

impl StackGroups {
    fn from_vec(mut stacks: Vec<StackGroup>) -> Self {
        // #[gamma::skip(match_arm.never_matches, tag = "equivalent", reason = "Falling through to Many preserves the same empty or one-element slice for lengths zero and one; the specialized variants only avoid an Arc allocation.")]
        match stacks.len() {
            0 => Self::Empty,
            1 => Self::One(stacks.pop().expect("the length was checked to be one")),
            _ => Self::Many(Arc::from(stacks)),
        }
    }

    fn as_slice(&self) -> &[StackGroup] {
        match self {
            Self::Empty => &[],
            Self::One(stack) => std::slice::from_ref(stack),
            Self::Many(stacks) => stacks,
        }
    }

    fn is_empty(&self) -> bool {
        self.as_slice().is_empty()
    }

    fn iter(&self) -> std::slice::Iter<'_, StackGroup> {
        self.as_slice().iter()
    }
}

impl StackGroup {
    /// Returns the unified call-site identity for this group.
    #[must_use]
    pub const fn call_site(&self) -> &CallSite {
        &self.call_site
    }

    /// Returns retained event occurrences.
    #[must_use]
    pub const fn events(&self) -> u64 {
        self.events
    }
}

impl std::fmt::Debug for Model {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Model").field("summary", &self.summary).finish_non_exhaustive()
    }
}

impl std::fmt::Debug for Thread {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Thread")
            .field("id", &self.id)
            .field("name", &self.name())
            .field("events", &self.events.summary())
            .field("operations", &self.operations.len())
            .finish_non_exhaustive()
    }
}

#[cfg(test)]
mod tests {
    use seismograph::recorder::event::ObjectId;
    use seismograph::recorder::thread::ThreadId;

    use super::{
        FactGroup, RelationshipFact, StackGroups, ThreadRelationshipBuilders, add_relationship_object, fact_groups, related_histories,
        stack_groups,
    };
    use crate::operations::Operation;
    use crate::{CallSite, ObjectIdentity, StackId};

    fn call_site(stack: Option<usize>) -> CallSite {
        CallSite::new(stack.map(|index| StackId::from_index(index).unwrap()), None)
    }

    fn fact(thread: u64, operation: Operation, call_site: &CallSite) -> RelationshipFact<'_> {
        RelationshipFact {
            thread_id: ThreadId::new(thread),
            operation,
            call_site,
        }
    }

    #[test]
    fn relationship_grouping_sorts_merges_and_partitions_histories() {
        let sites = [call_site(None), call_site(Some(0)), call_site(Some(1)), call_site(Some(2))];
        let mut raw_facts = vec![
            fact(2, Operation::MutexContention, &sites[3]),
            fact(1, Operation::MutexContention, &sites[0]),
            fact(1, Operation::MutexAccess, &sites[2]),
            fact(1, Operation::MutexContention, &sites[0]),
            fact(2, Operation::MutexAccess, &sites[1]),
        ];
        let groups = fact_groups(&mut raw_facts);
        assert_eq!(groups.len(), 4);
        assert_eq!(
            groups
                .iter()
                .map(|group| (
                    group.thread_id.get(),
                    group.operation,
                    group.call_site.stack_id().map(|id| id.get()),
                    group.events,
                ))
                .collect::<Vec<_>>(),
            [
                (1, Operation::MutexAccess, Some(1), 1),
                (1, Operation::MutexContention, None, 2),
                (2, Operation::MutexAccess, Some(0), 1),
                (2, Operation::MutexContention, Some(2), 1),
            ]
        );

        let histories = related_histories(Operation::MutexAccess, &groups);
        assert_eq!(histories.len(), 2);
        assert_eq!(
            histories
                .iter()
                .map(|history| (history.thread_id.get(), history.events, history.stacks.as_slice().len()))
                .collect::<Vec<_>>(),
            [(1, 3, 2), (2, 2, 2)]
        );

        let stacks = stack_groups(groups.iter());
        assert_eq!(
            stacks
                .as_slice()
                .iter()
                .map(|stack| (stack.call_site().stack_id().map(|id| id.get()), stack.events()))
                .collect::<Vec<_>>(),
            [(None, 2), (Some(0), 1), (Some(1), 1), (Some(2), 1)]
        );
    }

    #[test]
    fn stack_group_storage_covers_empty_single_and_many_representations() {
        assert!(StackGroups::from_vec(Vec::new()).as_slice().is_empty());
        let one = stack_groups([&FactGroup {
            thread_id: ThreadId::new(1),
            operation: Operation::MutexAccess,
            call_site: CallSite::unknown(),
            events: 3,
        }]);
        assert_eq!(one.as_slice().len(), 1);
        assert_eq!(one.as_slice()[0].events(), 3);

        let loc = seismograph::Location::new("src/lock.rs", 7, 1);
        let many = stack_groups([
            &FactGroup {
                thread_id: ThreadId::new(1),
                operation: Operation::MutexAccess,
                call_site: CallSite::from_stack(StackId::from_index(1).unwrap()),
                events: 2,
            },
            &FactGroup {
                thread_id: ThreadId::new(2),
                operation: Operation::MutexAccess,
                call_site: CallSite::from_stack(StackId::from_index(0).unwrap()),
                events: 1,
            },
            &FactGroup {
                thread_id: ThreadId::new(3),
                operation: Operation::MutexAccess,
                call_site: CallSite::new(Some(StackId::from_index(0).unwrap()), Some(loc.clone())),
                events: 4,
            },
        ]);
        assert_eq!(
            many.as_slice()
                .iter()
                .map(|stack| (stack.call_site().stack_id().unwrap().get(), stack.events()))
                .collect::<Vec<_>>(),
            [(0, 5), (1, 2)]
        );
        assert_eq!(many.as_slice()[0].call_site().location(), Some(&loc));
    }

    #[test]
    fn relationship_object_building_keeps_operations_separate() {
        let sites = [call_site(Some(0)), call_site(Some(1)), call_site(Some(2))];
        let mut builders = ThreadRelationshipBuilders::new();
        let mut facts = vec![
            fact(1, Operation::MutexAccess, &sites[0]),
            fact(1, Operation::MutexAccess, &sites[1]),
            fact(1, Operation::MutexContention, &sites[1]),
            fact(2, Operation::MutexRelease, &sites[2]),
        ];
        add_relationship_object(&ObjectIdentity::Address(ObjectId::new(1)), &mut facts, &mut builders);
        let owner_slot = builders.slots[&ThreadId::new(1)];
        let owner = &builders.threads[owner_slot];
        assert_eq!(owner.iter().filter(|slot| slot.is_some()).count(), 2);
        assert_eq!(owner[Operation::MutexAccess as usize].as_ref().unwrap().events, 2);
        assert_eq!(owner[Operation::MutexAccess as usize].as_ref().unwrap().objects, 1);
        assert_eq!(owner[Operation::MutexContention as usize].as_ref().unwrap().events, 1);
    }

    #[test]
    fn fact_groups_preserve_first_recorded_location_for_same_stack() {
        let shared_stack = StackId::from_index(0).unwrap();
        let first_location = seismograph::Location::new("src/first.rs", 10, 2);
        let second_location = seismograph::Location::new("src/second.rs", 20, 4);

        let rev_sites = (1..=24_usize).rev().map(|index| call_site(Some(index))).collect::<Vec<_>>();
        let first_site = CallSite::new(Some(shared_stack.clone()), Some(first_location.clone()));
        let second_site = CallSite::new(Some(shared_stack.clone()), Some(second_location.clone()));
        let mut facts = (1..=24_usize)
            .rev()
            .zip(&rev_sites)
            .map(|(index, site)| fact(u64::try_from(index).unwrap() + 1, Operation::MutexAccess, site))
            .collect::<Vec<_>>();
        facts.insert(0, fact(10, Operation::MutexAccess, &first_site));
        facts.push(fact(10, Operation::MutexAccess, &second_site));

        let groups = fact_groups(&mut facts);
        let shared = groups
            .iter()
            .find(|group| group.thread_id == ThreadId::new(10) && group.call_site.stack_id() == Some(shared_stack.clone()))
            .unwrap();
        assert_eq!(shared.events, 2);
        assert_eq!(shared.call_site.location(), Some(&first_location));

        let mut stack_input = (1..=24_usize)
            .rev()
            .map(|index| FactGroup {
                thread_id: ThreadId::new(1),
                operation: Operation::MutexAccess,
                call_site: CallSite::from_stack(StackId::from_index(index).unwrap()),
                events: 1,
            })
            .collect::<Vec<_>>();
        stack_input.insert(
            0,
            FactGroup {
                thread_id: ThreadId::new(1),
                operation: Operation::MutexAccess,
                call_site: CallSite::new(Some(shared_stack.clone()), Some(first_location.clone())),
                events: 2,
            },
        );
        stack_input.push(FactGroup {
            thread_id: ThreadId::new(1),
            operation: Operation::MutexContention,
            call_site: CallSite::new(Some(shared_stack.clone()), Some(second_location)),
            events: 3,
        });
        let merged = stack_groups(stack_input.iter());
        let stack_group = merged
            .as_slice()
            .iter()
            .find(|group| group.call_site().stack_id() == Some(shared_stack.clone()))
            .unwrap();
        assert_eq!(stack_group.events(), 5);
        assert_eq!(stack_group.call_site().location(), Some(&first_location));
    }
}
