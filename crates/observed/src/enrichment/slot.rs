// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Thread-local enrichment storage: linked-list nodes, RAII guards, and cross-thread transfer.
//!
//! See the [Enrichment](crate#enrichment) section for a high-level overview.

use std::any::type_name;
use std::cell::RefCell;
use std::cmp::Reverse;
use std::collections::BinaryHeap;
use std::sync::{Arc as SharedIdentity, Mutex, PoisonError};

use performables::arc::Arc;
use smallvec::{SmallVec, smallvec};
use thread_aware::{Thread, ThreadAware};

use crate::SinkId;
use crate::enrichment::{Enrichment, EnrichmentEntry};

pub(crate) type OptEnrichmentNode = Option<Arc<EnrichmentNode>>;

/// Inline capacity for per-sink enrichment slot lists. Composite sinks
/// typically fan out to only a handful of children, so 3 covers the common
/// case without heap-spilling; larger fan-outs spill to the heap transparently.
const INLINE_SLOT_CAPACITY: usize = 3;

/// A single node in the linked enrichment chain.
#[derive(Debug, Clone)]
pub(crate) struct EnrichmentNode {
    pub(crate) entries: Arc<[EnrichmentEntry]>,
    pub(crate) parent: OptEnrichmentNode,
}

/// The indices of live slots, and the sequence numbers that tell the slots
/// with one index apart.
struct Indices {
    /// The indices of dropped slots. The smallest one is used first, so that
    /// the heads of a thread stay short.
    free: BinaryHeap<Reverse<usize>>,
    /// The smallest index that no slot used yet.
    next: usize,
    /// The sequence number of the next slot. It starts at 1, because 0 marks
    /// an entry that no slot used.
    sequence: u64,
}

impl Indices {
    const fn new() -> Self {
        Self {
            free: BinaryHeap::new(),
            next: 0,
            sequence: 1,
        }
    }

    /// Returns the smallest free index, and a sequence number that no earlier
    /// call returned.
    fn take(&mut self) -> (usize, u64) {
        let index = if let Some(Reverse(index)) = self.free.pop() {
            index
        } else {
            self.next += 1;
            self.next - 1
        };
        let sequence = self.sequence;
        self.sequence += 1;
        (index, sequence)
    }

    /// Lets a later [`take`](Self::take) return `index` again.
    fn give(&mut self, index: usize) {
        self.free.push(Reverse(index));
    }
}

/// Hands out the indices of slots. Only creating and dropping a slot takes
/// the lock. Each crate version has its own, and uses it only for its own
/// slots.
static INDICES: Mutex<Indices> = Mutex::new(Indices::new());

/// The identity that the clones of a [`Slot`] share.
#[derive(Debug)]
struct Identity {
    /// The index of the slot's entry in the heads of each thread.
    index: usize,
    /// Tells this slot apart from the earlier slots with the same index.
    sequence: u64,
}

impl Identity {
    fn new() -> Self {
        let (index, sequence) = INDICES.lock().unwrap_or_else(PoisonError::into_inner).take();
        Self { index, sequence }
    }
}

impl Drop for Identity {
    // #[gamma::skip(fn_value.unit, stmt.delete_call, reason = "Only a later slot reuses the index. Tests share the allocator and run at the same time, so no test can tell which index a new slot gets. The tests of Indices cover the order of reuse.")]
    fn drop(&mut self) {
        INDICES.lock().unwrap_or_else(PoisonError::into_inner).give(self.index);
    }
}

thread_local! {
    /// The enrichment chain heads of this thread, at the index of their slot,
    /// each with the sequence number of the slot.
    ///
    /// The heads drop with the thread, so no later thread sees them. A slot
    /// ignores an entry with another sequence number: it belongs to an earlier
    /// slot with the same index. Every access goes through `try_with`: a
    /// thread-local destructor that runs after the thread dropped the heads
    /// finds none and changes none.
    static HEADS: RefCell<Vec<(u64, OptEnrichmentNode)>> = const { RefCell::new(Vec::new()) };
}

/// The enrichment chain of one sink, with one head per thread.
///
/// Clones share the identity of the slot and thus its heads.
#[derive(Clone)]
pub(crate) struct Slot(SharedIdentity<Identity>);

impl thread_aware::ThreadAware for Slot {
    fn relocate(&mut self, _source: Option<&Thread>, _destination: &Thread) {
        // Enrichment slot is thread local, it doesn't need to be relocated
    }
}

impl Slot {
    pub(crate) fn new() -> Self {
        Self(SharedIdentity::new(Identity::new()))
    }

    pub(crate) fn current(&self) -> OptEnrichmentNode {
        HEADS
            .try_with(|heads| match heads.borrow().get(self.0.index) {
                Some((sequence, head)) if *sequence == self.0.sequence => head.clone(),
                _ => None,
            })
            .ok()
            .flatten()
    }

    /// Returns `true` if both handles are clones of one slot.
    ///
    /// Slot identity is preserved by `Sink::clone` and by folding a leaf into a
    /// composite, so this identifies the underlying leaf sink.
    pub(crate) fn ptr_eq(&self, other: &Self) -> bool {
        SharedIdentity::ptr_eq(&self.0, &other.0)
    }

    /// Runs `change` on the head of this slot on this thread.
    ///
    /// Returns `None` without running `change` if this thread already dropped
    /// its heads.
    fn change<R>(&self, change: impl FnOnce(&mut OptEnrichmentNode) -> R) -> Option<R> {
        HEADS
            .try_with(|cell| {
                let (result, _earlier) = {
                    let mut heads = cell.borrow_mut();
                    let index = self.0.index;
                    let owned = matches!(heads.get(index), Some((sequence, _)) if *sequence == self.0.sequence);
                    // The head that an earlier slot with this index left drops
                    // only after the borrow of the heads ends.
                    let earlier = if owned { None } else { self.claim(&mut heads) };
                    (change(&mut heads[index].1), earlier)
                };
                result
            })
            .ok()
    }

    /// Makes the entry at the index of this slot its own, and returns the head
    /// that an earlier slot with this index left.
    #[cold]
    fn claim(&self, heads: &mut Vec<(u64, OptEnrichmentNode)>) -> OptEnrichmentNode {
        let index = self.0.index;
        if heads.len() <= index {
            // #[gamma::skip(expr.increment, literal.int_increment, tag = "equivalent", reason = "Entries that resizing adds hold no head, so a slot that finds its sequence number in one finds no head either. An extra entry only costs memory.")]
            heads.resize_with(index + 1, || (0, None));
        }
        let (sequence, head) = &mut heads[index];
        *sequence = self.0.sequence;
        head.take()
    }

    fn replace(&self, node: OptEnrichmentNode) -> OptEnrichmentNode {
        self.change(|head| std::mem::replace(head, node)).flatten()
    }

    /// Replaces the head of this slot on this thread with `node`, and returns
    /// the previous head.
    ///
    /// Returns `node` as the error if this thread already dropped its heads.
    fn try_replace(&self, mut node: OptEnrichmentNode) -> Result<OptEnrichmentNode, OptEnrichmentNode> {
        self.change(|head| std::mem::replace(head, node.take())).ok_or(node)
    }

    /// Installs a reusable node with one TLS lookup and one mutable borrow.
    ///
    /// The replacement is built before the slot changes, so an allocation
    /// panic leaves the current chain intact.
    fn push_reusable(&self, entries: &Arc<[EnrichmentEntry]>, node: &mut Option<Arc<EnrichmentNode>>) -> OptEnrichmentNode {
        self.change(|current| {
            let parent = current.clone();
            let pushed = if let Some(cached) = node {
                if let Some(cached_node) = Arc::get_mut(cached) {
                    cached_node.parent = parent;
                    Arc::clone(cached)
                } else {
                    let pushed = Arc::new(EnrichmentNode {
                        entries: Arc::clone(entries),
                        parent,
                    });
                    *cached = Arc::clone(&pushed);
                    pushed
                }
            } else {
                let pushed = Arc::new(EnrichmentNode {
                    entries: Arc::clone(entries),
                    parent,
                });
                *node = Some(Arc::clone(&pushed));
                pushed
            };
            current.replace(pushed)
        })
        .flatten()
    }

    /// Pushes entries onto the enrichment chain and returns a guard.
    ///
    /// An empty layer installs no chain node and records no restoration, so the
    /// storage boundary holds for callers that reach it without passing through
    /// [`Sink::push_enrichment`](crate::Sink).
    pub(crate) fn push(&self, entries: Arc<[EnrichmentEntry]>) -> Guard {
        if entries.is_empty() {
            return Guard::empty();
        }

        let prev = self.change(|current| {
            let next = Arc::new(EnrichmentNode {
                entries,
                parent: current.clone(),
            });
            current.replace(next)
        });
        // Without heads, the thread exits, and there is nothing to restore.
        prev.map_or_else(Guard::empty, |prev| Guard {
            slots: smallvec![(self.clone(), prev)],
        })
    }
}

impl std::fmt::Debug for Slot {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct(type_name::<Self>()).finish_non_exhaustive()
    }
}

/// RAII guard that restores previous enrichment heads when dropped.
///
/// Holds one `(slot, prev)` pair per mutation. Drop unwinds them in reverse
/// mutation order, so nested pushes onto the same slot restore correctly even
/// if a caller manages to record two mutations of one slot in a single guard.
#[must_use]
pub(crate) struct Guard {
    slots: SmallVec<[(Slot, OptEnrichmentNode); INLINE_SLOT_CAPACITY]>,
}

impl Guard {
    pub(crate) fn empty() -> Self {
        Self { slots: SmallVec::new() }
    }

    /// Flattens several guards into one. Each input guard is consumed and its
    /// `Drop` is disarmed (`mem::take` empties its slots), so the merged guard
    /// owns the restoration responsibility.
    pub(crate) fn merge(guards: impl IntoIterator<Item = Self>) -> Self {
        let mut slots = SmallVec::new();
        for mut g in guards {
            slots.extend(std::mem::take(&mut g.slots));
        }
        Self { slots }
    }
}

impl std::fmt::Debug for Guard {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct(type_name::<Self>()).finish_non_exhaustive()
    }
}

impl Drop for Guard {
    fn drop(&mut self) {
        // Reverse order: the last mutation must be undone first, otherwise two
        // mutations of one slot would restore the older head and leave the
        // newer one installed.
        for (slot, prev) in self.slots.drain(..).rev() {
            let _ = slot.replace(prev);
        }
    }
}

#[derive(Debug)]
struct PushSlot {
    slot: Slot,
    node: Option<Arc<EnrichmentNode>>,
}

/// Reusable enrichment nodes and restoration scratch for an enriched future.
///
/// Holds at most one cached node per immutable sink slot and is owned by the
/// future. A node is evicted when another owner captures it, preserving the
/// captured chain as an immutable snapshot.
#[derive(Debug)]
pub(crate) struct PushState {
    entries: Arc<[EnrichmentEntry]>,
    slots: SmallVec<[PushSlot; INLINE_SLOT_CAPACITY]>,
    previous_heads: SmallVec<[OptEnrichmentNode; INLINE_SLOT_CAPACITY]>,
}

impl PushState {
    pub(crate) fn new(entries: Arc<[EnrichmentEntry]>, slots: impl IntoIterator<Item = Slot>) -> Self {
        let slots = if entries.is_empty() {
            SmallVec::new()
        } else {
            slots
                .into_iter()
                .map(|slot| PushSlot {
                    slot,
                    node: Some(Arc::new(EnrichmentNode {
                        entries: Arc::clone(&entries),
                        parent: None,
                    })),
                })
                .collect()
        };

        Self {
            entries,
            previous_heads: SmallVec::with_capacity(slots.len()),
            slots,
        }
    }

    pub(crate) fn apply(&mut self) -> PushedGuard<'_> {
        debug_assert!(self.previous_heads.is_empty());
        for slot in &mut self.slots {
            let PushSlot { slot, node } = slot;
            self.previous_heads.push(slot.push_reusable(&self.entries, node));
        }
        PushedGuard { state: self }
    }
}

/// Restores slot heads pushed by a [`PushState`].
#[must_use]
pub(crate) struct PushedGuard<'a> {
    state: &'a mut PushState,
}

impl Drop for PushedGuard<'_> {
    fn drop(&mut self) {
        debug_assert_eq!(self.state.slots.len(), self.state.previous_heads.len());
        while let Some(previous) = self.state.previous_heads.pop() {
            let slot = &mut self.state.slots[self.state.previous_heads.len()];
            drop(slot.slot.replace(previous));

            if let Some(node) = slot.node.as_mut()
                && let Some(node) = Arc::get_mut(node)
            {
                node.parent = None;
                continue;
            }
            slot.node = None;
        }
    }
}

/// Reusable restoration scratch space for an attached future.
///
/// Capacity is fixed from the transfer's immutable slot count and retained
/// only until the attached future is dropped.
#[derive(Debug)]
pub(crate) struct ApplyState {
    previous_heads: SmallVec<[OptEnrichmentNode; INLINE_SLOT_CAPACITY]>,
}

impl ApplyState {
    fn new(slot_count: usize) -> Self {
        Self {
            previous_heads: SmallVec::with_capacity(slot_count),
        }
    }
}

/// Restores slot heads installed by an [`EnrichmentTransfer`] and returns the
/// lent heads to it.
///
/// Borrows reusable storage owned by the attached future so transfers with
/// more than [`INLINE_SLOT_CAPACITY`] slots do not allocate on every poll.
#[must_use]
pub(crate) struct AppliedGuard<'a> {
    slots: &'a mut [(Slot, OptEnrichmentNode)],
    state: &'a mut ApplyState,
}

impl std::fmt::Debug for AppliedGuard<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct(type_name::<Self>()).finish_non_exhaustive()
    }
}

impl Drop for AppliedGuard<'_> {
    fn drop(&mut self) {
        debug_assert_eq!(self.slots.len(), self.state.previous_heads.len());
        while let Some(previous) = self.state.previous_heads.pop() {
            let (slot, head) = &mut self.slots[self.state.previous_heads.len()];
            *head = slot.replace(previous);
        }
    }
}

/// Captured enrichment state for cross-thread transfer.
///
/// Created by [`Sink::transfer_context`](crate::Sink::transfer_context).
/// Carries one `(slot, head)` pair per leaf sink that contributed to the
/// capture - slot identity (the `Arc` inside [`Slot`]) is preserved across
/// `Sink::clone`, so each pair addresses the *same* enrichment chain on
/// whichever thread the transfer is applied on.
///
/// Apply on the target thread via
/// [`Transfer::apply_current_thread`](crate::context::Transfer::apply_current_thread); each captured
/// slot's head is restored independently, so divergent state across
/// composite children round-trips correctly.
#[derive(Clone, Default, ThreadAware)]
pub(crate) struct EnrichmentTransfer {
    #[thread_aware(skip)] // immutable Arc-shared state; no locks involved
    slots: SmallVec<[(Slot, OptEnrichmentNode); INLINE_SLOT_CAPACITY]>,
}

impl EnrichmentTransfer {
    /// Appends a slot's current chain head to this transfer.
    pub(crate) fn add_slot(&mut self, slot: &Slot) {
        self.slots.push((slot.clone(), slot.current()));
    }

    /// Creates the scratch storage that [`apply`](Self::apply) uses to
    /// remember the heads it replaces.
    pub(crate) fn apply_state(&self) -> ApplyState {
        ApplyState::new(self.slots.len())
    }

    /// Lends every captured head to its slot on this thread until the returned
    /// guard drops.
    ///
    /// Each head moves into its slot, and the guard moves it back when it
    /// drops, also during unwinding. The same transfer can thus be applied on
    /// every poll of a future without reference-count updates on the captured
    /// chains. While the guard lives, the transfer holds no heads that it lent.
    /// A thread that already dropped its heads takes none, so the transfer
    /// keeps them for a later poll on another thread.
    pub(crate) fn apply<'a>(&'a mut self, state: &'a mut ApplyState) -> AppliedGuard<'a> {
        debug_assert!(state.previous_heads.is_empty());
        for (slot, head) in &mut self.slots {
            match slot.try_replace(head.take()) {
                Ok(previous) => state.previous_heads.push(previous),
                Err(captured) => *head = captured,
            }
        }
        // Heads that a thread dropped stay dropped, so the slots that took a head come first.
        let lent = state.previous_heads.len();
        AppliedGuard {
            slots: &mut self.slots[..lent],
            state,
        }
    }

    /// Restores captured heads with an owned guard that can outlive this transfer.
    pub(crate) fn apply_owned(&self) -> Guard {
        let mut slots = SmallVec::with_capacity(self.slots.len());
        for (slot, head) in &self.slots {
            let prev = slot.replace(head.clone());
            slots.push((slot.clone(), prev));
        }
        Guard { slots }
    }

    /// Pushes an additional enrichment node onto every captured chain.
    /// Broadcast within the transfer's known slots; transfers with no
    /// captured slots are left unchanged.
    ///
    /// Emptiness is tested while the entries are still an owned `Vec`, so an
    /// empty layer skips the shared-slice allocation as well as the chain
    /// nodes. [`push_entries`](Self::push_entries) relies on this and on the
    /// same check in [`push_for`](Self::push_for) for its non-empty input.
    pub(crate) fn push(&mut self, additional_enrichment: impl Enrichment) {
        if self.slots.is_empty() {
            return;
        }

        let entries = additional_enrichment.into_entries();
        if entries.is_empty() {
            return;
        }

        self.push_entries(&Arc::from(entries));
    }

    /// Same as [`push`](Self::push), but marks every entry as targeted at
    /// `target`, so only that sink observes it. Mirrors the `with_target`
    /// mapping that `EnrichFutureExt::enrich_for` applies.
    pub(crate) fn push_for(&mut self, target: SinkId, additional_enrichment: impl Enrichment) {
        if self.slots.is_empty() {
            return;
        }

        let entries = additional_enrichment.into_entries();
        if entries.is_empty() {
            return;
        }

        self.push_entries(&entries.into_iter().map(|entry| entry.with_target(target)).collect());
    }

    /// Layers `entries` onto every captured chain as a single new node.
    fn push_entries(&mut self, entries: &Arc<[EnrichmentEntry]>) {
        // #[gamma::skip(cond.always_false, reason = "With no slots the following loop performs no work.")]
        if self.slots.is_empty() {
            return;
        }

        for (_, node) in &mut self.slots {
            *node = Some(Arc::new(EnrichmentNode {
                entries: Arc::clone(entries),
                parent: node.take(),
            }));
        }
    }
}

impl std::fmt::Debug for EnrichmentTransfer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct(type_name::<Self>()).finish_non_exhaustive()
    }
}

#[cfg_attr(coverage_nightly, coverage(off))]
#[cfg(test)]
mod coverage_tests {
    use super::*;

    #[test]
    fn reusable_node_is_cached_and_adopts_the_new_parent() {
        let slot = Slot::new();
        let entries = Arc::from(vec![EnrichmentEntry::unclassified("child", 2_i64)]);
        let mut cached = None;
        let previous = slot.push_reusable(&entries, &mut cached);
        assert!(previous.is_none());
        assert!(Arc::ptr_eq(cached.as_ref().unwrap(), &slot.current().unwrap()));
        drop(slot.replace(previous));
        assert!(cached.as_ref().unwrap().parent.is_none());
        let parent_guard = slot.push(Arc::from(vec![EnrichmentEntry::unclassified("parent", 1_i64)]));
        let parent = slot.current().unwrap();
        let previous = slot.push_reusable(&entries, &mut cached);
        assert!(Arc::ptr_eq(cached.as_ref().unwrap().parent.as_ref().unwrap(), &parent));
        assert!(Arc::ptr_eq(&slot.current().unwrap(), cached.as_ref().unwrap()));
        drop(slot.replace(previous));
        drop(parent_guard);
        assert!(slot.current().is_none());
    }

    #[test]
    fn pushed_guard_restores_every_slot_after_reusing_unique_nodes() {
        let first = Slot::new();
        let second = Slot::new();
        let entries = Arc::from(vec![EnrichmentEntry::unclassified("child", 2_i64)]);
        let mut state = PushState::new(entries, [first.clone(), second.clone()]);
        for _ in 0..2 {
            drop(state.apply());
            assert!(first.current().is_none());
            assert!(second.current().is_none());
            assert!(state.previous_heads.is_empty());
            assert!(state.slots.iter().all(|slot| slot.node.as_ref().unwrap().parent.is_none()));
        }
    }

    #[test]
    fn transfer_restores_the_overwritten_chain_head() {
        let slot = Slot::new();
        let captured_guard = slot.push(Arc::from(vec![EnrichmentEntry::unclassified("captured", 1_i64)]));
        let captured = slot.current().unwrap();
        let mut transfer = EnrichmentTransfer::default();
        transfer.add_slot(&slot);
        drop(captured_guard);
        let current_guard = slot.push(Arc::from(vec![EnrichmentEntry::unclassified("current", 2_i64)]));
        let current = slot.current().unwrap();
        let mut state = transfer.apply_state();
        let applied = transfer.apply(&mut state);
        assert!(Arc::ptr_eq(&slot.current().unwrap(), &captured));
        drop(applied);
        assert!(Arc::ptr_eq(&slot.current().unwrap(), &current));
        drop(current_guard);
        assert!(slot.current().is_none());
    }

    #[test]
    fn applying_a_transfer_lends_its_heads_and_gets_them_back() {
        let slot = Slot::new();
        let captured_guard = slot.push(Arc::from(vec![EnrichmentEntry::unclassified("captured", 1_i64)]));
        let mut transfer = EnrichmentTransfer::default();
        transfer.add_slot(&slot);
        drop(captured_guard);
        let captured = Arc::clone(transfer.slots[0].1.as_ref().unwrap());
        let references = Arc::strong_count(&captured);
        let mut state = transfer.apply_state();

        for _ in 0..2 {
            {
                let _applied = transfer.apply(&mut state);
                assert_eq!(
                    Arc::strong_count(&captured),
                    references,
                    "applying must move the head, not clone it"
                );
                assert!(Arc::ptr_eq(&slot.current().unwrap(), &captured));

                let nested = slot.push(Arc::from(vec![EnrichmentEntry::unclassified("nested", 2_i64)]));
                assert!(Arc::ptr_eq(slot.current().unwrap().parent.as_ref().unwrap(), &captured));
                drop(nested);
                assert!(Arc::ptr_eq(&slot.current().unwrap(), &captured));
            }

            assert!(slot.current().is_none());
            assert!(Arc::ptr_eq(transfer.slots[0].1.as_ref().unwrap(), &captured));
            assert_eq!(Arc::strong_count(&captured), references);
        }
    }

    #[test]
    fn empty_push_owns_no_slots_and_merged_duplicate_slots_restore_original_head() {
        let slot = Slot::new();
        let mut empty = PushState::new(Arc::from(Vec::new()), [slot.clone()]);
        assert!(empty.slots.is_empty());
        drop(empty.apply());
        assert!(slot.current().is_none());
        let first = slot.push(Arc::from(vec![EnrichmentEntry::unclassified("first", 1_i64)]));
        let second = slot.push(Arc::from(vec![EnrichmentEntry::unclassified("second", 2_i64)]));
        assert_eq!(slot.current().unwrap().entries[0].key().as_str(), "second");
        drop(Guard::merge([first, second]));
        assert!(slot.current().is_none());
    }

    struct TestEnrichment(&'static str);

    impl Enrichment for TestEnrichment {
        fn into_entries(self) -> Vec<EnrichmentEntry> {
            vec![EnrichmentEntry::unclassified(self.0, 1_i64)]
        }
    }

    struct EmptyEnrichment;

    impl Enrichment for EmptyEnrichment {
        fn into_entries(self) -> Vec<EnrichmentEntry> {
            Vec::new()
        }
    }

    struct UnreachableEnrichment;

    impl Enrichment for UnreachableEnrichment {
        fn into_entries(self) -> Vec<EnrichmentEntry> {
            panic!("an empty transfer must not materialize enrichment entries")
        }
    }

    /// Flattens a chain into its entries, innermost node first.
    fn chain_entries(head: &OptEnrichmentNode) -> Vec<EnrichmentEntry> {
        let mut entries = Vec::new();
        let mut cursor = head.as_ref();
        while let Some(node) = cursor {
            entries.extend(node.entries.iter().cloned());
            cursor = node.parent.as_ref();
        }
        entries
    }

    #[test]
    fn ptr_eq_identifies_shared_thread_local_storage() {
        // Slot identity is what lets a transfer address the same chain after a
        // `Sink::clone`, so a clone must compare equal and a fresh slot must not.
        let slot = Slot::new();

        assert!(slot.ptr_eq(&slot.clone()));
        assert!(!slot.ptr_eq(&Slot::new()));
    }

    #[test]
    fn guard_restores_the_previous_head_on_drop() {
        let slot = Slot::new();
        assert!(slot.current().is_none());

        {
            let _guard = slot.push(Arc::from(vec![EnrichmentEntry::unclassified("k", 1_i64)]));
            assert!(slot.current().is_some());
        }

        assert!(slot.current().is_none(), "dropping the guard must pop the pushed node");
    }

    #[test]
    fn empty_push_returns_noop_guard_without_touching_the_slot() {
        let slot = Slot::new();
        let empty_guard = slot.push(Arc::from(Vec::new()));
        assert!(slot.current().is_none());

        let real_guard = slot.push(Arc::from(vec![EnrichmentEntry::unclassified("k", 1_i64)]));
        let merged = Guard::merge([empty_guard, real_guard]);
        assert!(slot.current().is_some());

        drop(merged);
        assert!(slot.current().is_none());
    }

    #[test]
    fn push_state_reuses_nodes_without_retaining_the_parent() {
        let slot = Slot::new();
        let parent_guard = slot.push(Arc::from(vec![EnrichmentEntry::unclassified("parent", 1_i64)]));
        let mut state = PushState::new(Arc::from(vec![EnrichmentEntry::unclassified("pushed", 2_i64)]), [slot.clone()]);
        let node = Arc::as_ptr(state.slots[0].node.as_ref().unwrap());

        for _ in 0..2 {
            {
                let _guard = state.apply();
                assert_eq!(chain_entries(&slot.current())[0].key().as_str(), "pushed");
            }

            assert_eq!(chain_entries(&slot.current())[0].key().as_str(), "parent");
            assert_eq!(Arc::as_ptr(state.slots[0].node.as_ref().unwrap()), node);
            assert!(state.slots[0].node.as_ref().unwrap().parent.is_none());
        }

        drop(parent_guard);
    }

    #[test]
    fn push_state_restores_the_parent_during_unwind() {
        let slot = Slot::new();
        let parent_guard = slot.push(Arc::from(vec![EnrichmentEntry::unclassified("parent", 1_i64)]));
        let parent = slot.current().unwrap();
        let mut state = PushState::new(Arc::from(vec![EnrichmentEntry::unclassified("pushed", 2_i64)]), [slot.clone()]);

        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _guard = state.apply();
            panic!("exercise pushed guard unwind restoration");
        }));

        assert!(result.is_err());
        assert!(Arc::ptr_eq(slot.current().as_ref().unwrap(), &parent));
        drop(parent_guard);
    }

    #[test]
    fn push_state_evicts_a_node_captured_by_a_transfer() {
        let slot = Slot::new();
        let mut state = PushState::new(Arc::from(vec![EnrichmentEntry::unclassified("pushed", 1_i64)]), [slot.clone()]);

        let captured = {
            let _guard = state.apply();
            slot.current().unwrap()
        };
        assert!(state.slots[0].node.is_none());

        {
            let _guard = state.apply();
            assert!(!Arc::ptr_eq(slot.current().as_ref().unwrap(), &captured));
        }
        assert_eq!(chain_entries(&Some(captured))[0].key().as_str(), "pushed");
    }

    #[test]
    fn push_reusable_replaces_a_shared_cached_node() {
        let slot = Slot::new();
        let entries = Arc::from(vec![EnrichmentEntry::unclassified("pushed", 1_i64)]);
        let shared = Arc::new(EnrichmentNode {
            entries: Arc::clone(&entries),
            parent: None,
        });
        let mut cached = Some(Arc::clone(&shared));

        let previous = slot.push_reusable(&entries, &mut cached);

        assert!(previous.is_none());
        assert!(!Arc::ptr_eq(slot.current().as_ref().unwrap(), &shared));
        assert!(!Arc::ptr_eq(cached.as_ref().unwrap(), &shared));
        drop(slot.replace(previous));
    }

    #[test]
    fn transfer_captures_a_slot_and_layers_further_enrichment_onto_it() {
        let slot = Slot::new();
        let mut transfer = EnrichmentTransfer::default();
        transfer.add_slot(&slot);

        transfer.push(TestEnrichment("global"));
        transfer.push_for(SinkId::new("target"), TestEnrichment("targeted"));

        let mut state = transfer.apply_state();
        let guard = transfer.apply(&mut state);
        let entries = chain_entries(&slot.current());

        assert_eq!(entries.len(), 2, "both pushes must reach the captured slot");
        assert!(
            entries.iter().any(|entry| entry.target().is_none()),
            "`push` must add an untargeted entry"
        );
        assert!(
            entries.iter().any(|entry| entry.target() == Some(SinkId::new("target"))),
            "`push_for` must mark its entry as targeted"
        );

        drop(guard);
        assert!(slot.current().is_none());
    }

    static_assertions::assert_impl_all!(Slot: thread_aware::ThreadAware);

    #[test]
    fn relocation_preserves_thread_local_storage_identity() {
        let slot = Slot::new();
        let mut relocated = slot.clone();
        let destination = thread_aware::ThreadBuilder::default().build(std::thread::current().id());

        relocated.relocate(None, &destination);

        assert!(slot.ptr_eq(&relocated));
    }

    #[test]
    fn transfer_ignores_empty_enrichment_layers() {
        let slot = Slot::new();
        let mut transfer = EnrichmentTransfer::default();
        transfer.add_slot(&slot);

        transfer.push(EmptyEnrichment);
        transfer.push_for(SinkId::new("target"), EmptyEnrichment);

        let mut state = transfer.apply_state();
        let guard = transfer.apply(&mut state);
        assert!(slot.current().is_none());

        drop(guard);
        assert!(slot.current().is_none());
    }

    #[test]
    fn applied_guard_restores_spilled_slot_storage() {
        const SLOT_COUNT: usize = INLINE_SLOT_CAPACITY + 1;

        let slots: [_; SLOT_COUNT] = std::array::from_fn(|_| Slot::new());
        let captured_guards: Vec<_> = slots
            .iter()
            .enumerate()
            .map(|(index, slot)| {
                slot.push(Arc::from(vec![EnrichmentEntry::unclassified(
                    "captured",
                    i64::try_from(index).unwrap(),
                )]))
            })
            .collect();
        let mut transfer = EnrichmentTransfer::default();
        for slot in &slots {
            transfer.add_slot(slot);
        }
        drop(captured_guards);

        let previous_guards: Vec<_> = slots
            .iter()
            .enumerate()
            .map(|(index, slot)| {
                slot.push(Arc::from(vec![EnrichmentEntry::unclassified(
                    "previous",
                    i64::try_from(index).unwrap(),
                )]))
            })
            .collect();

        let mut state = transfer.apply_state();
        let capacity = state.previous_heads.capacity();
        for _ in 0..2 {
            {
                let _guard = transfer.apply(&mut state);
                for slot in &slots {
                    assert_eq!(chain_entries(&slot.current())[0].key().as_str(), "captured");
                }
            }
            assert!(state.previous_heads.is_empty());
            assert_eq!(state.previous_heads.capacity(), capacity);
            for slot in &slots {
                assert_eq!(chain_entries(&slot.current())[0].key().as_str(), "previous");
            }
        }

        for slot in &slots {
            assert_eq!(chain_entries(&slot.current())[0].key().as_str(), "previous");
        }
        drop(previous_guards);
        for slot in &slots {
            assert!(slot.current().is_none());
        }
    }

    #[test]
    fn empty_transfer_does_not_materialize_enrichment() {
        let mut transfer = EnrichmentTransfer::default();

        transfer.push(UnreachableEnrichment);
        transfer.push_for(SinkId::new("target"), UnreachableEnrichment);
    }

    #[test]
    fn push_entries_ignores_an_empty_transfer() {
        let mut transfer = EnrichmentTransfer::default();
        let entries = Arc::from(vec![EnrichmentEntry::unclassified("ignored", 1_i64)]);

        transfer.push_entries(&entries);

        assert!(transfer.slots.is_empty());
    }

    #[test]
    fn indices_reuse_the_smallest_free_index_with_a_new_sequence_number() {
        let mut indices = Indices::new();
        let first = indices.take();
        let second = indices.take();
        let third = indices.take();
        indices.give(third.0);
        indices.give(first.0);

        assert_eq!([first, second, third], [(0, 1), (1, 2), (2, 3)]);
        assert_eq!(indices.take(), (0, 4));
        assert_eq!(indices.take(), (2, 5));
        assert_eq!(indices.take(), (3, 6));
    }

    #[test]
    fn claiming_an_entry_keeps_the_heads_at_higher_indices() {
        // A new thread starts without heads.
        std::thread::spawn(|| {
            let first = Slot::new();
            let second = Slot::new();
            let (low, high) = if first.0.index < second.0.index {
                (first, second)
            } else {
                (second, first)
            };
            let entries = || Arc::from(vec![EnrichmentEntry::unclassified("k", 1_i64)]);

            let high_guard = high.push(entries());
            let low_guard = low.push(entries());

            assert!(high.current().is_some());
            assert!(low.current().is_some());
            drop(low_guard);
            drop(high_guard);
        })
        .join()
        .unwrap();
    }

    #[test]
    fn a_slot_ignores_the_head_that_an_earlier_slot_with_its_index_left() {
        // A new thread starts without heads.
        std::thread::spawn(|| {
            let slot = Slot::new();
            let earlier = Some(Arc::new(EnrichmentNode {
                entries: Arc::from(vec![EnrichmentEntry::unclassified("earlier", 1_i64)]),
                parent: None,
            }));
            HEADS.with(|heads| {
                let mut heads = heads.borrow_mut();
                heads.resize_with(slot.0.index + 1, || (0, None));
                heads[slot.0.index] = (slot.0.sequence + 1, earlier.clone());
            });

            assert!(slot.current().is_none());
            let guard = slot.push(Arc::from(vec![EnrichmentEntry::unclassified("own", 2_i64)]));
            assert!(slot.current().unwrap().parent.is_none());
            drop(guard);
            assert!(slot.current().is_none());
            assert_eq!(Arc::strong_count(earlier.as_ref().unwrap()), 1, "the earlier head must drop");
        })
        .join()
        .unwrap();
    }

    #[test]
    fn debug_impls() {
        let slot = Slot::new();
        assert!(format!("{slot:?}").contains("Slot"));

        let guard = slot.push(Arc::from(vec![EnrichmentEntry::unclassified("k", 1_i64)]));
        assert!(format!("{guard:?}").contains("Guard"));
        drop(guard);

        let mut transfer = EnrichmentTransfer::default();
        transfer.add_slot(&slot);
        assert!(format!("{transfer:?}").contains("EnrichmentTransfer"));

        let mut state = transfer.apply_state();
        assert!(format!("{state:?}").contains("ApplyState"));
        let applied_guard = transfer.apply(&mut state);
        assert!(format!("{applied_guard:?}").contains("AppliedGuard"));
    }
}
