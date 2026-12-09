// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Logical threads and their retained event collections.

use std::collections::BTreeMap;
use std::sync::Arc;

use foldhash::{HashMap, HashMapExt};
use seismograph::recorder::thread::{ThreadId, ThreadLog};

use crate::build::{EventObservation, EventObserver};
use crate::capture::Storage;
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
    objects: Box<[RelatedObject]>,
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
    threads: BTreeMap<ThreadId, ThreadBuilder>,
    selected: bool,
}

struct ThreadBuilder {
    name_log_index: Option<usize>,
    has_metadata: bool,
    reported: Option<u64>,
    lost: Option<u64>,
    events: Vec<usize>,
}

impl Builder {
    pub(crate) fn new(logs: &[ThreadLog]) -> Self {
        let mut threads = BTreeMap::<ThreadId, ThreadBuilder>::new();
        for (index, log) in logs.iter().enumerate() {
            let thread = threads.entry(log.thread_id).or_insert_with(ThreadBuilder::new);
            thread.has_metadata = true;
            thread.reported = Some(thread.reported.map_or(log.total_events, |value| value.max(log.total_events)));
            thread.lost = Some(thread.lost.map_or(log.lost_events, |value| value.max(log.lost_events)));
            if thread.name_log_index.is_none() && !log.name.is_empty() {
                thread.name_log_index = Some(index);
            }
        }
        Self { threads, selected: false }
    }

    pub(crate) fn new_selected(logs: &[ThreadLog]) -> Self {
        let mut threads = BTreeMap::<ThreadId, ThreadBuilder>::new();
        for (index, log) in logs.iter().enumerate() {
            let thread = threads.entry(log.thread_id).or_insert_with(ThreadBuilder::new);
            if thread.name_log_index.is_none() && !log.name.is_empty() {
                thread.name_log_index = Some(index);
            }
        }
        Self { threads, selected: true }
    }

    pub(crate) fn finish(
        self,
        storage: &Arc<Storage>,
        capture_events: EventSummary,
        allocations: &allocations::Model,
        primitives: &primitives::Model,
    ) -> Model {
        let selected = self.selected;
        let metadata_threads = self.threads.values().filter(|thread| thread.has_metadata).count();
        let event_threads = self.threads.values().filter(|thread| !thread.events.is_empty()).count();
        let names = storage
            .thread_logs
            .iter()
            .filter(|log| !log.name.is_empty())
            .map(|log| (log.thread_id, log.name.clone()))
            .collect::<BTreeMap<_, _>>();
        let mut operations = relationship_operations(allocations, primitives, &names);
        let threads = self
            .threads
            .into_iter()
            .filter(|(_, thread)| !selected || !thread.events.is_empty())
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
                    events: EventCollection::new(Arc::clone(storage), thread.events, events_summary),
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
        self.threads
            .entry(event.thread_id)
            .or_insert_with(ThreadBuilder::new)
            .events
            .push(event.index);
    }
}

impl ThreadBuilder {
    fn new() -> Self {
        Self {
            name_log_index: None,
            has_metadata: false,
            reported: None,
            lost: None,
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

    /// Returns operation relationships with pre-resolved participants and objects.
    #[must_use]
    pub fn operations(&self) -> &[ThreadOperation] {
        &self.operations
    }
}

struct RelationshipFact {
    thread_id: ThreadId,
    operation: Operation,
    call_site: CallSite,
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
    participants: BTreeMap<ThreadId, ParticipantBuilder>,
}

#[derive(Default)]
struct ParticipantBuilder {
    events: u64,
    objects: Vec<RelatedObject>,
}

fn relationship_operations(
    allocations: &allocations::Model,
    primitives: &primitives::Model,
    names: &BTreeMap<ThreadId, String>,
) -> BTreeMap<ThreadId, Box<[ThreadOperation]>> {
    let mut builders = BTreeMap::<ThreadId, BTreeMap<Operation, ThreadOperationBuilder>>::new();
    for (object, facts) in relationship_objects(allocations, primitives) {
        add_relationship_object(&object, facts, &mut builders);
    }
    builders
        .into_iter()
        .map(|(thread_id, mut operations)| {
            let mut finished = Vec::with_capacity(operations.len());
            for operation in Operation::ALL {
                let Some(builder) = operations.remove(&operation) else {
                    continue;
                };
                let participants = builder
                    .participants
                    .into_iter()
                    .map(|(participant_id, participant)| Participant {
                        thread_id: participant_id,
                        name: names.get(&participant_id).cloned(),
                        is_self: participant_id == thread_id,
                        summary: RelationshipSummary {
                            events: participant.events,
                            objects: u64::try_from(participant.objects.len()).unwrap_or(
                                // #[gamma::skip(expr.decrement, tag = "unreachable", reason = "usize is at most 64 bits on every Rust target, so this conversion fallback cannot execute.")]
                                u64::MAX,
                            ),
                        },
                        objects: participant.objects.into_boxed_slice(),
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
            debug_assert!(operations.is_empty());
            (thread_id, finished.into_boxed_slice())
        })
        .collect()
}

fn relationship_objects(allocations: &allocations::Model, primitives: &primitives::Model) -> Vec<(ObjectIdentity, Vec<RelationshipFact>)> {
    let expected_facts = allocations.records().len().saturating_add(primitives.facts().len());
    // #[gamma::skip(arith.div_to_mul, arith.div_to_rem, literal.int_decrement, literal.int_increment, tag = "equivalent", reason = "This division only provides a HashMap capacity hint; it does not affect relationship contents or ordering.")]
    let mut objects = HashMap::<ObjectIdentity, Vec<RelationshipFact>>::with_capacity(expected_facts / 2);
    for record in allocations.records() {
        objects
            .entry(ObjectIdentity::Allocation(record.lifetime_id()))
            .or_default()
            .push(RelationshipFact {
                thread_id: record.recorder_thread_id(),
                operation: record.operation(),
                call_site: record.call_site().clone(),
            });
    }
    for fact in primitives.facts() {
        objects
            .entry(ObjectIdentity::Address(fact.object_id))
            .or_default()
            .push(RelationshipFact {
                thread_id: fact.thread_id,
                operation: fact.operation,
                call_site: fact.call_site.clone(),
            });
    }
    let mut objects = objects.into_iter().collect::<Vec<_>>();
    objects.sort_unstable_by(|(left, _), (right, _)| left.cmp(right));
    objects
}

fn add_relationship_object(
    object: &ObjectIdentity,
    facts: Vec<RelationshipFact>,
    builders: &mut BTreeMap<ThreadId, BTreeMap<Operation, ThreadOperationBuilder>>,
) {
    let groups = fact_groups(facts);
    let mut histories = BTreeMap::<Operation, Vec<ParticipantHistory>>::new();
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
        let related = histories.entry(operation).or_insert_with(|| related_histories(operation, &groups));
        let operation_builder = builders.entry(thread_id).or_default().entry(operation).or_default();
        operation_builder.events = operation_builder.events.saturating_add(own_events);
        operation_builder.objects = operation_builder.objects.saturating_add(1);
        for history in related {
            let participant = operation_builder.participants.entry(history.thread_id).or_default();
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

fn fact_groups(mut facts: Vec<RelationshipFact>) -> Vec<FactGroup> {
    facts.sort_by(|left, right| {
        left.thread_id
            .cmp(&right.thread_id)
            .then_with(|| left.operation.cmp(&right.operation))
            .then_with(|| left.call_site.cmp(&right.call_site))
    });
    let mut groups = Vec::<FactGroup>::with_capacity(facts.len());
    for fact in facts {
        if let Some(group) = groups.last_mut()
            && group.thread_id == fact.thread_id
            && group.operation == fact.operation
            && group.call_site == fact.call_site
        {
            group.call_site.merge_location(fact.call_site.location());
            group.events = group.events.saturating_add(1);
            continue;
        }
        groups.push(FactGroup {
            thread_id: fact.thread_id,
            operation: fact.operation,
            call_site: fact.call_site,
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
    let mut counts = groups
        .into_iter()
        .map(|group| (group.call_site.clone(), group.events))
        .collect::<Vec<_>>();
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
    use std::collections::BTreeMap;

    use seismograph::recorder::event::ObjectId;
    use seismograph::recorder::thread::ThreadId;

    use super::{
        FactGroup, RelationshipFact, StackGroups, ThreadOperationBuilder, add_relationship_object, fact_groups, related_histories,
        stack_groups,
    };
    use crate::operations::Operation;
    use crate::{CallSite, ObjectIdentity, StackId};

    fn fact(thread: u64, operation: Operation, stack: Option<usize>) -> RelationshipFact {
        RelationshipFact {
            thread_id: ThreadId::new(thread),
            operation,
            call_site: CallSite::new(stack.map(|index| StackId::from_index(index).unwrap()), None),
        }
    }

    #[test]
    fn relationship_grouping_sorts_merges_and_partitions_histories() {
        let groups = fact_groups(vec![
            fact(2, Operation::MutexContention, Some(2)),
            fact(1, Operation::MutexContention, None),
            fact(1, Operation::MutexAccess, Some(1)),
            fact(1, Operation::MutexContention, None),
            fact(2, Operation::MutexAccess, Some(0)),
        ]);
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
        let mut builders = BTreeMap::<ThreadId, BTreeMap<Operation, ThreadOperationBuilder>>::new();
        add_relationship_object(
            &ObjectIdentity::Address(ObjectId::new(1)),
            vec![
                fact(1, Operation::MutexAccess, Some(0)),
                fact(1, Operation::MutexAccess, Some(1)),
                fact(1, Operation::MutexContention, Some(1)),
                fact(2, Operation::MutexRelease, Some(2)),
            ],
            &mut builders,
        );
        let owner = builders.get(&ThreadId::new(1)).unwrap();
        assert_eq!(owner.len(), 2);
        assert_eq!(owner.get(&Operation::MutexAccess).unwrap().events, 2);
        assert_eq!(owner.get(&Operation::MutexAccess).unwrap().objects, 1);
        assert_eq!(owner.get(&Operation::MutexContention).unwrap().events, 1);
    }

    #[test]
    fn fact_groups_preserve_first_recorded_location_for_same_stack() {
        let shared_stack = StackId::from_index(0).unwrap();
        let first_location = seismograph::Location::new("src/first.rs", 10, 2);
        let second_location = seismograph::Location::new("src/second.rs", 20, 4);

        let mut facts = (1..=24_usize)
            .rev()
            .map(|index| fact(u64::try_from(index).unwrap() + 1, Operation::MutexAccess, Some(index)))
            .collect::<Vec<_>>();
        facts.insert(
            0,
            RelationshipFact {
                thread_id: ThreadId::new(10),
                operation: Operation::MutexAccess,
                call_site: CallSite::new(Some(shared_stack.clone()), Some(first_location.clone())),
            },
        );
        facts.push(RelationshipFact {
            thread_id: ThreadId::new(10),
            operation: Operation::MutexAccess,
            call_site: CallSite::new(Some(shared_stack.clone()), Some(second_location.clone())),
        });

        let groups = fact_groups(facts);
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
