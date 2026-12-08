// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Primitive families, operation groups, objects, and raw stack groups.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use seismograph::Location;
use seismograph::recorder::event::{EventPayload, ObjectId};
use seismograph::recorder::thread::ThreadId;

use crate::build::{EventObservation, EventObserver};
use crate::capture::Storage;
pub use crate::operations::Family as FamilyKind;
use crate::operations::Operation;
use crate::{CallSite, StackId};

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
    event_indices: Vec<usize>,
}

impl Builder {
    pub(crate) const fn new() -> Self {
        Self { event_indices: Vec::new() }
    }

    pub(crate) fn finish(self, storage: &Arc<Storage>) -> Model {
        let raw = self
            .event_indices
            .into_iter()
            .filter_map(|index| {
                let event = &storage.events[index];
                // #[gamma::skip(try.propagate_to_unwrap, tag = "unreachable", reason = "Builder::observe retains an event only when it maps to a supported non-allocation Operation, and retained event kinds are immutable.")]
                let operation = Operation::from_event_kind(event.kind)?;
                let object_id = object_id(event.payload)?;
                Some(Fact {
                    thread_id: event.thread_id,
                    operation,
                    object_id,
                    call_site: event.call_site.clone(),
                })
            })
            .collect::<Vec<_>>();
        let facts = raw.clone();
        let identified = raw
            .iter()
            .filter(|fact| !fact.operation.is_lock_poison())
            .map(|fact| (fact.operation.family(), fact.object_id))
            .collect::<BTreeSet<_>>();
        let mut classified = Vec::<(FamilyKind, Fact)>::new();
        for fact in raw {
            if fact.operation.is_lock_poison() {
                let mut matched = false;
                // #[gamma::skip(collection.reverse_array, tag = "equivalent", reason = "Both candidate families are always checked and later emitted in FamilyKind::PRIMITIVES order, so this temporary iteration order is unobservable.")]
                for family in [FamilyKind::Mutex, FamilyKind::RwLock] {
                    if identified.contains(&(family, fact.object_id)) {
                        classified.push((family, fact.clone()));
                        matched = true;
                    }
                }
                if !matched {
                    classified.push((FamilyKind::UnknownLock, fact));
                }
            } else {
                classified.push((fact.operation.family(), fact));
            }
        }
        let mut family_order = FamilyKind::PRIMITIVES.to_vec();
        // #[gamma::skip(cond.always_true, relational.eq_to_ne, tag = "equivalent", reason = "Appending UnknownLock without an UnknownLock fact is removed immediately by family returning None, while real UnknownLock facts still append it.")]
        if classified.iter().any(|(family, _)| *family == FamilyKind::UnknownLock) {
            family_order.push(FamilyKind::UnknownLock);
        }
        let families = family_order
            .into_iter()
            .filter_map(|kind| family(kind, &classified))
            .collect::<Vec<_>>()
            .into_boxed_slice();
        let summary = aggregate_summary(facts.iter());
        Model {
            summary,
            families,
            facts: facts.into_boxed_slice(),
        }
    }
}

impl EventObserver for Builder {
    fn observe(&mut self, event: EventObservation) {
        if Operation::from_event_kind(event.kind).is_some_and(|operation| !operation.is_allocation()) {
            self.event_indices.push(event.index);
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

fn family(kind: FamilyKind, classified: &[(FamilyKind, Fact)]) -> Option<Family> {
    let facts = classified
        .iter()
        .filter(|(family, _)| *family == kind)
        .map(|(_, fact)| fact)
        .collect::<Vec<_>>();
    if facts.is_empty() {
        return None;
    }
    let operations = kind
        .operations()
        .iter()
        .filter_map(|&operation| operation_group(operation, &facts))
        .collect::<Vec<_>>()
        .into_boxed_slice();
    Some(Family {
        kind,
        summary: aggregate_summary(facts.iter().copied()),
        operations,
    })
}

fn operation_group(operation: Operation, facts: &[&Fact]) -> Option<OperationGroup> {
    let facts = facts.iter().copied().filter(|fact| fact.operation == operation).collect::<Vec<_>>();
    if facts.is_empty() {
        return None;
    }
    let mut by_site = BTreeMap::<CallSite, Hotspot>::new();
    for fact in &facts {
        let group = by_site.entry(fact.call_site.clone()).or_insert_with(|| Hotspot {
            call_site: fact.call_site.clone(),
            events: 0,
        });
        group.call_site.merge_location(fact.call_site.location());
        group.events = group.events.saturating_add(1);
    }
    let hotspots = by_site.into_values().collect::<Vec<_>>().into_boxed_slice();
    Some(OperationGroup {
        operation,
        summary: aggregate_summary(facts),
        hotspots,
    })
}

fn aggregate_summary<'a>(facts: impl IntoIterator<Item = &'a Fact>) -> Summary {
    let mut events = 0_u64;
    let mut objects = BTreeSet::new();
    let mut threads = BTreeSet::new();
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
    use seismograph::recorder::event::{EventKind, ObjectId};
    use seismograph::recorder::thread::ThreadId;

    use super::{Fact, aggregate_summary, operation_group};
    use crate::build::{EventObservation, EventObserver};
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
        let group = operation_group(Operation::MutexContention, &refs).unwrap();
        assert_eq!(group.summary.events(), 2);
        assert_eq!(group.hotspots().len(), 1);
        assert_eq!(group.hotspots()[0].events(), 2);
        assert_eq!(group.hotspots()[0].location(), Some(&location));

        let summary = aggregate_summary(facts.iter());
        assert_eq!(
            (summary.events(), summary.objects(), summary.threads(), summary.contentions()),
            (2, 1, 2, 2)
        );
    }

    #[test]
    fn builder_observes_only_nonallocation_primitive_operations() {
        let mut builder = super::Builder::new();
        for (index, kind) in [EventKind::Allocation, EventKind::CacheHit, EventKind::MutexAccess]
            .into_iter()
            .enumerate()
        {
            builder.observe(EventObservation {
                index,
                thread_id: ThreadId::new(1),
                kind,
                is_runtime: false,
            });
        }
        assert_eq!(builder.event_indices, [2]);
    }
}
