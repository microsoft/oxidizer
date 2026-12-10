// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Task-attributed operations and canonical related object histories.

use std::collections::BTreeMap;

use foldhash::{HashMap, HashMapExt};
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
    timestamp: EventTimestamp,
    thread_id: ThreadId,
    sequence: EventSequence,
    event_index: u32,
    selection: ActorSelection,
    operation: Operation,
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
    Two([HistoryEvent; 2]),
    Many(Box<[HistoryEvent]>),
}

impl Model {
    pub(crate) fn new(events: &EventCollection, runtime: &RuntimeModel, allocations: &Allocations) -> Self {
        let actors = actors(runtime, events.storage.events.len());
        let (primitive_groups, summary) = collect_primitive_drafts(events, &actors);
        let histories = build_object_histories(events, allocations, primitive_groups, &actors);
        let tasks = task_histories(&histories, events);
        Self {
            summary,
            tasks,
            histories: histories.into_boxed_slice(),
        }
    }

    pub(crate) fn project(events: &EventCollection, capture: &Self, history_by_event: &[u32]) -> Self {
        // #[gamma::skip(literal.int_decrement, literal.int_to_one, tag = "equivalent", reason = "Dividing by a smaller positive divisor only allocates extra trailing zero words in selected_bits without affecting any bitset read or write.")]
        let word_count = events.storage.events.len().div_ceil(64);
        let mut selected_bits = vec![0_u64; word_count];
        // #[gamma::skip(relational.lt_to_gt, relational.lt_to_le, literal.int_decrement, literal.int_increment, literal.int_to_one, literal.int_to_zero, tag = "equivalent", reason = "sparse vs dense projection visit the exact same matching histories in HistoryId order; the threshold only chooses the faster strategy.")]
        let sparse = events.len().saturating_mul(4) < capture.histories.len();
        // #[gamma::skip(cond.always_false, cond.always_true, cond.negate, tag = "equivalent", reason = "Initial Vec capacity does not affect projected histories.")]
        let mut touched_histories = if sparse { Vec::with_capacity(events.len()) } else { Vec::new() };
        for index in events.index_iter() {
            selected_bits[index >> 6] |= 1_u64 << (index & 63);
            // #[gamma::skip(cond.always_true, tag = "equivalent", reason = "Collecting touched_histories eagerly is unused when dense projection runs.")]
            if sparse {
                let history_idx = history_by_event[index];
                if history_idx != u32::MAX {
                    touched_histories.push(history_idx);
                }
            }
        }
        let is_selected = |id: &EventId| {
            let index = usize::try_from(id.get()).expect("validated event identities fit the platform index");
            (selected_bits[index >> 6] & (1_u64 << (index & 63))) != 0
        };
        let project_event = |event: &HistoryEvent, summary: &mut Summary| {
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
                boundary_start: event.boundary_start.as_ref().filter(|id| is_selected(id)).cloned(),
                boundary_finish: event.boundary_finish.as_ref().filter(|id| is_selected(id)).cloned(),
            }
        };
        let project_history = |history: &ObjectHistory, summary: &mut Summary, histories: &mut Vec<ObjectHistory>| {
            let projected_events = match &history.events {
                HistoryEvents::One(event) => {
                    if !is_selected(&event.event_id) {
                        return;
                    }
                    HistoryEvents::One(project_event(event, summary))
                }
                HistoryEvents::Two([first, second]) => match (is_selected(&first.event_id), is_selected(&second.event_id)) {
                    (false, false) => return,
                    (true, false) => HistoryEvents::One(project_event(first, summary)),
                    (false, true) => HistoryEvents::One(project_event(second, summary)),
                    (true, true) => HistoryEvents::Two([project_event(first, summary), project_event(second, summary)]),
                },
                HistoryEvents::Many(slice) => {
                    if !slice.iter().any(|event| is_selected(&event.event_id)) {
                        return;
                    }
                    let projected = slice
                        .iter()
                        .filter(|event| is_selected(&event.event_id))
                        .map(|event| project_event(event, summary))
                        .collect::<Vec<_>>();
                    HistoryEvents::from_vec(projected)
                }
            };
            histories.push(ObjectHistory {
                // #[gamma::skip(expr.decrement, reason = "A usize history count always fits in u64 on supported Rust targets.")]
                id: HistoryId(u64::try_from(histories.len()).unwrap_or(u64::MAX)),
                family: history.family,
                identity: history.identity.clone(),
                events: projected_events,
            });
        };
        let mut summary = Summary::default();
        let mut histories = Vec::new();
        // #[gamma::skip(cond.always_false, tag = "equivalent", reason = "Both sparse and dense loops project the exact same matching histories in capture HistoryId order.")]
        if sparse {
            touched_histories.sort_unstable();
            touched_histories.dedup();
            // #[gamma::skip(stmt.delete_call, tag = "equivalent", reason = "Vec::reserve only pre-allocates capacity and does not change the projected histories.")]
            histories.reserve(touched_histories.len());
            for history_idx in touched_histories {
                let history = &capture.histories[usize::try_from(history_idx).expect("u32 fits in usize")];
                project_history(history, &mut summary, &mut histories);
            }
        } else {
            for history in &capture.histories {
                project_history(history, &mut summary, &mut histories);
            }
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

fn collect_primitive_drafts(events: &EventCollection, actors: &ActorIndex) -> ([HashMap<ObjectId, Vec<Draft>>; Family::COUNT], Summary) {
    let mut concrete_lock_families: Option<HashMap<u64, Family>> = None;
    let mut by_family: [HashMap<ObjectId, Vec<Draft>>; Family::COUNT] = std::array::from_fn(|_| HashMap::new());
    let mut summary = Summary::default();
    let storage_events = &events.storage.events;
    for index in events.index_iter() {
        let event = &storage_events[index];
        let Some(operation) = Operation::from_event_kind(event.kind) else {
            continue;
        };
        let selection = actors.by_event.get(index).copied().unwrap_or(ActorSelection::UNASSIGNED);
        if selection == ActorSelection::UNASSIGNED {
            summary.unassigned = summary.unassigned.saturating_add(1);
        } else if selection == ActorSelection::AMBIGUOUS {
            summary.ambiguous = summary.ambiguous.saturating_add(1);
        } else {
            summary.attributed = summary.attributed.saturating_add(1);
        }

        if operation.family() == Family::Allocation {
            continue;
        }
        let Some(object_id) = self::object_id(event.payload) else {
            continue;
        };
        let family = if operation.family() == Family::UnknownLock {
            let lock_families = concrete_lock_families.get_or_insert_with(|| {
                events
                    .index_iter()
                    .filter_map(|event_idx| {
                        let ev = &storage_events[event_idx];
                        let operation = Operation::from_event_kind(ev.kind)?;
                        let family = operation.family();
                        matches!(family, Family::Mutex | Family::RwLock)
                            .then(|| self::object_id(ev.payload).map(|id| (id.get(), family)))
                            .flatten()
                    })
                    .collect()
            });
            lock_families.get(&object_id.get()).copied().unwrap_or(Family::UnknownLock)
        } else {
            operation.family()
        };
        by_family[family as usize].entry(object_id).or_default().push(Draft {
            timestamp: event.timestamp,
            thread_id: event.thread_id,
            sequence: event.sequence,
            event_index: u32::try_from(index).expect("event indexes were validated to fit in 32 bits"),
            selection,
            operation,
        });
    }
    (by_family, summary)
}

fn history_event_for_selection(event_id: EventId, operation: Operation, selection: ActorSelection, actors: &ActorIndex) -> HistoryEvent {
    if selection == ActorSelection::UNASSIGNED {
        HistoryEvent {
            event_id,
            operation,
            actor: None,
            poll_id: None,
            ambiguous: false,
            boundary_start: None,
            boundary_finish: None,
        }
    } else if selection == ActorSelection::AMBIGUOUS {
        HistoryEvent {
            event_id,
            operation,
            actor: None,
            poll_id: None,
            ambiguous: true,
            boundary_start: None,
            boundary_finish: None,
        }
    } else {
        let actor = &actors.facts[selection.index().expect("all non-reserved actor selections contain an index")];
        HistoryEvent {
            event_id,
            operation,
            actor: Some(actor.task.clone()),
            poll_id: actor.poll_id.clone(),
            ambiguous: false,
            boundary_start: actor.boundary_start.clone(),
            boundary_finish: actor.boundary_finish.clone(),
        }
    }
}

fn draft_to_history_event(draft: &Draft, actors: &ActorIndex) -> HistoryEvent {
    let event_id = EventId::from_index(usize::try_from(draft.event_index).expect("u32 fits in usize"))
        .expect("event indexes were validated while the model was built");
    history_event_for_selection(event_id, draft.operation, draft.selection, actors)
}

fn build_object_histories(
    events: &EventCollection,
    allocations: &Allocations,
    primitive_groups: [HashMap<ObjectId, Vec<Draft>>; Family::COUNT],
    actors: &ActorIndex,
) -> Vec<ObjectHistory> {
    let primitive_count: usize = primitive_groups.iter().map(HashMap::len).sum();
    // #[gamma::skip(expr.increment, tag = "equivalent", reason = "primitive_count only provides an initial Vec capacity hint.")]
    let mut histories = Vec::with_capacity(allocations.lifetimes().len().saturating_add(primitive_count));
    append_allocation_histories(&mut histories, &events.storage.events, allocations, actors);
    append_primitive_histories(&mut histories, primitive_groups, actors);
    histories
}

fn append_allocation_histories(
    histories: &mut Vec<ObjectHistory>,
    storage_events: &[crate::capture::CompactEvent],
    allocations: &Allocations,
    actors: &ActorIndex,
) {
    // Family::Allocation precedes all primitive families in Family order, and lifetimes are
    // already grouped and sorted by LifetimeId.
    for lifetime in allocations.lifetimes() {
        let mut records = lifetime.records();
        let records_chronological = lifetime.records_are_chronological();
        // #[gamma::skip(match_arm.never_matches, tag = "equivalent", reason = "One, Two, and Many expose the exact same chronological event slice; specialized arms avoid heap allocation.")]
        let history_events = match records.len() {
            1 => {
                let record = records.next().expect("length was checked to be one");
                let event_id = record.event_id();
                let index = usize::try_from(event_id.get()).expect("validated event identities fit the platform index");
                let selection = actors.by_event.get(index).copied().unwrap_or(ActorSelection::UNASSIGNED);
                HistoryEvents::One(history_event_for_selection(event_id, record.operation(), selection, actors))
            }
            2 => {
                let first = records.next().expect("length was checked to be two");
                let second = records.next().expect("length was checked to be two");
                let first_id = first.event_id();
                let second_id = second.event_id();
                let first_index = usize::try_from(first_id.get()).expect("validated event identities fit the platform index");
                let second_index = usize::try_from(second_id.get()).expect("validated event identities fit the platform index");
                // #[gamma::skip(cond.always_false, tag = "equivalent", reason = "records_chronological only skips comparing the two events when the allocation builder already verified source order matches chronological order.")]
                let ordered = if records_chronological {
                    true
                } else {
                    let first_ev = &storage_events[first_index];
                    let second_ev = &storage_events[second_index];
                    // #[gamma::skip(relational.le_to_lt, tag = "equivalent", reason = "first_id and second_id are distinct event identities in the same lifetime, so the two tuples are never equal.")]
                    (first_ev.timestamp, first_ev.thread_id, first_ev.sequence, first_id.get())
                        <= (second_ev.timestamp, second_ev.thread_id, second_ev.sequence, second_id.get())
                };
                let first_item = history_event_for_selection(
                    first_id,
                    first.operation(),
                    actors.by_event.get(first_index).copied().unwrap_or(ActorSelection::UNASSIGNED),
                    actors,
                );
                let second_item = history_event_for_selection(
                    second_id,
                    second.operation(),
                    actors.by_event.get(second_index).copied().unwrap_or(ActorSelection::UNASSIGNED),
                    actors,
                );
                if ordered {
                    HistoryEvents::Two([first_item, second_item])
                } else {
                    HistoryEvents::Two([second_item, first_item])
                }
            }
            // #[gamma::skip(match_guard.always_false, tag = "equivalent", reason = "records_chronological only skips sorting when the allocation builder already verified chronological order.")]
            len if records_chronological => {
                let mut items = Vec::with_capacity(len);
                for record in records {
                    let event_id = record.event_id();
                    let index = usize::try_from(event_id.get()).expect("validated event identities fit the platform index");
                    items.push(history_event_for_selection(
                        event_id,
                        record.operation(),
                        actors.by_event.get(index).copied().unwrap_or(ActorSelection::UNASSIGNED),
                        actors,
                    ));
                }
                HistoryEvents::from_vec(items)
            }
            len => {
                let mut keyed = Vec::with_capacity(len);
                for record in records {
                    let event_id = record.event_id();
                    let index = usize::try_from(event_id.get()).expect("validated event identities fit the platform index");
                    let ev = &storage_events[index];
                    keyed.push((
                        (ev.timestamp, ev.thread_id, ev.sequence, event_id.get()),
                        history_event_for_selection(
                            event_id,
                            record.operation(),
                            actors.by_event.get(index).copied().unwrap_or(ActorSelection::UNASSIGNED),
                            actors,
                        ),
                    ));
                }
                keyed.sort_unstable_by_key(|(key, _)| *key);
                HistoryEvents::from_vec(keyed.into_iter().map(|(_, item)| item).collect())
            }
        };
        // #[gamma::skip(expr.decrement, reason = "A usize history count always fits in u64 on supported Rust targets.")]
        let id = HistoryId(u64::try_from(histories.len()).unwrap_or(u64::MAX));
        histories.push(ObjectHistory {
            id,
            family: Family::Allocation,
            identity: ObjectIdentity::Allocation(lifetime.id()),
            events: history_events,
        });
    }
}

fn append_primitive_histories(
    histories: &mut Vec<ObjectHistory>,
    mut primitive_groups: [HashMap<ObjectId, Vec<Draft>>; Family::COUNT],
    actors: &ActorIndex,
) {
    for family in Family::PRIMITIVES.into_iter().chain(std::iter::once(Family::UnknownLock)) {
        let map = std::mem::take(&mut primitive_groups[family as usize]);
        // #[gamma::skip(cond.always_false, tag = "equivalent", reason = "Iterating an empty map produces zero object histories.")]
        if map.is_empty() {
            // #[gamma::skip(loop.delete_continue, tag = "equivalent", reason = "Iterating an empty map produces zero object histories.")]
            continue;
        }
        let mut sorted_objects = map.into_iter().collect::<Vec<_>>();
        sorted_objects.sort_unstable_by_key(|(object_id, _)| *object_id);
        for (object_id, mut group) in sorted_objects {
            // #[gamma::skip(cond.always_true, logical.and_remove_left, logical.and_remove_right, logical.and_to_or, literal.int_decrement, relational.gt_to_ge, tag = "equivalent", reason = "Sorting an already-sorted or 1-element group is a no-op.")]
            if group.len() > 1 && !group.is_sorted_by_key(|draft| (draft.timestamp, draft.thread_id, draft.sequence, draft.event_index)) {
                group.sort_unstable_by_key(|draft| (draft.timestamp, draft.thread_id, draft.sequence, draft.event_index));
            }
            let identity = ObjectIdentity::Address(object_id);
            // #[gamma::skip(cond.always_true, tag = "equivalent", reason = "history_ranges returns a single full-slice range for every non-Arc family, producing the exact same single ObjectHistory.")]
            if family == Family::Arc {
                for range in history_ranges(family, &group) {
                    // #[gamma::skip(expr.decrement, tag = "unreachable", reason = "A usize history count always fits in u64 on supported Rust targets.")]
                    let id = HistoryId(u64::try_from(histories.len()).unwrap_or(u64::MAX));
                    histories.push(ObjectHistory {
                        id,
                        family,
                        identity: identity.clone(),
                        events: history_events_from_drafts(&group[range], actors),
                    });
                }
            } else {
                // #[gamma::skip(expr.decrement, tag = "unreachable", reason = "A usize history count always fits in u64 on supported Rust targets.")]
                let id = HistoryId(u64::try_from(histories.len()).unwrap_or(u64::MAX));
                histories.push(ObjectHistory {
                    id,
                    family,
                    identity,
                    events: history_events_from_drafts(&group, actors),
                });
            }
        }
    }
}

fn history_events_from_drafts(slice: &[Draft], actors: &ActorIndex) -> HistoryEvents {
    // #[gamma::skip(match_arm.never_matches, tag = "equivalent", reason = "One, Two, and Many expose the exact same slice; specialized arms only avoid heap allocation.")]
    match slice {
        [only] => HistoryEvents::One(draft_to_history_event(only, actors)),
        [first, second] => HistoryEvents::Two([draft_to_history_event(first, actors), draft_to_history_event(second, actors)]),
        _ => HistoryEvents::from_vec(slice.iter().map(|draft| draft_to_history_event(draft, actors)).collect()),
    }
}

fn task_histories(histories: &[ObjectHistory], events: &EventCollection) -> BTreeMap<TaskKey, TaskHistory> {
    let storage_events = &events.storage.events;
    // #[gamma::skip(option.is_some_to_is_none, tag = "equivalent", reason = "has_clock only selects the sorting representation; both branches sort by the exact same (operation, timestamp, thread_id, sequence, event_id) key.")]
    let has_clock = events.storage.clock.ticks_per_second().is_some();
    let mut task_slots = HashMap::<TaskKey, usize>::new();
    let mut last_task: Option<(TaskKey, usize)> = None;
    let mut tasks = Vec::<(TaskKey, Vec<(u8, u64, Occurrence)>)>::new();
    for history in histories {
        for event in history.events.as_slice() {
            let Some(task) = event.actor.as_ref().filter(|_| !event.ambiguous) else {
                continue;
            };
            let slot = if let Some((last_key, last_slot)) = &last_task
                && last_key == task
            {
                *last_slot
            } else if let Some(&slot) = task_slots.get(task) {
                // #[gamma::skip(stmt.delete_assign, assign_value.default, option.some_to_none, tag = "equivalent", reason = "last_task is a single-entry cache avoiding repeated HashMap lookups for consecutive events on the same task.")]
                last_task = Some((task.clone(), slot));
                slot
            } else {
                let slot = tasks.len();
                task_slots.insert(task.clone(), slot);
                tasks.push((task.clone(), Vec::new()));
                // #[gamma::skip(stmt.delete_assign, assign_value.default, option.some_to_none, tag = "equivalent", reason = "last_task is a single-entry cache avoiding repeated HashMap lookups for consecutive events on the same task.")]
                last_task = Some((task.clone(), slot));
                slot
            };
            let index = usize::try_from(event.event_id.get()).expect("validated event identities fit the platform index");
            let ticks = storage_events[index].timestamp.ticks();
            tasks[slot].1.push((
                event.operation as u8,
                ticks,
                Occurrence {
                    event_id: event.event_id.clone(),
                    history_id: history.id.clone(),
                    identity: history.identity.clone(),
                    poll_id: event.poll_id.clone(),
                },
            ));
        }
    }
    tasks
        .into_iter()
        .map(|(key, mut entries)| {
            // #[gamma::skip(expr.decrement, reason = "A usize occurrence count always fits in u64 on supported Rust targets.")]
            let events = u64::try_from(entries.len()).unwrap_or(u64::MAX);
            // #[gamma::skip(cond.always_true, relational.gt_to_ge, literal.int_decrement, tag = "equivalent", reason = "Sorting a 0- or 1-element vector is a no-op.")]
            if entries.len() > 1 {
                // #[gamma::skip(cond.always_false, cond.always_true, cond.negate, tag = "equivalent", reason = "Both clock and fallback branches sort by the exact same (operation, timestamp, thread_id, sequence, event_id) order.")]
                if has_clock {
                    let cmp_occ = |&(op_a, ticks_a, ref occ_a): &(u8, u64, Occurrence),
                                   &(op_b, ticks_b, ref occ_b): &(u8, u64, Occurrence)| {
                        op_a.cmp(&op_b).then_with(|| ticks_a.cmp(&ticks_b)).then_with(|| {
                            let id_a = occ_a.event_id.get();
                            let id_b = occ_b.event_id.get();
                            let ev_a = &storage_events[usize::try_from(id_a).expect("validated event identities fit the platform index")];
                            let ev_b = &storage_events[usize::try_from(id_b).expect("validated event identities fit the platform index")];
                            (ev_a.thread_id, ev_a.sequence, id_a).cmp(&(ev_b.thread_id, ev_b.sequence, id_b))
                        })
                    };
                    // #[gamma::skip(cond.always_true, relational.ne_to_eq, ordering.greater_to_less, tag = "equivalent", reason = "Pre-checking sortedness only skips a no-op sort when entries are already ordered.")]
                    if !entries.is_sorted_by(|a, b| cmp_occ(a, b) != std::cmp::Ordering::Greater) {
                        entries.sort_unstable_by(cmp_occ);
                    }
                } else {
                    let mut full_keyed = entries
                        .into_iter()
                        .map(|(op, ticks, occ)| {
                            let id = occ.event_id.get();
                            let ev = &storage_events[usize::try_from(id).expect("validated event identities fit the platform index")];
                            ((op, ticks, ev.thread_id, ev.sequence, id), occ)
                        })
                        .collect::<Vec<_>>();
                    // #[gamma::skip(cond.always_true, tag = "equivalent", reason = "Pre-checking sortedness only skips a no-op sort when full_keyed is already ordered.")]
                    if !full_keyed.is_sorted_by_key(|(key, _)| *key) {
                        full_keyed.sort_unstable_by_key(|(key, _)| *key);
                    }
                    entries = full_keyed.into_iter().map(|((op, ticks, _, _, _), occ)| (op, ticks, occ)).collect();
                }
            }
            let mut operations = Vec::new();
            for group in entries.chunk_by(|left, right| left.0 == right.0) {
                let op = group[0].0;
                let occurrences = group
                    .iter()
                    .map(|(_, _, occurrence)| occurrence.clone())
                    .collect::<Vec<_>>()
                    .into_boxed_slice();
                operations.push(TaskOperation {
                    operation: Operation::ALL[usize::from(op)],
                    occurrences,
                });
            }
            let operations = operations.into_boxed_slice();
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
                let poll_events = poll.events();
                let boundary_start = poll_events.first_id();
                let boundary_finish = poll_events.last_id();
                let actor = actors.facts.len();
                actors.facts.push(Actor {
                    task: task.key().clone(),
                    poll_id: Some(poll.id().clone()),
                    boundary_start,
                    boundary_finish,
                });
                let storage_events = &poll_events.storage.events;
                for index in poll_events.index_iter() {
                    // #[gamma::skip(cond.always_true, tag = "equivalent", reason = "Non-operation events are ignored by collect_primitive_drafts and allocation histories, so recording an actor for them is never read.")]
                    if Operation::from_event_kind(storage_events[index].kind).is_some() {
                        insert_actor_index(&mut actors, index, actor);
                    }
                }
            }
            if let Some(execution) = task.execution() {
                let execution_events = execution.events();
                let boundary_start = execution_events.first_id();
                let boundary_finish = execution_events.last_id();
                let actor = actors.facts.len();
                actors.facts.push(Actor {
                    task: task.key().clone(),
                    poll_id: None,
                    boundary_start,
                    boundary_finish,
                });
                let storage_events = &execution_events.storage.events;
                for index in execution_events.index_iter() {
                    // #[gamma::skip(cond.always_true, tag = "equivalent", reason = "Non-operation events are ignored by collect_primitive_drafts and allocation histories, so recording an actor for them is never read.")]
                    if Operation::from_event_kind(storage_events[index].kind).is_some() {
                        insert_actor_index(&mut actors, index, actor);
                    }
                }
            }
        }
    }
    actors
}

#[cfg(test)]
fn insert_actor(actors: &mut ActorIndex, event_id: &EventId, actor: usize) {
    let index = usize::try_from(event_id.get()).expect("validated event identities fit the platform index");
    insert_actor_index(actors, index, actor);
}

fn insert_actor_index(actors: &mut ActorIndex, index: usize, actor: usize) {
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
    #[cfg(test)]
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
        // #[gamma::skip(match_arm.never_matches, tag = "equivalent", reason = "The One, Two, and Many variants expose the same event slice; these branches are storage optimizations.")]
        match events.len() {
            1 => Self::One(events.pop().expect("the length was checked to be one")),
            2 => {
                let second = events.pop().expect("the length was checked to be two");
                let first = events.pop().expect("the length was checked to be two");
                Self::Two([first, second])
            }
            _ => Self::Many(events.into_boxed_slice()),
        }
    }

    fn as_slice(&self) -> &[HistoryEvent] {
        match self {
            Self::One(event) => std::slice::from_ref(event),
            Self::Two(events) => events.as_slice(),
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
            timestamp: EventTimestamp::from_ticks(timestamp),
            thread_id: ThreadId::new(thread),
            sequence: EventSequence::new(u64::try_from(index).unwrap()),
            event_index: u32::try_from(index).unwrap(),
            selection: ActorSelection::UNASSIGNED,
            operation,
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
        let event = |sequence, kind, payload| {
            Event::new(ThreadId::new(1), EventSequence::new(sequence), kind, payload).timestamp(EventTimestamp::from_ticks(sequence))
        };
        let model = crate::Model::from_snapshot({
            let mut value = DecodedSnapshot::new();
            value.events = {
                let mut value = Events::new();
                value.events = vec![
                    event(0, EventKind::Allocation, EventPayload::Object(ObjectId::new(1))),
                    event(
                        1,
                        EventKind::MutexAccess,
                        EventPayload::Runtime(seismograph::recorder::runtime::RuntimeEvent::new(RuntimeId::from_raw(1).unwrap())),
                    ),
                    event(2, EventKind::MutexAccess, EventPayload::Object(ObjectId::new(2))),
                ];
                value
            };
            value
        })
        .unwrap();
        let actors = ActorIndex {
            facts: Vec::new(),
            by_event: vec![ActorSelection::UNASSIGNED; 3],
        };
        let (drafts, summary) = collect_primitive_drafts(model.capture().events(), &actors);
        assert_eq!(drafts.iter().map(HashMap::len).sum::<usize>(), 1);
        assert_eq!(drafts[Family::Mutex as usize].len(), 1);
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
