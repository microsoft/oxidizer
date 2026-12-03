// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Task-attributed operations and canonical related object histories.

use std::collections::{BTreeMap, HashMap};

use seismograph::recorder::event::{EventKind, EventPayload, EventSequence, EventTimestamp, ObjectId};
use seismograph::recorder::thread::ThreadId;

use crate::allocations::Model as Allocations;
use crate::operations::{Family, Operation};
use crate::runtime::{Model as RuntimeModel, PollId, TaskKey};
use crate::{EventCollection, EventId, ObjectIdentity};

/// Summary of task-attributed operation events.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct Summary {
    attributed: u64,
    unassigned: u64,
    ambiguous: u64,
}

impl Summary {
    /// Returns operation events with one confident task actor.
    #[must_use]
    pub const fn attributed(&self) -> u64 {
        self.attributed
    }

    /// Returns operation events outside a complete eligible poll or execution.
    #[must_use]
    pub const fn unassigned(&self) -> u64 {
        self.unassigned
    }

    /// Returns operation events covered by conflicting actor evidence.
    #[must_use]
    pub const fn ambiguous(&self) -> u64 {
        self.ambiguous
    }
}

/// Eager task operation and related-history model.
pub struct Model {
    summary: Summary,
    tasks: BTreeMap<TaskKey, TaskHistory>,
    histories: Box<[ObjectHistory]>,
}

/// Operations confidently attributed to one task.
#[derive(Debug)]
pub struct TaskHistory {
    key: TaskKey,
    events: u64,
    operations: Box<[TaskOperation]>,
}

/// Occurrences of one operation attributed to one task.
#[derive(Debug)]
pub struct TaskOperation {
    operation: Operation,
    occurrences: Box<[Occurrence]>,
}

/// One actor occurrence with its canonical related object history.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Occurrence {
    event_id: EventId,
    history_id: HistoryId,
    identity: ObjectIdentity,
    poll_id: Option<PollId>,
}

/// Capture-scoped identity of one related object history.
#[derive(Clone, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct HistoryId(u64);

impl HistoryId {
    fn index(&self) -> Option<usize> {
        usize::try_from(self.0).ok()
    }
}

/// One canonical allocation lifetime or bounded same-family object history.
#[derive(Debug)]
pub struct ObjectHistory {
    id: HistoryId,
    family: Family,
    identity: ObjectIdentity,
    events: HistoryEvents,
}

/// One operation event in a related object history.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct HistoryEvent {
    event_id: EventId,
    operation: Operation,
    actor: Option<TaskKey>,
    poll_id: Option<PollId>,
    ambiguous: bool,
    boundary_start: Option<EventId>,
    boundary_finish: Option<EventId>,
}

#[derive(Debug, Eq, PartialEq)]
struct Actor {
    task: TaskKey,
    poll_id: Option<PollId>,
    boundary_start: Option<EventId>,
    boundary_finish: Option<EventId>,
}

struct Draft {
    key: (Family, ObjectIdentity),
    event_id: EventId,
    timestamp: EventTimestamp,
    thread_id: ThreadId,
    sequence: EventSequence,
    operation: Operation,
    actor: Option<usize>,
    ambiguous: bool,
}

#[derive(Clone, Copy, Eq, PartialEq)]
struct ActorSelection(u32);

struct ActorIndex {
    facts: Vec<Actor>,
    by_event: Vec<ActorSelection>,
}

#[derive(Debug)]
enum HistoryEvents {
    One(HistoryEvent),
    Many(Box<[HistoryEvent]>),
}

impl Model {
    pub(crate) fn new(events: &EventCollection, runtime: &RuntimeModel, allocations: &Allocations) -> Self {
        let actors = actors(runtime, events.storage.events.len());
        let (mut drafts, summary) = collect_drafts(events, allocations, &actors);
        let histories = object_histories(&mut drafts, &actors);
        let tasks = task_histories(&histories, events);
        Self {
            summary,
            tasks,
            histories: histories.into_boxed_slice(),
        }
    }

    pub(crate) fn project(events: &EventCollection, capture: &Self) -> Self {
        let mut summary = Summary::default();
        let mut histories = Vec::new();
        for history in &capture.histories {
            let projected = history
                .events()
                .iter()
                .filter(|event| events.get(&event.event_id).is_some())
                .map(|event| {
                    if event.ambiguous {
                        summary.ambiguous = summary.ambiguous.saturating_add(1);
                    } else if event.actor.is_some() {
                        summary.attributed = summary.attributed.saturating_add(1);
                    } else {
                        summary.unassigned = summary.unassigned.saturating_add(1);
                    }
                    HistoryEvent {
                        event_id: event.event_id.clone(),
                        operation: event.operation,
                        actor: event.actor.clone(),
                        poll_id: event.poll_id.clone(),
                        ambiguous: event.ambiguous,
                        boundary_start: event.boundary_start.as_ref().filter(|id| events.get(id).is_some()).cloned(),
                        boundary_finish: event.boundary_finish.as_ref().filter(|id| events.get(id).is_some()).cloned(),
                    }
                })
                .collect::<Vec<_>>();
            if projected.is_empty() {
                continue;
            }
            histories.push(ObjectHistory {
                // #[gamma::skip(expr.decrement, reason = "A usize history count always fits in u64 on supported Rust targets.")]
                id: HistoryId(u64::try_from(histories.len()).unwrap_or(u64::MAX)),
                family: history.family,
                identity: history.identity.clone(),
                events: HistoryEvents::from_vec(projected),
            });
        }
        let tasks = task_histories(&histories, events);
        Self {
            summary,
            tasks,
            histories: histories.into_boxed_slice(),
        }
    }

    /// Returns task-history totals.
    #[must_use]
    pub const fn summary(&self) -> &Summary {
        &self.summary
    }

    /// Finds operation history for one task.
    #[must_use]
    pub fn task(&self, key: &TaskKey) -> Option<&TaskHistory> {
        self.tasks.get(key)
    }

    /// Returns canonical object histories in deterministic identity order.
    #[must_use]
    pub fn histories(&self) -> &[ObjectHistory] {
        &self.histories
    }

    /// Finds one canonical related object history.
    #[must_use]
    pub fn history(&self, id: &HistoryId) -> Option<&ObjectHistory> {
        id.index().and_then(|index| self.histories.get(index))
    }
}

impl std::fmt::Debug for Model {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Model")
            .field("summary", &self.summary)
            .field("tasks", &self.tasks.len())
            .field("histories", &self.histories.len())
            .finish()
    }
}

impl TaskHistory {
    /// Returns the task identity.
    #[must_use]
    pub const fn key(&self) -> &TaskKey {
        &self.key
    }

    /// Returns confidently attributed operation occurrences.
    #[must_use]
    pub const fn events(&self) -> u64 {
        self.events
    }

    /// Returns operations in stable operation order.
    #[must_use]
    pub fn operations(&self) -> &[TaskOperation] {
        &self.operations
    }
}

impl TaskOperation {
    /// Returns the operation.
    #[must_use]
    pub const fn operation(&self) -> Operation {
        self.operation
    }

    /// Returns actor occurrences in chronological history order.
    #[must_use]
    pub fn occurrences(&self) -> &[Occurrence] {
        &self.occurrences
    }
}

impl Occurrence {
    /// Returns the source event identity.
    #[must_use]
    pub const fn event_id(&self) -> &EventId {
        &self.event_id
    }

    /// Returns the canonical related-history identity.
    #[must_use]
    pub const fn history_id(&self) -> &HistoryId {
        &self.history_id
    }

    /// Returns the allocation lifetime or primitive address.
    #[must_use]
    pub const fn identity(&self) -> &ObjectIdentity {
        &self.identity
    }

    /// Returns the complete poll identity, when the occurrence belongs to one.
    #[must_use]
    pub const fn poll_id(&self) -> Option<&PollId> {
        self.poll_id.as_ref()
    }
}

impl ObjectHistory {
    /// Returns the history identity.
    #[must_use]
    pub const fn id(&self) -> &HistoryId {
        &self.id
    }

    /// Returns the object family.
    #[must_use]
    pub const fn family(&self) -> Family {
        self.family
    }

    /// Returns the canonical lifetime or object identity.
    #[must_use]
    pub const fn identity(&self) -> &ObjectIdentity {
        &self.identity
    }

    /// Returns related events in chronological order.
    #[must_use]
    pub fn events(&self) -> &[HistoryEvent] {
        self.events.as_slice()
    }
}

impl HistoryEvent {
    /// Returns the source event identity.
    #[must_use]
    pub const fn event_id(&self) -> &EventId {
        &self.event_id
    }

    /// Returns the operation.
    #[must_use]
    pub const fn operation(&self) -> Operation {
        self.operation
    }

    /// Returns the confident actor, when retained.
    #[must_use]
    pub const fn actor(&self) -> Option<&TaskKey> {
        self.actor.as_ref()
    }

    /// Returns the complete poll identity, when retained.
    #[must_use]
    pub const fn poll_id(&self) -> Option<&PollId> {
        self.poll_id.as_ref()
    }

    /// Returns whether conflicting evidence prevents actor attribution.
    #[must_use]
    pub const fn ambiguous(&self) -> bool {
        self.ambiguous
    }

    /// Returns the retained actor-boundary events used for relative stack display.
    #[must_use]
    pub const fn boundaries(&self) -> (Option<&EventId>, Option<&EventId>) {
        (self.boundary_start.as_ref(), self.boundary_finish.as_ref())
    }
}

fn collect_drafts(events: &EventCollection, allocations: &Allocations, actors: &ActorIndex) -> (Vec<Draft>, Summary) {
    let mut allocation_lifetimes = vec![None; events.storage.events.len()];
    for record in allocations.records() {
        let index = usize::try_from(record.event_id().get()).expect("validated event identities fit the platform index");
        allocation_lifetimes[index] = Some(record.lifetime_id());
    }
    let concrete_lock_families = events
        .iter()
        .filter_map(|event| {
            let operation = Operation::from_event_kind(event.kind())?;
            let family = operation.family();
            matches!(family, Family::Mutex | Family::RwLock)
                .then(|| object_id(event.payload()).map(|id| (id.get(), family)))
                .flatten()
        })
        .collect::<HashMap<_, _>>();
    let mut drafts = Vec::with_capacity(events.len());
    let mut summary = Summary::default();
    for event in events.iter() {
        let Some(operation) = Operation::from_event_kind(event.kind()) else {
            continue;
        };
        let event_id = event.id();
        let selection = actors.selection(&event_id);
        let (actor, ambiguous) = if selection == ActorSelection::UNASSIGNED {
            summary.unassigned = summary.unassigned.saturating_add(1);
            (None, false)
        } else if selection == ActorSelection::AMBIGUOUS {
            summary.ambiguous = summary.ambiguous.saturating_add(1);
            (None, true)
        } else {
            let actor = selection.index().expect("all non-reserved actor selections contain an index");
            summary.attributed = summary.attributed.saturating_add(1);
            (Some(actor), false)
        };

        let key = if operation.family() == Family::Allocation {
            let Some(lifetime) = usize::try_from(event_id.get())
                .ok()
                .and_then(|index| allocation_lifetimes.get(index))
                .and_then(Option::as_ref)
            else {
                continue;
            };
            (Family::Allocation, ObjectIdentity::Allocation(lifetime.clone()))
        } else {
            let Some(object_id) = object_id(event.payload()) else {
                continue;
            };
            let family = if operation.family() == Family::UnknownLock {
                concrete_lock_families.get(&object_id.get()).copied().unwrap_or(Family::UnknownLock)
            } else {
                operation.family()
            };
            (family, ObjectIdentity::Address(object_id))
        };
        drafts.push(Draft {
            key,
            event_id,
            timestamp: event.timestamp(),
            thread_id: event.thread_id(),
            sequence: event.sequence(),
            operation,
            actor,
            ambiguous,
        });
    }
    (drafts, summary)
}

fn object_histories(drafts: &mut [Draft], actors: &ActorIndex) -> Vec<ObjectHistory> {
    drafts.sort_unstable_by(|left, right| {
        left.key.cmp(&right.key).then_with(|| {
            (left.timestamp, left.thread_id, left.sequence, left.event_id.get()).cmp(&(
                right.timestamp,
                right.thread_id,
                right.sequence,
                right.event_id.get(),
            ))
        })
    });
    // #[gamma::skip(arith.div_to_mul, arith.div_to_rem, literal.int_decrement, literal.int_increment, reason = "This value changes only the initial allocation capacity.")]
    let mut histories = Vec::with_capacity(drafts.len() / 2);
    let mut group_start = 0;
    while group_start < drafts.len() {
        // #[gamma::skip(arith.add_to_mul, literal.int_decrement, reason = "Starting at group_start instead of group_start + 1 only rechecks the first equal key before advancing.")]
        let mut group_end = group_start + 1;
        // #[gamma::skip(cond.negate, reason = "Negating the condition keeps incrementing after the group ends because the out-of-range comparison remains false before negation.")]
        while group_end < drafts.len() && drafts[group_end].key == drafts[group_start].key {
            // #[gamma::skip(stmt.delete_assign, literal.int_decrement, reason = "Without a positive increment, the loop repeats the same group member forever.")]
            group_end += 1;
        }
        let group = &drafts[group_start..group_end];
        let (family, identity) = &group[0].key;
        for range in history_ranges(*family, group) {
            // #[gamma::skip(expr.decrement, reason = "A usize history count always fits in u64 on supported Rust targets.")]
            let id = HistoryId(u64::try_from(histories.len()).unwrap_or(u64::MAX));
            let mut history_events = Vec::with_capacity(range.len());
            for draft in &group[range] {
                let actor = draft.actor.map(|actor| &actors.facts[actor]);
                history_events.push(HistoryEvent {
                    event_id: draft.event_id.clone(),
                    operation: draft.operation,
                    actor: actor.map(|actor| actor.task.clone()),
                    poll_id: actor.and_then(|actor| actor.poll_id.clone()),
                    ambiguous: draft.ambiguous,
                    boundary_start: actor.and_then(|actor| actor.boundary_start.clone()),
                    boundary_finish: actor.and_then(|actor| actor.boundary_finish.clone()),
                });
            }
            histories.push(ObjectHistory {
                id,
                family: *family,
                identity: identity.clone(),
                events: HistoryEvents::from_vec(history_events),
            });
        }
        // #[gamma::skip(stmt.delete_assign, reason = "Deleting this update repeats the same object group forever.")]
        group_start = group_end;
    }
    histories
}

fn task_histories(histories: &[ObjectHistory], events: &EventCollection) -> BTreeMap<TaskKey, TaskHistory> {
    let mut tasks = BTreeMap::<TaskKey, BTreeMap<Operation, Vec<Occurrence>>>::new();
    for history in histories {
        for event in history.events.as_slice() {
            let Some(task) = event.actor.as_ref().filter(|_| !event.ambiguous) else {
                continue;
            };
            tasks
                .entry(task.clone())
                .or_default()
                .entry(event.operation)
                .or_default()
                .push(Occurrence {
                    event_id: event.event_id.clone(),
                    history_id: history.id.clone(),
                    identity: history.identity.clone(),
                    poll_id: event.poll_id.clone(),
                });
        }
    }
    tasks
        .into_iter()
        .map(|(key, operations)| {
            let operations = operations
                .into_iter()
                .map(|(operation, mut occurrences)| {
                    occurrences.sort_unstable_by_key(|occurrence| {
                        let index = usize::try_from(occurrence.event_id.get()).expect("validated event identities fit the platform index");
                        let event = &events.storage.events[index];
                        (event.timestamp, event.thread_id, event.sequence, occurrence.event_id.get())
                    });
                    TaskOperation {
                        operation,
                        occurrences: occurrences.into_boxed_slice(),
                    }
                })
                .collect::<Vec<_>>()
                .into_boxed_slice();
            let events = operations.iter().fold(0_u64, |total, operation| {
                // #[gamma::skip(expr.decrement, reason = "A usize occurrence count always fits in u64 on supported Rust targets.")]
                total.saturating_add(u64::try_from(operation.occurrences.len()).unwrap_or(u64::MAX))
            });
            (key.clone(), TaskHistory { key, events, operations })
        })
        .collect()
}

fn actors(runtime: &RuntimeModel, event_count: usize) -> ActorIndex {
    let mut actors = ActorIndex {
        facts: Vec::new(),
        by_event: vec![ActorSelection::UNASSIGNED; event_count],
    };
    for runtime in runtime.runtimes() {
        for task in runtime.tasks() {
            for poll in task.polls() {
                let boundary_start = poll.events().iter().next().map(|event| event.id());
                let boundary_finish = poll.events().iter().last().map(|event| event.id());
                let actor = actors.facts.len();
                actors.facts.push(Actor {
                    task: task.key().clone(),
                    poll_id: Some(poll.id().clone()),
                    boundary_start,
                    boundary_finish,
                });
                for event in poll
                    .events()
                    .iter()
                    .filter(|event| Operation::from_event_kind(event.kind()).is_some())
                {
                    insert_actor(&mut actors, &event.id(), actor);
                }
            }
            if let Some(execution) = task.execution() {
                let boundary_start = execution.events().iter().next().map(|event| event.id());
                let boundary_finish = execution.events().iter().last().map(|event| event.id());
                let actor = actors.facts.len();
                actors.facts.push(Actor {
                    task: task.key().clone(),
                    poll_id: None,
                    boundary_start,
                    boundary_finish,
                });
                for event in execution
                    .events()
                    .iter()
                    .filter(|event| Operation::from_event_kind(event.kind()).is_some())
                {
                    insert_actor(&mut actors, &event.id(), actor);
                }
            }
        }
    }
    actors
}

fn insert_actor(actors: &mut ActorIndex, event_id: &EventId, actor: usize) {
    let index = usize::try_from(event_id.get()).expect("validated event identities fit the platform index");
    let selection = actors
        .by_event
        .get_mut(index)
        .expect("runtime actor events belong to the same validated capture");
    match *selection {
        ActorSelection::UNASSIGNED => *selection = ActorSelection::assigned(actor),
        current
            if current.index().is_some_and(|current| {
                actors.facts[current].task == actors.facts[actor].task && actors.facts[current].poll_id == actors.facts[actor].poll_id
            }) => {}
        _ => *selection = ActorSelection::AMBIGUOUS,
    }
}

impl ActorIndex {
    fn selection(&self, event_id: &EventId) -> ActorSelection {
        usize::try_from(event_id.get())
            .ok()
            .and_then(|index| self.by_event.get(index))
            .copied()
            .unwrap_or(ActorSelection::UNASSIGNED)
    }
}

impl ActorSelection {
    const AMBIGUOUS: Self = Self(u32::MAX - 1);
    const UNASSIGNED: Self = Self(u32::MAX);

    fn assigned(index: usize) -> Self {
        Self(u32::try_from(index).expect("actor count cannot exceed the validated event count"))
    }

    fn index(self) -> Option<usize> {
        (self.0 < Self::AMBIGUOUS.0).then(|| usize::try_from(self.0).expect("u32 fits in usize"))
    }
}

impl HistoryEvents {
    fn from_vec(mut events: Vec<HistoryEvent>) -> Self {
        // #[gamma::skip(cond.always_false, literal.int_decrement, reason = "The One and one-element Many variants expose the same event slice. This branch is a storage optimization.")]
        if events.len() == 1 {
            Self::One(events.pop().expect("the length was checked to be one"))
        } else {
            Self::Many(events.into_boxed_slice())
        }
    }

    fn as_slice(&self) -> &[HistoryEvent] {
        match self {
            Self::One(event) => std::slice::from_ref(event),
            Self::Many(events) => events,
        }
    }
}

fn history_ranges(family: Family, events: &[Draft]) -> Vec<std::ops::Range<usize>> {
    let (create, destroy) = match family {
        Family::Arc => (EventKind::ArcCreate, EventKind::ArcDrop),
        _ => return std::iter::once(0..events.len()).collect(),
    };
    let mut ranges = Vec::new();
    let mut first = 0;
    let mut position = 0;
    while position < events.len() {
        let start = position;
        let timestamp = events[start].timestamp;
        let thread = events[start].thread_id;
        // #[gamma::skip(cond.negate, relational.lt_to_gt, relational.eq_to_ne, reason = "These mutations leave position unchanged or keep incrementing after the timestamp group ends, so an outer or inner loop cannot terminate.")]
        while position < events.len() && events[position].timestamp == timestamp {
            // #[gamma::skip(stmt.delete_assign, literal.int_decrement, reason = "Without a positive increment, the loop repeats the same timestamp group forever.")]
            position += 1;
        }

        let tied = &events[start..position];
        let unordered = tied.iter().any(|event| event.thread_id != thread)
            && tied
                .iter()
                .any(|event| matches!(event.operation.event_kind(), kind if kind == create || kind == destroy));
        for (offset, event) in tied.iter().enumerate() {
            let index = start + offset;
            // #[gamma::skip(logical.or_remove_left, reason = "For unordered ties, the destroy branch below already splits after every event.")]
            if (unordered || event.operation.event_kind() == create) && first < index {
                ranges.push(first..index);
                first = index;
            }
            // #[gamma::skip(logical.or_remove_left, reason = "For unordered ties, the create branch above already splits before every event after the first.")]
            if unordered || event.operation.event_kind() == destroy {
                ranges.push(first..index + 1);
                first = index + 1;
            }
        }
    }
    if first < events.len() {
        ranges.push(first..events.len());
    }
    ranges
}

fn object_id(payload: EventPayload) -> Option<ObjectId> {
    match payload {
        EventPayload::Object(object_id) => Some(object_id),
        EventPayload::Numeric(payload) => Some(payload.object_id),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use seismograph::recorder::event::{Event, Events};
    use seismograph::recorder::runtime::{RuntimeId, TaskId};
    use seismograph::snapshot::DecodedSnapshot;

    use super::*;

    #[test]
    fn actor_index_deduplicates_one_actor_but_rejects_conflicting_evidence() {
        let task = |id| TaskKey::new(RuntimeId::from_raw(1).unwrap(), TaskId::from_raw(id).unwrap());
        let poll = PollId::new(ThreadId::new(1), EventSequence::new(1), EventSequence::new(2));
        let fact = |task, poll_id| Actor {
            task,
            poll_id,
            boundary_start: None,
            boundary_finish: None,
        };
        let mut actors = ActorIndex {
            facts: vec![
                fact(task(1), Some(poll.clone())),
                fact(task(1), Some(poll.clone())),
                fact(
                    task(1),
                    Some(PollId::new(ThreadId::new(1), EventSequence::new(3), EventSequence::new(4))),
                ),
                fact(task(2), Some(poll)),
            ],
            by_event: vec![ActorSelection::UNASSIGNED],
        };
        let event_id = EventId::from_index(0).unwrap();

        insert_actor(&mut actors, &event_id, 0);
        insert_actor(&mut actors, &event_id, 1);
        assert_eq!(actors.selection(&event_id).index(), Some(0));

        insert_actor(&mut actors, &event_id, 2);
        assert!(actors.selection(&event_id) == ActorSelection::AMBIGUOUS);
        assert_eq!(actors.selection(&event_id).index(), None);

        actors.by_event[0] = ActorSelection::assigned(0);
        insert_actor(&mut actors, &event_id, 3);
        assert!(actors.selection(&event_id) == ActorSelection::AMBIGUOUS);
    }

    #[test]
    fn arc_history_ranges_split_lifetimes_and_cross_thread_ties() {
        let draft = |index, timestamp, thread, operation| Draft {
            key: (Family::Arc, ObjectIdentity::Address(ObjectId::new(1))),
            event_id: EventId::from_index(index).unwrap(),
            timestamp: EventTimestamp::from_ticks(timestamp),
            thread_id: ThreadId::new(thread),
            sequence: EventSequence::new(u64::try_from(index).unwrap()),
            operation,
            actor: None,
            ambiguous: false,
        };
        let sequential = [
            draft(0, 0, 1, Operation::ArcClone),
            draft(1, 1, 1, Operation::ArcCreate),
            draft(2, 2, 1, Operation::ArcClone),
            draft(3, 3, 1, Operation::ArcDrop),
            draft(4, 4, 1, Operation::ArcClone),
        ];
        assert_eq!(history_ranges(Family::Arc, &sequential), [0..1, 1..4, 4..5]);

        let tied_without_boundary = [draft(0, 0, 1, Operation::ArcClone), draft(1, 0, 2, Operation::ArcClone)];
        assert_eq!(history_ranges(Family::Arc, &tied_without_boundary), vec![0..2]);

        let tied_boundary = [draft(0, 0, 1, Operation::ArcCreate), draft(1, 0, 2, Operation::ArcClone)];
        assert_eq!(history_ranges(Family::Arc, &tied_boundary), [0..1, 1..2]);
        assert!(history_ranges(Family::Arc, &[]).is_empty());
        assert_eq!(history_ranges(Family::Mutex, &sequential), vec![0..sequential.len()]);
    }

    #[test]
    fn collection_skips_invalid_allocation_evidence_and_unassigned_histories() {
        let event = |sequence, kind, payload| Event {
            thread_id: ThreadId::new(1),
            sequence: EventSequence::new(sequence),
            timestamp: EventTimestamp::from_ticks(sequence),
            kind,
            payload,
            call_stack: Vec::new(),
        };
        let model = crate::Model::from_snapshot(DecodedSnapshot {
            events: Events {
                events: vec![
                    event(0, EventKind::Allocation, EventPayload::Object(ObjectId::new(1))),
                    event(
                        1,
                        EventKind::MutexAccess,
                        EventPayload::Runtime(seismograph::recorder::runtime::RuntimeEvent {
                            runtime_id: RuntimeId::from_raw(1).unwrap(),
                            worker_id: None,
                            type_id: None,
                            subject_id: 0,
                            related_id: 0,
                            value_0: 0,
                            value_1: 0,
                        }),
                    ),
                    event(2, EventKind::MutexAccess, EventPayload::Object(ObjectId::new(2))),
                ],
                ..Events::default()
            },
            ..DecodedSnapshot::default()
        })
        .unwrap();
        let actors = ActorIndex {
            facts: Vec::new(),
            by_event: vec![ActorSelection::UNASSIGNED; 3],
        };
        let (drafts, summary) = collect_drafts(model.capture().events(), model.allocations(), &actors);
        assert_eq!(drafts.len(), 1);
        assert_eq!(drafts[0].key.0, Family::Mutex);
        assert_eq!(summary.unassigned(), 3);

        let key = TaskKey::new(RuntimeId::from_raw(1).unwrap(), TaskId::from_raw(1).unwrap());
        let history_event = |index, actor| HistoryEvent {
            event_id: EventId::from_index(index).unwrap(),
            operation: Operation::MutexAccess,
            actor,
            poll_id: None,
            ambiguous: false,
            boundary_start: None,
            boundary_finish: None,
        };
        let histories = [ObjectHistory {
            id: HistoryId(0),
            family: Family::Mutex,
            identity: ObjectIdentity::Address(ObjectId::new(1)),
            events: HistoryEvents::Many(vec![history_event(0, None), history_event(2, Some(key.clone()))].into_boxed_slice()),
        }];
        let tasks = task_histories(&histories, model.capture().events());
        assert_eq!(tasks.get(&key).unwrap().events(), 1);
    }
}
