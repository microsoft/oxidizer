// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Primitive families, operation groups, objects, and raw stack groups.

use std::sync::Arc;

use foldhash::{HashMap, HashMapExt, HashSet, HashSetExt};
use seismograph::recorder::event::{EventPayload, ObjectId};
use seismograph::recorder::thread::ThreadId;

use crate::CallSite;
use crate::capture::Storage;
pub use crate::operations::Family as FamilyKind;
use crate::operations::Operation;

/// Counts attached to one primitive aggregate.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct Summary {
    events: u64,
    objects: u64,
    threads: u64,
    contentions: u64,
}

impl Summary {
    /// Returns retained event occurrences.
    #[must_use]
    pub const fn events(&self) -> u64 {
        self.events
    }

    /// Returns distinct selected object identities.
    #[must_use]
    pub const fn objects(&self) -> u64 {
        self.objects
    }

    /// Returns distinct recorder threads.
    #[must_use]
    pub const fn threads(&self) -> u64 {
        self.threads
    }

    /// Returns retained contention events.
    #[must_use]
    pub const fn contentions(&self) -> u64 {
        self.contentions
    }
}

/// Eager primitive aggregates in stable family order.
pub struct Model {
    summary: Summary,
    families: Box<[Family]>,
    facts: Box<[Fact]>,
}

/// One primitive family.
pub struct Family {
    kind: FamilyKind,
    summary: Summary,
    operations: Box<[OperationGroup]>,
}

/// One operation in a primitive family.
pub struct OperationGroup {
    operation: Operation,
    summary: Summary,
    hotspots: Box<[Hotspot]>,
}

/// One call-site group for an operation.
pub struct Hotspot {
    call_site: CallSite,
    events: u64,
}

#[derive(Clone)]
pub(crate) struct Fact {
    pub(crate) thread_id: ThreadId,
    pub(crate) operation: Operation,
    pub(crate) object_id: ObjectId,
    pub(crate) call_site: CallSite,
}

pub(crate) struct Builder {
    event_indices: Vec<u32>,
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
        let stack_count = storage.stacks.len();
        // #[gamma::skip(literal.bool_flip, tag = "equivalent", reason = "When has_lock_poison is true, summary falls back to aggregate_summary which produces the same global counts.")]
        let mut has_lock_poison = false;
        let facts = self
            .event_indices
            .into_iter()
            .filter_map(|raw_index| {
                let index = usize::try_from(raw_index).expect("u32 fits in usize");
                let event = &storage.events[index];
                // #[gamma::skip(try.propagate_to_unwrap, tag = "unreachable", reason = "Builder::observe retains an event only when it maps to a supported non-allocation Operation, and retained event kinds are immutable.")]
                let operation = Operation::from_event_kind(event.kind)?;
                let object_id = object_id(event.payload)?;
                has_lock_poison |= operation.is_lock_poison();
                Some(Fact {
                    thread_id: event.thread_id,
                    operation,
                    object_id,
                    call_site: event.call_site.clone(),
                })
            })
            .collect::<Vec<_>>();
        let identified = has_lock_poison.then(|| {
            facts
                .iter()
                .filter(|fact| !fact.operation.is_lock_poison())
                .map(|fact| (fact.operation.family() as u8, fact.object_id))
                .collect::<HashSet<_>>()
        });
        let mut by_family: [Vec<&Fact>; FamilyKind::COUNT] = std::array::from_fn(|_| Vec::new());
        for fact in &facts {
            if fact.operation.is_lock_poison() {
                let identified = identified
                    .as_ref()
                    .expect("identified set is built whenever lock poison is present");
                let mut matched = false;
                // #[gamma::skip(collection.reverse_array, tag = "equivalent", reason = "Both candidate families are always checked and later emitted in FamilyKind::PRIMITIVES order, so this temporary iteration order is unobservable.")]
                for family in [FamilyKind::Mutex, FamilyKind::RwLock] {
                    if identified.contains(&(family as u8, fact.object_id)) {
                        by_family[family as usize].push(fact);
                        matched = true;
                    }
                }
                if !matched {
                    by_family[FamilyKind::UnknownLock as usize].push(fact);
                }
            } else {
                by_family[fact.operation.family() as usize].push(fact);
            }
        }
        let mut families = Vec::new();
        // #[gamma::skip(unary.remove_not, tag = "equivalent", reason = "Reusing per-family object/thread sets is an optimization over aggregate_summary; falling back to aggregate_summary produces the same Summary.")]
        let mut all_objects = (!has_lock_poison).then(HashSet::new);
        // #[gamma::skip(unary.remove_not, tag = "equivalent", reason = "Reusing per-family object/thread sets is an optimization over aggregate_summary; falling back to aggregate_summary produces the same Summary.")]
        let mut all_threads = (!has_lock_poison).then(HashSet::new);
        let mut all_contentions = 0_u64;
        for kind in FamilyKind::PRIMITIVES {
            if let Some((built, objects, threads)) = family(kind, &by_family[kind as usize], stack_count) {
                if let (Some(total_objects), Some(total_threads)) = (&mut all_objects, &mut all_threads) {
                    total_objects.extend(objects);
                    total_threads.extend(threads);
                    all_contentions = all_contentions.saturating_add(built.summary.contentions);
                }
                families.push(built);
            }
        }
        if let Some((built, _, _)) = family(FamilyKind::UnknownLock, &by_family[FamilyKind::UnknownLock as usize], stack_count) {
            families.push(built);
        }
        let summary = if let (Some(objects), Some(threads)) = (all_objects, all_threads) {
            Summary {
                events: u64::try_from(facts.len()).unwrap_or(
                    // #[gamma::skip(expr.decrement, tag = "unreachable", reason = "usize is at most 64 bits on every Rust target, so this conversion fallback cannot execute.")]
                    u64::MAX,
                ),
                objects: u64::try_from(objects.len()).unwrap_or(
                    // #[gamma::skip(expr.decrement, tag = "unreachable", reason = "usize is at most 64 bits on every Rust target, so this conversion fallback cannot execute.")]
                    u64::MAX,
                ),
                threads: u64::try_from(threads.len()).unwrap_or(
                    // #[gamma::skip(expr.decrement, tag = "unreachable", reason = "usize is at most 64 bits on every Rust target, so this conversion fallback cannot execute.")]
                    u64::MAX,
                ),
                contentions: all_contentions,
            }
        } else {
            aggregate_summary(facts.iter())
        };
        Model {
            summary,
            families: families.into_boxed_slice(),
            facts: facts.into_boxed_slice(),
        }
    }
}

fn object_id(payload: EventPayload) -> Option<ObjectId> {
    match payload {
        EventPayload::Object(object) => Some(object),
        EventPayload::Numeric(event) => Some(event.object_id),
        _ => None,
    }
}

// #[gamma::skip(parameter.default_shadow, tag = "equivalent", reason = "stack_count sizes the direct-indexed by_stack fast-path; zeroing it routes all hotspots through by_other with identical sorted output.")]
fn family(kind: FamilyKind, facts: &[&Fact], stack_count: usize) -> Option<(Family, HashSet<ObjectId>, HashSet<ThreadId>)> {
    if facts.is_empty() {
        return None;
    }
    let ops = kind.operations();
    let mut by_op = vec![Vec::<&Fact>::new(); ops.len()];
    for &fact in facts {
        let slot = ops
            .iter()
            .position(|&op| op == fact.operation)
            .expect("family facts contain only operations belonging to that family");
        by_op[slot].push(fact);
    }
    let mut operations = Vec::with_capacity(ops.len());
    let mut family_objects = HashSet::new();
    let mut family_threads = HashSet::new();
    let mut family_contentions = 0_u64;
    for (&operation, op_facts) in ops.iter().zip(by_op) {
        // #[gamma::skip(expr.increment, tag = "equivalent", reason = "Extra trailing None slots in by_stack are skipped by flatten and do not change hotspot output.")]
        if let Some((group, objects, threads)) = operation_group(operation, &op_facts, stack_count) {
            family_objects.extend(objects);
            family_threads.extend(threads);
            family_contentions = family_contentions.saturating_add(group.summary.contentions);
            operations.push(group);
        }
    }
    let summary = Summary {
        events: u64::try_from(facts.len()).unwrap_or(
            // #[gamma::skip(expr.decrement, tag = "unreachable", reason = "usize is at most 64 bits on every Rust target, so this conversion fallback cannot execute.")]
            u64::MAX,
        ),
        objects: u64::try_from(family_objects.len()).unwrap_or(
            // #[gamma::skip(expr.decrement, tag = "unreachable", reason = "usize is at most 64 bits on every Rust target, so this conversion fallback cannot execute.")]
            u64::MAX,
        ),
        threads: u64::try_from(family_threads.len()).unwrap_or(
            // #[gamma::skip(expr.decrement, tag = "unreachable", reason = "usize is at most 64 bits on every Rust target, so this conversion fallback cannot execute.")]
            u64::MAX,
        ),
        contentions: family_contentions,
    };
    Some((
        Family {
            kind,
            summary,
            operations: operations.into_boxed_slice(),
        },
        family_objects,
        family_threads,
    ))
}

// #[gamma::skip(parameter.default_shadow, tag = "equivalent", reason = "stack_count sizes the direct-indexed by_stack fast-path; zeroing it routes all hotspots through by_other with identical sorted output.")]
fn operation_group(
    operation: Operation,
    facts: &[&Fact],
    stack_count: usize,
) -> Option<(OperationGroup, HashSet<ObjectId>, HashSet<ThreadId>)> {
    if facts.is_empty() {
        return None;
    }
    // #[gamma::skip(literal.int_increment, range.exclusive_to_inclusive, expr.increment, tag = "equivalent", reason = "Unused trailing None slots in by_stack are skipped by flatten, and missing slots fall back to by_other with identical sorted output.")]
    let mut by_stack: Vec<Option<Hotspot>> = (0..stack_count).map(|_| None).collect();
    let mut by_other = HashMap::<CallSite, Hotspot>::new();
    let mut objects = HashSet::new();
    let mut threads = HashSet::new();
    let is_contention = operation.is_contention();
    for &fact in facts {
        objects.insert(fact.object_id);
        threads.insert(fact.thread_id);
        if let Some(stack_id) = fact.call_site.stack_id()
            && let Ok(slot) = usize::try_from(stack_id.get())
            && let Some(entry) = by_stack.get_mut(slot)
        {
            let group = entry.get_or_insert_with(|| Hotspot {
                call_site: fact.call_site.clone(),
                events: 0,
            });
            group.call_site.merge_location(fact.call_site.location());
            group.events = group.events.saturating_add(1);
            continue;
        }
        let group = if let Some(group) = by_other.get_mut(&fact.call_site) {
            group
        } else {
            by_other.entry(fact.call_site.clone()).or_insert_with(|| Hotspot {
                call_site: fact.call_site.clone(),
                events: 0,
            })
        };
        // #[gamma::skip(stmt.delete_call, tag = "equivalent", reason = "Every retained stack ID uses the indexed branch. Here the group key includes the location, or neither call site has one.")]
        group.call_site.merge_location(fact.call_site.location());
        group.events = group.events.saturating_add(1);
    }
    let events = u64::try_from(facts.len()).unwrap_or(
        // #[gamma::skip(expr.decrement, tag = "unreachable", reason = "usize is at most 64 bits on every Rust target, so this conversion fallback cannot execute.")]
        u64::MAX,
    );
    let summary = Summary {
        events,
        objects: u64::try_from(objects.len()).unwrap_or(
            // #[gamma::skip(expr.decrement, tag = "unreachable", reason = "usize is at most 64 bits on every Rust target, so this conversion fallback cannot execute.")]
            u64::MAX,
        ),
        threads: u64::try_from(threads.len()).unwrap_or(
            // #[gamma::skip(expr.decrement, tag = "unreachable", reason = "usize is at most 64 bits on every Rust target, so this conversion fallback cannot execute.")]
            u64::MAX,
        ),
        contentions: if is_contention { events } else { 0 },
    };
    let mut hotspots = Vec::new();
    // #[gamma::skip(cond.always_true, tag = "equivalent", reason = "Extending and sorting an empty by_other map is a no-op.")]
    if !by_other.is_empty() {
        hotspots.extend(by_other.into_values());
        hotspots.sort_unstable_by(|left, right| left.call_site.cmp(&right.call_site));
    }
    // CallSite ordering places Unknown and Location before Stack, and stacks in StackId order.
    hotspots.extend(by_stack.into_iter().flatten());
    Some((
        OperationGroup {
            operation,
            summary,
            hotspots: hotspots.into_boxed_slice(),
        },
        objects,
        threads,
    ))
}

fn aggregate_summary<'a>(facts: impl IntoIterator<Item = &'a Fact>) -> Summary {
    let mut events = 0_u64;
    let mut objects = HashSet::new();
    let mut threads = HashSet::new();
    let mut contentions = 0_u64;
    for fact in facts {
        events = events.saturating_add(1);
        objects.insert(fact.object_id);
        threads.insert(fact.thread_id);
        contentions = contentions.saturating_add(u64::from(fact.operation.is_contention()));
    }
    Summary {
        events,
        objects: u64::try_from(objects.len()).unwrap_or(
            // #[gamma::skip(expr.decrement, tag = "unreachable", reason = "usize is at most 64 bits on every Rust target, so this conversion fallback cannot execute.")]
            u64::MAX,
        ),
        threads: u64::try_from(threads.len()).unwrap_or(
            // #[gamma::skip(expr.decrement, tag = "unreachable", reason = "usize is at most 64 bits on every Rust target, so this conversion fallback cannot execute.")]
            u64::MAX,
        ),
        contentions,
    }
}

impl Model {
    /// Returns aggregate primitive counts.
    #[must_use]
    pub const fn summary(&self) -> &Summary {
        &self.summary
    }

    /// Returns present families in stable analysis order.
    #[must_use]
    pub fn families(&self) -> &[Family] {
        &self.families
    }

    /// Finds one present primitive family.
    #[must_use]
    pub fn family(&self, kind: FamilyKind) -> Option<&Family> {
        self.families.iter().find(|family| family.kind == kind)
    }

    pub(crate) fn facts(&self) -> &[Fact] {
        &self.facts
    }
}

impl Family {
    /// Returns the operation taxonomy family.
    #[must_use]
    pub const fn kind(&self) -> FamilyKind {
        self.kind
    }

    /// Returns aggregate counts for this family.
    #[must_use]
    pub const fn summary(&self) -> &Summary {
        &self.summary
    }

    /// Returns present operations in stable family order.
    #[must_use]
    pub fn operations(&self) -> &[OperationGroup] {
        &self.operations
    }
}

impl OperationGroup {
    /// Returns the operation taxonomy value.
    #[must_use]
    pub const fn operation(&self) -> Operation {
        self.operation
    }

    /// Returns aggregate counts for this operation.
    #[must_use]
    pub const fn summary(&self) -> &Summary {
        &self.summary
    }

    /// Returns exact raw stack groups in stack identity order.
    #[must_use]
    pub fn hotspots(&self) -> &[Hotspot] {
        &self.hotspots
    }
}

impl Hotspot {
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

impl std::fmt::Debug for Family {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Family")
            .field("kind", &self.kind)
            .field("summary", &self.summary)
            .finish_non_exhaustive()
    }
}

impl std::fmt::Debug for OperationGroup {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OperationGroup")
            .field("operation", &self.operation)
            .field("summary", &self.summary)
            .finish_non_exhaustive()
    }
}

impl std::fmt::Debug for Hotspot {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Hotspot")
            .field("call_site", &self.call_site)
            .field("events", &self.events)
            .finish()
    }
}

#[cfg(test)]
mod tests {
    use seismograph::Location;
    use seismograph::recorder::event::ObjectId;
    use seismograph::recorder::thread::ThreadId;

    use super::{Fact, aggregate_summary, operation_group};
    use crate::operations::Operation;
    use crate::{CallSite, StackId};

    #[test]
    fn operation_groups_count_duplicate_stack_events() {
        let stack = StackId::from_index(0).unwrap();
        let location = Location::new("src/lock.rs", 12, 5);
        let facts = [
            Fact {
                thread_id: ThreadId::new(1),
                operation: Operation::MutexContention,
                object_id: ObjectId::new(1),
                call_site: CallSite::from_stack(stack.clone()),
            },
            Fact {
                thread_id: ThreadId::new(2),
                operation: Operation::MutexContention,
                object_id: ObjectId::new(1),
                call_site: CallSite::new(Some(stack), Some(location.clone())),
            },
        ];
        let refs = facts.iter().collect::<Vec<_>>();
        let (group, _, _) = operation_group(Operation::MutexContention, &refs, 1).unwrap();
        assert_eq!(group.summary.events(), 2);
        assert_eq!(group.hotspots().len(), 1);
        assert_eq!(group.hotspots()[0].events(), 2);
        assert_eq!(group.hotspots()[0].call_site().location(), Some(&location));

        let summary = aggregate_summary(facts.iter());
        assert_eq!(
            (summary.events(), summary.objects(), summary.threads(), summary.contentions()),
            (2, 1, 2, 2)
        );
    }
}
