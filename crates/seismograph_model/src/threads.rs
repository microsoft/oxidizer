// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Logical threads and their retained event collections.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use foldhash::{HashMap, HashMapExt};
use seismograph::recorder::event::ObjectId;
use seismograph::recorder::thread::{ThreadId, ThreadLog};

use crate::allocations::{self, LifetimeId};
use crate::build::{EventObservation, EventObserver};
use crate::capture::Storage;
use crate::operations::Operation;
use crate::{EventCollection, EventSummary, StackId, primitives};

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

/// Summary of one logical thread.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ThreadSummary {
    /// Event counts for this thread.
    pub events: EventSummary,
    operation_groups: u64,
}

impl ThreadSummary {
    /// Returns operation groups with retained relationship evidence.
    #[must_use]
    pub const fn operation_groups(&self) -> u64 {
        self.operation_groups
    }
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
    summary: ThreadSummary,
    events: EventCollection,
    operations: Box<[ThreadOperation]>,
}

/// Counts for one thread relationship aggregate.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct RelationshipSummary {
    events: u64,
    objects: u64,
    participants: u64,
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

    /// Returns distinct related threads.
    #[must_use]
    pub const fn participants(&self) -> u64 {
        self.participants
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

/// Typed identity used by a thread relationship.
#[derive(Clone, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub enum ObjectIdentity {
    /// Canonical allocation lifetime identity.
    Allocation(LifetimeId),
    /// Same-family observed primitive address.
    Address(ObjectId),
}

impl ObjectIdentity {
    /// Returns the evidence limit for this identity.
    #[must_use]
    pub const fn evidence_note(&self) -> &'static str {
        match self {
            Self::Allocation(_) => "Retained allocation lifetime; missing endpoints can hide the full lifetime",
            Self::Address(_) => "Same-family address observations; address reuse can represent multiple object lifetimes",
        }
    }
}

/// One object shared between an owning thread and a related participant.
#[derive(Debug)]
pub struct RelatedObject {
    identity: ObjectIdentity,
    own_events: u64,
    related_events: u64,
    total_events: u64,
    own_stacks: Arc<[StackGroup]>,
    related_stacks: Arc<[StackGroup]>,
}

/// Exact raw stack membership for one side of a relationship.
#[derive(Debug)]
pub struct StackGroup {
    stack_id: Option<StackId>,
    events: u64,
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
        let owner_threads = self
            .threads
            .iter()
            .filter(|(_, thread)| !selected || !thread.events.is_empty())
            .map(|(&id, _)| id)
            .collect::<BTreeSet<_>>();
        let names = storage
            .thread_logs
            .iter()
            .filter(|log| !log.name.is_empty())
            .map(|log| (log.thread_id, log.name.clone()))
            .collect::<BTreeMap<_, _>>();
        let mut operations = relationship_operations(allocations, primitives, &owner_threads, &names);
        let threads = self
            .threads
            .into_iter()
            .filter(|(_, thread)| !selected || !thread.events.is_empty())
            .map(|(id, thread)| {
                let retained = u64::try_from(thread.events.len()).unwrap_or(u64::MAX);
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
                    summary: ThreadSummary {
                        events: events_summary.clone(),
                        operation_groups: u64::try_from(operations.len()).unwrap_or(u64::MAX),
                    },
                    events: EventCollection::new(Arc::clone(storage), thread.events, events_summary),
                    operations,
                }
            })
            .collect::<Vec<_>>()
            .into_boxed_slice();
        Model {
            summary: Summary {
                threads: u64::try_from(threads.len()).unwrap_or(u64::MAX),
                metadata_threads: u64::try_from(metadata_threads).unwrap_or(u64::MAX),
                event_threads: u64::try_from(event_threads).unwrap_or(u64::MAX),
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

    /// Returns this thread's summary.
    #[must_use]
    pub fn summary(&self) -> &ThreadSummary {
        &self.summary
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

#[derive(Clone, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
enum RelationshipObject {
    Allocation(u64),
    Address(ObjectId),
}

struct RelationshipFact {
    thread_id: ThreadId,
    operation: Operation,
    stack_id: Option<StackId>,
}

struct FactGroup {
    thread_id: ThreadId,
    operation: Operation,
    stack_id: Option<StackId>,
    events: u64,
}

struct ParticipantHistory {
    thread_id: ThreadId,
    events: u64,
    stacks: Arc<[StackGroup]>,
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
    owner_threads: &BTreeSet<ThreadId>,
    names: &BTreeMap<ThreadId, String>,
) -> BTreeMap<ThreadId, Box<[ThreadOperation]>> {
    let mut builders = BTreeMap::<ThreadId, BTreeMap<Operation, ThreadOperationBuilder>>::new();
    for (object, facts) in relationship_objects(allocations, primitives) {
        add_relationship_object(object, facts, owner_threads, &mut builders);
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
                            objects: u64::try_from(participant.objects.len()).unwrap_or(u64::MAX),
                            participants: 1,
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
                        participants: u64::try_from(participants.len()).unwrap_or(u64::MAX),
                    },
                    participants,
                });
            }
            debug_assert!(operations.is_empty());
            (thread_id, finished.into_boxed_slice())
        })
        .collect()
}

fn relationship_objects(
    allocations: &allocations::Model,
    primitives: &primitives::Model,
) -> Vec<(RelationshipObject, Vec<RelationshipFact>)> {
    let expected_facts = allocations.records().len().saturating_add(primitives.facts().len());
    let mut objects = HashMap::<RelationshipObject, Vec<RelationshipFact>>::with_capacity(expected_facts / 2);
    for record in allocations.records() {
        objects
            .entry(RelationshipObject::Allocation(record.lifetime_id().get()))
            .or_default()
            .push(RelationshipFact {
                thread_id: record.recorder_thread_id(),
                operation: record.operation(),
                stack_id: record.stack_id(),
            });
    }
    for fact in primitives.facts() {
        objects
            .entry(RelationshipObject::Address(fact.object_id))
            .or_default()
            .push(RelationshipFact {
                thread_id: fact.thread_id,
                operation: fact.operation,
                stack_id: fact.stack_id.clone(),
            });
    }
    let mut objects = objects.into_iter().collect::<Vec<_>>();
    objects.sort_unstable_by(|(left, _), (right, _)| left.cmp(right));
    objects
}

fn add_relationship_object(
    object: RelationshipObject,
    facts: Vec<RelationshipFact>,
    owner_threads: &BTreeSet<ThreadId>,
    builders: &mut BTreeMap<ThreadId, BTreeMap<Operation, ThreadOperationBuilder>>,
) {
    let groups = fact_groups(facts);
    let mut histories = BTreeMap::<Operation, Vec<ParticipantHistory>>::new();
    let mut start = 0;
    while start < groups.len() {
        let thread_id = groups[start].thread_id;
        let operation = groups[start].operation;
        let mut end = start + 1;
        while end < groups.len() && groups[end].thread_id == thread_id && groups[end].operation == operation {
            end += 1;
        }
        if owner_threads.contains(&thread_id) {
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
                    identity: object.identity(),
                    own_events,
                    related_events: history.events,
                    total_events: own_events.saturating_add(history.events),
                    own_stacks: Arc::clone(&own_stacks),
                    related_stacks: Arc::clone(&history.stacks),
                });
            }
        }
        start = end;
    }
}

fn fact_groups(mut facts: Vec<RelationshipFact>) -> Vec<FactGroup> {
    facts.sort_unstable_by(|left, right| {
        left.thread_id
            .cmp(&right.thread_id)
            .then_with(|| left.operation.cmp(&right.operation))
            .then_with(|| left.stack_id.cmp(&right.stack_id))
    });
    let mut groups = Vec::<FactGroup>::with_capacity(facts.len());
    for fact in facts {
        if let Some(group) = groups.last_mut() {
            if group.thread_id == fact.thread_id && group.operation == fact.operation && group.stack_id == fact.stack_id {
                group.events = group.events.saturating_add(1);
                continue;
            }
        }
        groups.push(FactGroup {
            thread_id: fact.thread_id,
            operation: fact.operation,
            stack_id: fact.stack_id,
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
        let mut end = start + 1;
        while end < groups.len() && groups[end].thread_id == thread_id {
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
        start = end;
    }
    histories
}

fn stack_groups<'a>(groups: impl IntoIterator<Item = &'a FactGroup>) -> Arc<[StackGroup]> {
    let mut counts = groups
        .into_iter()
        .map(|group| (group.stack_id.clone(), group.events))
        .collect::<Vec<_>>();
    counts.sort_unstable_by(|(left, _), (right, _)| left.cmp(right));
    let mut stacks = Vec::<StackGroup>::with_capacity(counts.len());
    for (stack_id, events) in counts {
        if let Some(stack) = stacks.last_mut() {
            if stack.stack_id == stack_id {
                stack.events = stack.events.saturating_add(events);
                continue;
            }
        }
        stacks.push(StackGroup { stack_id, events });
    }
    Arc::from(stacks)
}

impl RelationshipObject {
    fn identity(&self) -> ObjectIdentity {
        match self {
            Self::Allocation(id) => ObjectIdentity::Allocation(LifetimeId::from_raw(*id)),
            Self::Address(id) => ObjectIdentity::Address(*id),
        }
    }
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

    /// Returns related objects without per-iteration identity lookups.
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

    /// Returns the saturated sum of own and related events.
    #[must_use]
    pub const fn total_events(&self) -> u64 {
        self.total_events
    }

    /// Returns owning-side raw stack groups.
    #[must_use]
    pub fn own_stacks(&self) -> &[StackGroup] {
        &self.own_stacks
    }

    /// Returns participant-side raw stack groups.
    #[must_use]
    pub fn related_stacks(&self) -> &[StackGroup] {
        &self.related_stacks
    }
}

impl StackGroup {
    /// Returns the exact raw stack identity, including the no-stack group.
    #[must_use]
    pub fn stack_id(&self) -> Option<StackId> {
        self.stack_id.clone()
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
            .field("summary", &self.summary)
            .finish_non_exhaustive()
    }
}
