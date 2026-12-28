// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Per-Sink memory of the [`Interest`](crate::processing::Interest) that
//! processors declare for compile-time event types.
//!
//! A Sink in which at least one processor answers `interest` owns an
//! [`InterestCache`]. All threads share its table. A lookup takes no lock,
//! writes no shared memory and uses no thread-local storage, so a Sink can
//! also emit from a thread-local destructor while its thread exits. Each
//! classification carries the sum of the [`InterestGeneration`]s of the
//! processors at the time the Sink made it, and counts only while that sum is
//! current.

use std::any::TypeId;
use std::hash::BuildHasher;
use std::sync::atomic::{AtomicU64, Ordering, fence};
use std::sync::{Arc, Mutex, OnceLock, PoisonError};

use rustc_hash::FxBuildHasher;

use crate::processing::InterestGeneration;

/// How many event types the table of a Sink has room for.
///
/// A Sink usually emits a few dozen event types. With room for 256, the
/// [`WINDOW`] of a new type is rarely full, and the table of a Sink takes
/// about 15 KiB. A larger value costs memory in each Sink with answering
/// processors. A smaller value leaves more types without room. A Sink asks
/// every processor about each event of such a type, as a Sink without
/// answering processors does.
const CAPACITY: usize = 256;

/// How many entries can hold an event type, counted from the entry that the
/// hash of the type selects.
///
/// A lookup for a type that the table does not hold reads up to this many
/// entries, so the value bounds the cost of such a lookup. A smaller value
/// leaves more types without room while the table still has free entries.
const WINDOW: usize = 8;

/// Which processors of a Sink receive an event type without being asked, and
/// which ones the Sink must ask.
///
/// Bit `i` stands for processor `i`, counted across every child Sink of a
/// composite. A processor whose bit is in neither mask never receives events
/// of the type.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Classification {
    /// Processors that receive the event without a call to `is_interested`.
    pub(super) always: u64,
    /// Processors that the Sink asks with `is_interested`.
    pub(super) ask: u64,
}

impl Classification {
    /// Asks every processor. Used in Sinks without answering processors, for
    /// events whose description has no type id, and for event types that find
    /// no room in the table.
    pub(super) const ASK_ALL: Self = Self { always: 0, ask: u64::MAX };

    /// Returns `true` if no processor can want the event.
    pub(super) const fn is_empty(self) -> bool {
        self.always | self.ask == 0
    }
}

/// The classifications that a Sink remembers, and what it needs to check them.
///
/// The table has room for `N` event types. Clones share the table.
#[derive(Clone, Debug)]
pub(super) struct InterestCache<const N: usize = CAPACITY>(Arc<Shared>);

#[derive(Debug)]
struct Shared {
    /// The processors that answer `interest`, one bit per processor.
    answering: u64,
    /// The generations of the answering processors whose answers can change.
    generations: Box<[InterestGeneration]>,
    /// The table, with `WINDOW - 1` more entries than it has room for types,
    /// so that no window wraps around.
    entries: Box<[Entry]>,
    /// Lets one thread at a time change the entries. Lookups do not take it.
    writer: Mutex<()>,
}

/// The classification of one event type.
///
/// A writer makes the sequence odd before it changes the fields and even
/// again after, so a reader can tell when it read a mix of two writes.
#[derive(Debug, Default)]
struct Entry {
    /// The event type. Set once, after the fields hold its first
    /// classification.
    type_id: OnceLock<TypeId>,
    /// Odd while a writer changes the fields below.
    sequence: AtomicU64,
    /// The sum of the generations that the classification belongs to.
    generation: AtomicU64,
    /// [`Classification::always`].
    always: AtomicU64,
    /// [`Classification::ask`].
    ask: AtomicU64,
}

impl Entry {
    /// Returns the classification if it belongs to `generation` and no writer
    /// changed it while this thread read it.
    #[inline]
    fn read(&self, generation: u64) -> Option<Classification> {
        let sequence = self.sequence.load(Ordering::Acquire);
        let remembered = self.generation.load(Ordering::Relaxed);
        let classification = Classification {
            always: self.always.load(Ordering::Relaxed),
            ask: self.ask.load(Ordering::Relaxed),
        };
        // Keeps the loads above before the second load of the sequence.
        // #[gamma::skip(stmt.delete_call, reason = "Only a writer that runs during the read can observe a missing fence. tests/loom_interest_cache.rs fails without it.")]
        fence(Ordering::Acquire);
        // No writer was at work at the first load, and the classification
        // belongs to `generation`.
        let usable = sequence.is_multiple_of(2) && remembered == generation;
        // #[gamma::skip(logical.and_remove_right, reason = "Only a writer that runs during the read changes the sequence between its two loads. tests/loom_interest_cache.rs fails without this check.")]
        (usable && self.sequence.load(Ordering::Relaxed) == sequence).then_some(classification)
    }

    /// Stores `classification` for `generation`.
    ///
    /// The caller holds the writer lock of the cache.
    fn write(&self, generation: u64, classification: Classification) {
        let sequence = self.sequence.load(Ordering::Relaxed);
        // #[gamma::skip(stmt.delete_call, literal.int_decrement, literal.int_increment, reason = "Only a reader that runs during the write sees the odd sequence. tests/loom_interest_cache.rs fails without it.")]
        self.sequence.store(sequence.wrapping_add(1), Ordering::Relaxed);
        // Keeps the odd sequence before the stores below.
        // #[gamma::skip(stmt.delete_call, reason = "Only a reader that runs during the write can observe a missing fence. tests/loom_interest_cache.rs fails without it.")]
        fence(Ordering::Release);
        self.generation.store(generation, Ordering::Relaxed);
        self.always.store(classification.always, Ordering::Relaxed);
        self.ask.store(classification.ask, Ordering::Relaxed);
        // #[gamma::skip(literal.int_to_zero, reason = "A sequence that returns to its old value hides the write only from a reader that runs during it. tests/loom_interest_cache.rs fails with it.")]
        self.sequence.store(sequence.wrapping_add(2), Ordering::Release);
    }
}

impl<const N: usize> InterestCache<N> {
    /// Creates an empty cache for the processors in the mask `answering`,
    /// which answer `interest`, and the `generations` of those whose answers
    /// can change.
    pub(super) fn new(answering: u64, generations: Vec<InterestGeneration>) -> Self {
        Self(Arc::new(Shared {
            answering,
            generations: generations.into_boxed_slice(),
            // #[gamma::skip(range.exclusive_to_inclusive, arith.sub_to_add, arith.sub_to_div, literal.int_decrement, tag = "equivalent", reason = "Entries after the end of the last window are never read.")]
            entries: (0..N + WINDOW - 1).map(|_| Entry::default()).collect(),
            writer: Mutex::new(()),
        }))
    }

    /// Returns the processors that answer `interest`, one bit per processor.
    pub(super) fn answering(&self) -> u64 {
        self.0.answering
    }

    /// Returns the classification that the Sink remembers for events of
    /// `type_id`, unless a processor invalidated its answers since.
    ///
    /// Returns [`Classification::ASK_ALL`] for a type that finds no room in
    /// the table.
    #[inline]
    pub(super) fn find(&self, type_id: TypeId) -> Result<Classification, Miss> {
        let generation = self.generation();
        for entry in self.window(type_id) {
            match entry.type_id.get() {
                Some(&remembered) if remembered == type_id => {
                    return entry.read(generation).ok_or(Miss { generation });
                }
                Some(_) => {}
                // Each type takes the first free entry of its window, and no
                // type leaves the table, so a free entry ends the search.
                None => return Err(Miss { generation }),
            }
        }
        Ok(Classification::ASK_ALL)
    }

    /// Remembers the `classification` that the Sink made for events of
    /// `type_id` after `miss`.
    ///
    /// The classification counts only while no processor invalidates its
    /// answers, counted from the lookup that missed. Does nothing if the
    /// window of the type is full of other types.
    pub(super) fn remember(&self, type_id: TypeId, miss: Miss, classification: Classification) {
        let _writer = self.0.writer.lock().unwrap_or_else(PoisonError::into_inner);
        for entry in self.window(type_id) {
            if entry.type_id.get().is_some_and(|remembered| *remembered != type_id) {
                continue;
            }
            entry.write(miss.generation, classification);
            // Lookups skip a free entry, so a lookup that matches the type
            // also sees the classification written above.
            entry.type_id.get_or_init(|| type_id);
            return;
        }
    }

    /// Returns the entries that can hold events of `type_id`, in the order of
    /// the search.
    #[inline]
    fn window(&self, type_id: TypeId) -> &[Entry] {
        #[expect(clippy::cast_possible_truncation, reason = "only the low bits of the hash select the first entry")]
        let first = FxBuildHasher.hash_one(type_id) as usize % N;
        self.0
            .entries
            .get(first..first + WINDOW)
            .expect("the table has WINDOW - 1 more entries than room for N types, and the first entry is below N")
    }

    /// Returns the sum of the generations of the processors. It changes when
    /// one of them changes, and it never returns to an earlier value, because
    /// each generation only grows.
    #[inline]
    fn generation(&self) -> u64 {
        self.0
            .generations
            .iter()
            // #[gamma::skip(literal.int_increment, tag = "equivalent", reason = "Every sum carries the same offset, so comparisons between sums keep their results.")]
            .fold(0, |sum, generation| sum.wrapping_add(generation.current()))
    }
}

/// A classification that the Sink does not remember, or one that is outdated.
///
/// Holds the generation that the lookup saw, so that a classification made
/// after the lookup counts only while no processor invalidates its answers.
#[derive(Clone, Copy, Debug)]
pub(super) struct Miss {
    generation: u64,
}

#[cfg_attr(coverage_nightly, coverage(off))]
#[cfg(test)]
mod tests {
    use super::*;

    const CLASSIFICATION: Classification = Classification { always: 0b01, ask: 0b10 };
    const OTHER: Classification = Classification { always: 0b10, ask: 0b01 };

    /// Nine event types, one more than a window holds.
    fn nine_types() -> [TypeId; 9] {
        [
            TypeId::of::<u8>(),
            TypeId::of::<u16>(),
            TypeId::of::<u32>(),
            TypeId::of::<u64>(),
            TypeId::of::<u128>(),
            TypeId::of::<i8>(),
            TypeId::of::<i16>(),
            TypeId::of::<i32>(),
            TypeId::of::<i64>(),
        ]
    }

    #[test]
    fn a_classification_counts_until_a_generation_changes() {
        let first = InterestGeneration::new();
        let second = InterestGeneration::new();
        let cache: InterestCache = InterestCache::new(0b11, vec![first.clone(), second.clone()]);
        let type_id = TypeId::of::<u8>();

        let miss = cache.find(type_id).unwrap_err();
        cache.remember(type_id, miss, CLASSIFICATION);
        assert_eq!(cache.find(type_id).unwrap(), CLASSIFICATION);
        assert_eq!(cache.answering(), 0b11);

        // Both generations change, so a difference would stay the same.
        first.invalidate();
        second.invalidate();
        let miss = cache.find(type_id).unwrap_err();
        cache.remember(type_id, miss, OTHER);
        assert_eq!(cache.find(type_id).unwrap(), OTHER);
    }

    #[test]
    fn a_classification_made_while_a_generation_changes_does_not_count() {
        let generation = InterestGeneration::new();
        let cache: InterestCache = InterestCache::new(0b1, vec![generation.clone()]);
        let type_id = TypeId::of::<u8>();

        let miss = cache.find(type_id).unwrap_err();
        generation.invalidate();
        cache.remember(type_id, miss, CLASSIFICATION);

        cache.find(type_id).unwrap_err();
    }

    #[test]
    fn classifications_belong_to_one_event_type_and_hold_on_every_thread() {
        let cache: InterestCache = InterestCache::new(0b1, Vec::new());
        let clone = cache.clone();
        let type_id = TypeId::of::<u8>();
        let miss = cache.find(type_id).unwrap_err();
        cache.remember(type_id, miss, CLASSIFICATION);

        cache.find(TypeId::of::<u16>()).unwrap_err();
        std::thread::scope(|scope| {
            scope.spawn(|| assert_eq!(cache.find(type_id).unwrap(), CLASSIFICATION));
        });
        assert_eq!(clone.find(type_id).unwrap(), CLASSIFICATION);
    }

    #[test]
    fn a_lookup_ignores_a_classification_while_a_writer_changes_it() {
        let cache: InterestCache = InterestCache::new(0b1, Vec::new());
        let type_id = TypeId::of::<u8>();
        let miss = cache.find(type_id).unwrap_err();
        cache.remember(type_id, miss, CLASSIFICATION);
        let entry = cache
            .window(type_id)
            .iter()
            .find(|entry| entry.type_id.get() == Some(&type_id))
            .unwrap();

        // A writer makes the sequence odd before it changes the fields, and
        // even again after.
        let sequence = entry.sequence.fetch_add(1, Ordering::Relaxed);
        cache.find(type_id).unwrap_err();
        entry.sequence.store(sequence + 2, Ordering::Relaxed);
        assert_eq!(cache.find(type_id).unwrap(), CLASSIFICATION);
    }

    #[test]
    fn types_without_room_ask_every_processor() {
        // With room for one type, every type has the same window.
        let cache = InterestCache::<1>::new(0b1, Vec::new());
        let [fitting @ .., extra] = nine_types();
        for type_id in fitting {
            let miss = cache.find(type_id).unwrap_err();
            cache.remember(type_id, miss, CLASSIFICATION);
        }

        assert_eq!(cache.find(extra).unwrap(), Classification::ASK_ALL);
        cache.remember(extra, Miss { generation: 0 }, OTHER);
        assert_eq!(cache.find(extra).unwrap(), Classification::ASK_ALL);
        for type_id in fitting {
            assert_eq!(cache.find(type_id).unwrap(), CLASSIFICATION);
        }
    }
}
