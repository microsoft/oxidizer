// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Retained events, shared stacks, and indexed interval lookup.

use std::num::NonZeroU64;
use std::ops::Range;
use std::slice;
use std::sync::{Arc, OnceLock};
use std::time::Instant;

use seismograph::recorder::event::{Address, EventKind, EventPayload, EventSequence, EventTimestamp};
use seismograph::recorder::thread::ThreadId;

use crate::capture::{CompactEvent, Storage};
use crate::{CallSite, Error};

/// Original zero-based event position within one capture.
#[derive(Clone, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct EventId(NonZeroU64);

impl EventId {
    pub(crate) fn from_index(index: usize) -> Result<Self, Error> {
        // #[gamma::skip(try.propagate_to_unwrap, literal.str_to_empty, literal.str_to_xyzzy, tag = "unreachable", reason = "Rust supports only 16-, 32-, and 64-bit usize targets, so usize always converts to u64 and this conversion cannot fail.")]
        let index = u64::try_from(index).map_err(|source| Error::source("event position exceeds 64 bits", source))?;
        index
            .checked_add(1)
            .and_then(NonZeroU64::new)
            .map(Self)
            .ok_or_else(|| Error::message("event position cannot use the reserved maximum value"))
    }

    /// Returns the original zero-based source position.
    #[must_use]
    pub const fn get(&self) -> u64 {
        self.0.get() - 1
    }
}

/// Identity of one distinct ordered stack within a capture.
#[derive(Clone, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct StackId(NonZeroU64);

impl StackId {
    pub(crate) fn from_index(index: usize) -> Result<Self, Error> {
        // #[gamma::skip(try.propagate_to_unwrap, literal.str_to_empty, literal.str_to_xyzzy, tag = "unreachable", reason = "Rust supports only 16-, 32-, and 64-bit usize targets, so usize always converts to u64 and this conversion cannot fail.")]
        let index = u64::try_from(index).map_err(|source| Error::source("stack position exceeds 64 bits", source))?;
        index
            .checked_add(1)
            .and_then(NonZeroU64::new)
            .map(Self)
            .ok_or_else(|| Error::message("stack position cannot use the reserved maximum value"))
    }

    /// Returns the capture-scoped stack position.
    #[must_use]
    pub const fn get(&self) -> u64 {
        self.0.get() - 1
    }
}

impl std::fmt::Debug for EventId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_tuple("EventId").field(&self.get()).finish()
    }
}

impl std::fmt::Debug for StackId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_tuple("StackId").field(&self.get()).finish()
    }
}

/// Event counts for one collection.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct EventSummary {
    /// Source-reported events before retention loss, when known.
    pub reported: Option<u64>,
    /// Events retained in this collection.
    pub retained: u64,
    /// Source-reported overwritten events, when known.
    pub lost: Option<u64>,
    /// Events selected by this collection.
    pub selected: u64,
}

/// An immutable event collection with source-order and on-demand chronological indexes.
pub struct EventCollection {
    pub(crate) storage: Arc<Storage>,
    source_order: SourceOrder,
    chronological: OnceLock<Box<[EventIndex]>>,
    summary: EventSummary,
}

/// A borrowed typed view of one retained event.
pub struct EventRef<'a> {
    id: EventId,
    event: &'a CompactEvent,
    storage: &'a Storage,
}

/// Events selected by one or more timestamp intervals.
pub struct EventRange<'a> {
    storage: &'a Storage,
    indices: Vec<EventIndex>,
}

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub(crate) struct EventIndex(u32);

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
struct ChronologicalKey {
    instant: Instant,
    thread_id: ThreadId,
    sequence: EventSequence,
    index: EventIndex,
}

enum SourceOrder {
    All(usize),
    Selected(Vec<EventIndex>),
}

enum SourceIndices<'a> {
    All(Range<usize>),
    Selected(slice::Iter<'a, EventIndex>),
}

impl Iterator for SourceIndices<'_> {
    type Item = EventIndex;

    fn next(&mut self) -> Option<Self::Item> {
        match self {
            Self::All(indices) => indices
                .next()
                .map(|index| EventIndex::from_usize(index).expect("event count was validated before collections were built")),
            Self::Selected(indices) => indices.next().copied(),
        }
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        let len = self.len();
        (len, Some(len))
    }
}

impl ExactSizeIterator for SourceIndices<'_> {
    fn len(&self) -> usize {
        match self {
            Self::All(indices) => indices.len(),
            Self::Selected(indices) => indices.len(),
        }
    }
}

impl ChronologicalKey {
    fn for_event(index: EventIndex, event: &CompactEvent) -> Option<Self> {
        event.instant.map(|instant| Self {
            instant,
            thread_id: event.thread_id,
            sequence: event.sequence,
            index,
        })
    }

    fn lower_bound(instant: Instant) -> Self {
        Self {
            instant,
            thread_id: ThreadId::new(0),
            sequence: EventSequence::new(0),
            index: EventIndex(0),
        }
    }
}

impl EventCollection {
    pub(crate) fn all(storage: Arc<Storage>, summary: EventSummary) -> Self {
        let len = storage.events.len();
        Self::from_order(storage, SourceOrder::All(len), summary)
    }

    pub(crate) fn new(storage: Arc<Storage>, source_order: Vec<usize>, summary: EventSummary) -> Self {
        debug_assert!(source_order.is_sorted());
        let source_order = source_order
            .into_iter()
            .map(|index| EventIndex::from_usize(index).expect("event count was validated before collections were built"))
            .collect::<Vec<_>>();
        Self::from_order(storage, SourceOrder::Selected(source_order), summary)
    }

    pub(crate) fn from_event_indices(storage: Arc<Storage>, source_order: Vec<EventIndex>, summary: EventSummary) -> Self {
        debug_assert!(source_order.is_sorted());
        Self::from_order(storage, SourceOrder::Selected(source_order), summary)
    }

    fn from_order(storage: Arc<Storage>, source_order: SourceOrder, summary: EventSummary) -> Self {
        Self {
            storage,
            source_order,
            chronological: OnceLock::new(),
            summary,
        }
    }

    fn chronological(&self) -> &[EventIndex] {
        self.chronological.get_or_init(|| {
            let mut keys = self
                .source_order
                .indices()
                .filter_map(|index| ChronologicalKey::for_event(index, &self.storage.events[index.as_usize()]))
                .collect::<Vec<_>>();
            keys.sort_unstable();
            keys.into_iter().map(|key| key.index).collect::<Vec<_>>().into_boxed_slice()
        })
    }

    /// Returns this collection's event counts.
    #[must_use]
    pub fn summary(&self) -> &EventSummary {
        &self.summary
    }

    /// Returns the number of retained event occurrences.
    #[must_use]
    pub fn len(&self) -> usize {
        self.source_order.len()
    }

    /// Returns true when the collection contains no event occurrences.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.source_order.len() == 0
    }

    /// Looks up an event from this capture. Returns `None` if the collection excludes it.
    #[must_use]
    pub fn get(&self, id: &EventId) -> Option<EventRef<'_>> {
        let index = EventIndex(u32::try_from(id.get()).ok()?);
        let present = match &self.source_order {
            SourceOrder::All(len) => index.as_usize() < *len,
            SourceOrder::Selected(indices) => indices.binary_search(&index).is_ok(),
        };
        present.then(|| EventRef::new(index.as_usize(), &self.storage))
    }

    /// Iterates event occurrences in original source order.
    #[must_use]
    pub fn iter(&self) -> impl ExactSizeIterator<Item = EventRef<'_>> {
        self.source_order
            .indices()
            .map(|index| EventRef::new(index.as_usize(), &self.storage))
    }

    pub(crate) fn index_iter(&self) -> impl ExactSizeIterator<Item = usize> + '_ {
        self.source_order.indices().map(EventIndex::as_usize)
    }

    pub(crate) fn selected_indices(&self) -> Option<&[EventIndex]> {
        match &self.source_order {
            SourceOrder::All(_) => None,
            SourceOrder::Selected(indices) => Some(indices),
        }
    }

    pub(crate) fn first_id(&self) -> Option<EventId> {
        let index = match &self.source_order {
            SourceOrder::All(len) => (*len > 0).then_some(0),
            SourceOrder::Selected(indices) => indices.first().map(|index| index.as_usize()),
        }?;
        Some(EventId::from_index(index).expect("event indexes were validated while the model was built"))
    }

    pub(crate) fn last_id(&self) -> Option<EventId> {
        let index = match &self.source_order {
            SourceOrder::All(len) => len.checked_sub(1),
            SourceOrder::Selected(indices) => indices.last().map(|index| index.as_usize()),
        }?;
        Some(EventId::from_index(index).expect("event indexes were validated while the model was built"))
    }

    /// Selects events in one half-open timestamp interval.
    ///
    /// # Errors
    ///
    /// Returns an error when the interval is reversed or the capture clock is
    /// unavailable.
    pub fn in_range(&self, range: Range<Instant>) -> Result<EventRange<'_>, Error> {
        self.require_clock()?;
        validate_range(&range)?;
        // #[gamma::skip(cond.always_false, tag = "equivalent", reason = "Calling interval with equal half-open bounds also returns an empty index vector, so this branch only avoids unnecessary binary searches.")]
        let indices = if range.is_empty() {
            Vec::new()
        } else {
            self.interval(range.start, range.end)
        };
        Ok(EventRange {
            storage: &self.storage,
            indices,
        })
    }

    /// Selects the union of half-open timestamp intervals.
    ///
    /// Overlapping and adjacent intervals are merged before lookup. Each event
    /// occurrence appears at most once, while distinct identical records remain
    /// distinct events.
    ///
    /// # Errors
    ///
    /// Returns an error when any interval is reversed or the capture clock is
    /// unavailable.
    pub fn in_ranges(&self, ranges: &[Range<Instant>]) -> Result<EventRange<'_>, Error> {
        self.require_clock()?;
        let mut intervals = Vec::with_capacity(ranges.len());
        for range in ranges {
            validate_range(range)?;
            // #[gamma::skip(cond.always_true, tag = "equivalent", reason = "Including an empty half-open interval cannot add an event or change the union produced by the nonempty intervals.")]
            if !range.is_empty() {
                intervals.push((range.start, range.end));
            }
        }
        intervals.sort_unstable();
        let mut merged: Vec<(Instant, Instant)> = Vec::with_capacity(intervals.len());
        for (start, end) in intervals {
            // #[gamma::skip(relational.le_to_lt, tag = "equivalent", reason = "Adjacent half-open intervals contain disjoint events; merging them or querying them separately produces the same chronological union without duplicates.")]
            if let Some((_, previous_end)) = merged.last_mut()
                && start <= *previous_end
            {
                // #[gamma::skip(relational.gt_to_ge, tag = "equivalent", reason = "When the ends are equal, assigning the same end value is observationally identical to leaving it unchanged.")]
                if end > *previous_end {
                    *previous_end = end;
                }
            } else {
                merged.push((start, end));
            }
        }
        let mut indices = Vec::new();
        for (start, end) in merged {
            indices.extend(self.interval(start, end));
        }
        Ok(EventRange {
            storage: &self.storage,
            indices,
        })
    }

    fn require_clock(&self) -> Result<(), Error> {
        self.storage
            .clock
            .ticks_per_second()
            .ok_or_else(Error::unavailable_clock)
            .map(|_| ())
    }

    fn interval(&self, start: Instant, end: Instant) -> Vec<EventIndex> {
        let chronological = self.chronological();
        let start = ChronologicalKey::lower_bound(start);
        let end = ChronologicalKey::lower_bound(end);
        let key = |index| {
            ChronologicalKey::for_event(index, &self.storage.events[index.as_usize()])
                .expect("chronological indexes include only events with normalized instants")
        };
        let first = chronological.partition_point(|&index| key(index) < start);
        let last = chronological.partition_point(|&index| key(index) < end);
        chronological[first..last].to_vec()
    }
}

impl SourceOrder {
    fn len(&self) -> usize {
        match self {
            Self::All(len) => *len,
            Self::Selected(indices) => indices.len(),
        }
    }

    fn indices(&self) -> SourceIndices<'_> {
        match self {
            Self::All(len) => SourceIndices::All(0..*len),
            Self::Selected(indices) => SourceIndices::Selected(indices.iter()),
        }
    }
}

impl<'a> EventRef<'a> {
    pub(crate) fn new(index: usize, storage: &'a Storage) -> Self {
        Self {
            id: EventId::from_index(index).expect("event indexes were validated while the model was built"),
            event: &storage.events[index],
            storage,
        }
    }

    /// Returns the event's original source position.
    #[must_use]
    pub fn id(&self) -> EventId {
        self.id.clone()
    }

    /// Returns the recorder thread identity.
    #[must_use]
    pub fn thread_id(&self) -> ThreadId {
        self.event.thread_id
    }

    /// Returns the recorder-local sequence.
    #[must_use]
    pub fn sequence(&self) -> EventSequence {
        self.event.sequence
    }

    /// Returns the original captured timestamp.
    #[must_use]
    pub fn timestamp(&self) -> EventTimestamp {
        self.event.timestamp
    }

    /// Returns the normalized instant when the timestamp clock is usable.
    #[must_use]
    pub fn instant(&self) -> Option<Instant> {
        self.event.instant
    }

    /// Returns the producer event kind.
    #[must_use]
    pub fn kind(&self) -> EventKind {
        self.event.kind
    }

    /// Returns the fixed-shape producer payload.
    #[must_use]
    pub fn payload(&self) -> EventPayload {
        self.event.payload
    }

    /// Returns the unified call-site identity combining captured stack and source location.
    #[must_use]
    pub fn call_site(&self) -> &'a CallSite {
        &self.event.call_site
    }

    /// Returns captured frames in their original order, including recursion.
    #[must_use]
    pub fn stack(&self) -> Option<&'a [Address]> {
        self.event
            .call_site
            .stack_id()
            .and_then(|id| usize::try_from(id.get()).ok())
            .and_then(|index| self.storage.stacks.get(index))
            .map(AsRef::as_ref)
    }
}

impl EventRange<'_> {
    /// Returns the number of selected event occurrences.
    #[must_use]
    pub fn len(&self) -> usize {
        self.indices.len()
    }

    /// Returns true when no event occurrence matched.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.indices.is_empty()
    }

    /// Iterates selected events in chronological order.
    #[must_use]
    pub fn iter(&self) -> impl ExactSizeIterator<Item = EventRef<'_>> {
        self.indices.iter().map(|index| EventRef::new(index.as_usize(), self.storage))
    }
}

impl EventIndex {
    pub(crate) fn from_usize(index: usize) -> Result<Self, Error> {
        u32::try_from(index)
            .map(Self)
            .map_err(|source| Error::source("event position exceeds 32 bits", source))
    }

    pub(crate) fn as_usize(self) -> usize {
        usize::try_from(self.0).expect("u32 fits in usize")
    }
}

impl std::fmt::Debug for EventRef<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("EventRef")
            .field("id", &self.id)
            .field("thread_id", &self.event.thread_id)
            .field("sequence", &self.event.sequence)
            .field("instant", &self.event.instant)
            .field("kind", &self.event.kind)
            .field("payload", &self.event.payload)
            .field("call_site", &self.event.call_site)
            .finish()
    }
}

impl std::fmt::Debug for EventRange<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("EventRange").field("len", &self.len()).finish()
    }
}

impl std::fmt::Debug for EventCollection {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("EventCollection")
            .field("summary", &self.summary)
            .finish_non_exhaustive()
    }
}

fn validate_range(range: &Range<Instant>) -> Result<(), Error> {
    if range.start > range.end {
        Err(Error::invalid_range())
    } else {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use seismograph::recorder::event::{Event, EventClock, EventKind, EventPayload, EventSequence, EventTimestamp, Events, ObjectId};
    use seismograph::recorder::thread::ThreadId;
    use seismograph::snapshot::DecodedSnapshot;

    use super::{EventId, EventIndex, StackId};
    use crate::Model;

    #[test]
    fn all_event_collections_report_none_selected_indices_and_exact_first_id() {
        let empty = Model::from_snapshot(DecodedSnapshot::default()).unwrap();
        assert_eq!(empty.capture().events().selected_indices(), None);
        assert_eq!(empty.capture().events().first_id(), None);

        let mut decoded = DecodedSnapshot::new();
        decoded.events = Events::new();
        decoded.events.events = vec![
            Event::new(
                ThreadId::new(1),
                EventSequence::new(1),
                EventKind::ArcClone,
                EventPayload::Object(ObjectId::new(1)),
            )
            .timestamp(EventTimestamp::from_ticks(1)),
        ];
        let populated = Model::from_snapshot(decoded).unwrap();
        assert_eq!(populated.capture().events().selected_indices(), None);
        assert_eq!(populated.capture().events().first_id().map(|id| id.get()), Some(0));
    }

    #[test]
    fn public_ids_keep_zero_based_values_and_debug_output() {
        let event = EventId::from_index(0).unwrap();
        let stack = StackId::from_index(7).unwrap();

        assert_eq!(event.get(), 0);
        assert_eq!(stack.get(), 7);
        assert_eq!(format!("{event:?}"), "EventId(0)");
        assert_eq!(format!("{stack:?}"), "StackId(7)");
    }

    #[cfg(target_pointer_width = "64")]
    #[test]
    fn compact_indexes_reject_values_above_u32() {
        use std::error::Error as _;

        assert_eq!(EventIndex::from_usize(u32::MAX as usize).unwrap().as_usize(), u32::MAX as usize);
        let overflow = u32::MAX as usize + 1;
        let error = EventIndex::from_usize(overflow).unwrap_err();
        let cause = u32::try_from(overflow).unwrap_err();
        assert!(error.source().unwrap().is::<std::num::TryFromIntError>());
        assert_eq!(
            error.to_string().lines().next().unwrap(),
            format!("event position exceeds 32 bits: {cause}")
        );
        assert_eq!(
            EventId::from_index(usize::MAX).unwrap_err().to_string().lines().next().unwrap(),
            "event position cannot use the reserved maximum value"
        );
        assert_eq!(
            StackId::from_index(usize::MAX).unwrap_err().to_string().lines().next().unwrap(),
            "stack position cannot use the reserved maximum value"
        );
    }

    #[test]
    fn collections_preserve_exact_lengths_and_half_open_boundaries() {
        let events = [(10, 0, 0), (30, 1, 30), (20, 1, 20)].map(|(ticks, thread, sequence)| {
            Event::new(
                ThreadId::new(thread),
                EventSequence::new(sequence),
                EventKind::MutexAccess,
                EventPayload::Object(ObjectId::new(ticks)),
            )
            .timestamp(EventTimestamp::from_ticks(ticks))
            .call_stack(vec![seismograph::recorder::event::Address::new(ticks)])
        });
        let mut snapshot = DecodedSnapshot::new();
        snapshot.events.clock = EventClock::ProcessMonotonic;
        snapshot.events.events = events.into();
        let model = Model::from_snapshot(snapshot).unwrap();
        let collection = model.capture().events();
        assert_eq!(collection.iter().size_hint(), (3, Some(3)));
        assert_eq!(collection.len(), 3);
        assert!(!collection.is_empty());
        assert!(collection.get(&EventId::from_index(3).unwrap()).is_none());
        assert!(collection.iter().all(|event| event.instant().is_some() && event.stack().is_some()));

        let anchor = model.capture().instant_anchor().unwrap();
        let at = |ticks| anchor + Duration::from_nanos(ticks);
        let middle = collection.in_range(at(10)..at(20)).unwrap();
        assert_eq!(middle.len(), 1);
        assert!(!middle.is_empty());
        assert_eq!(middle.iter().size_hint(), (1, Some(1)));
        assert_eq!(middle.iter().next().unwrap().timestamp(), EventTimestamp::from_ticks(20));
        assert!(collection.in_range(at(10)..at(10)).unwrap().is_empty());

        let adjacent = collection.in_ranges(&[at(10)..at(21), at(0)..at(10)]).unwrap();
        assert_eq!(
            adjacent.iter().map(|event| event.timestamp().ticks()).collect::<Vec<_>>(),
            [10, 20, 30]
        );
        let overlapping = collection.in_ranges(&[at(0)..at(21), at(10)..at(20)]).unwrap();
        assert_eq!(overlapping.len(), 3);
        let before = anchor.checked_sub(Duration::from_nanos(1)).unwrap();
        assert!(collection.in_range(before..anchor).unwrap().is_empty());

        let empty = Model::from_snapshot(DecodedSnapshot::default()).unwrap();
        assert!(empty.capture().events().is_empty());
        assert_eq!(empty.capture().events().first_id(), None);
        assert_eq!(empty.capture().events().last_id(), None);
        assert_eq!(collection.first_id().map(|id| id.get()), Some(0));
        assert_eq!(collection.last_id().map(|id| id.get()), Some(2));
        assert_eq!(collection.index_iter().collect::<Vec<_>>(), [0, 1, 2]);

        let thread_one = model.threads().get(ThreadId::new(1)).unwrap().events();
        assert_eq!(thread_one.first_id().map(|id| id.get()), Some(1));
        assert_eq!(thread_one.last_id().map(|id| id.get()), Some(2));
        assert_eq!(thread_one.index_iter().collect::<Vec<_>>(), [1, 2]);
    }

    #[cfg(target_pointer_width = "64")]
    #[test]
    fn event_lookup_rejects_ids_that_do_not_fit_compact_indexes() {
        let model = Model::from_snapshot(DecodedSnapshot::default()).unwrap();
        let id = EventId::from_index(u32::MAX as usize + 1).unwrap();
        assert!(model.capture().events().get(&id).is_none());
    }

    #[test]
    fn chronological_lower_bounds_precede_every_same_instant_event_key() {
        let instant = std::time::Instant::now();
        let lower = super::ChronologicalKey::lower_bound(instant);
        let later = super::ChronologicalKey {
            instant,
            thread_id: ThreadId::new(0),
            sequence: EventSequence::new(0),
            index: EventIndex(1),
        };
        assert!(lower < later);
    }
}
