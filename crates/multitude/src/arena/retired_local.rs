// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Intrusive singly-linked list of retired `Chunk` or `LocalChunk` values.
//!
//! An arena retains rotated chunks while arena-lifetime allocations still
//! borrow their storage. Each list entry owns the retiring [`ChunkMutator`]'s
//! strong reference; escaped smart pointers may own additional references.
//!
//! The list uses the selected chunk type's `next` operations for intrusive
//! linkage. Arena refill paths push entries, while reset, drop, and oversized
//! vector growth drain or splice them.
//!
//! Clearing the list releases its strong references one at a time. Reentrant
//! pushes performed by teardown callbacks join the new head and remain visible
//! to the drain.

use core::cell::Cell;
use core::marker::PhantomData;
use core::ptr::NonNull;

use allocator_api2::alloc::Allocator;

use crate::internal::chunk::Chunk;
use crate::internal::chunk_mutator::ChunkMutator;
use crate::internal::chunk_ops::{ChunkLink, ChunkOps};

/// A LIFO list owned by one arena, for either chunk family.
///
/// Each entry retains the retiring mutator's strong reference and uses the
/// selected [`ChunkOps`] implementation for linkage and release. A separate
/// list belongs to each arena instance; “Local” describes retention by the
/// owning arena borrow rather than the selected chunk family.
pub(crate) struct RetiredLocalChunks<A: Allocator + Clone, C: ?Sized + ChunkOps<A> = Chunk<A>> {
    head: Cell<ChunkLink<C>>,
    /// The selected chunk type is only referenced through raw pointers. This
    /// marker propagates its `ChunkMutator` auto-traits to the list.
    _marker: PhantomData<(A, ChunkMutator<A, C>)>,
}

#[expect(
    clippy::non_send_fields_in_send_ty,
    reason = "ChunkLink<Chunk<A>> holds raw pointers to thread-safe Chunk<A> nodes owned exclusively by this arena"
)]
// SAFETY: this is the atomic `Chunk<A>` specialization. When
// `ChunkMutator<A>` is `Send`, so is this list — every node
// logically holds the same `+1` a mutator does and is single-owner; moving
// the arena between threads moves every node with it. `!Sync` is inherited
// from `Cell`, matching the bound `Arena` needs.
unsafe impl<A: Allocator + Clone + Send + Sync> Send for RetiredLocalChunks<A> {}

impl<A: Allocator + Clone, C: ?Sized + ChunkOps<A>> RetiredLocalChunks<A, C> {
    pub(crate) const fn new() -> Self {
        Self {
            head: Cell::new(ChunkLink::null()),
            _marker: PhantomData,
        }
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.head.get().is_null()
    }

    /// Retire `mutator`'s chunk by linking its header onto the list head.
    /// Empty mutators are a no-op (nothing to retire).
    ///
    /// The mutator's `+1` becomes the list's; its `Drop` is bypassed (via
    /// [`ChunkMutator::forget_into_chunk`]) so the chunk stays pinned for the
    /// owning arena's borrow (its arena-lifetime handles already run their
    /// destructors).
    pub(crate) fn push(&self, mutator: ChunkMutator<A, C>) {
        let Some(chunk) = mutator.forget_into_chunk() else {
            return;
        };
        // SAFETY: we just took ownership of the +1 on `chunk`, so it is live
        // and the owning thread has exclusive access to its `next` link.
        unsafe {
            let prev_head = self.head.replace(ChunkLink::from_chunk(chunk));
            C::set_next(chunk, prev_head);
        }
    }

    /// Unlinks every retired chunk and releases the list's strong reference.
    ///
    /// Other owners can keep a chunk alive. The final release may recycle the
    /// chunk through its provider or destroy it. Each node's remaining tail is
    /// installed as the list head before release so an unwind cannot make
    /// remaining nodes unreachable. Teardown callbacks can push reentrant
    /// entries onto that head.
    pub(crate) fn clear(&self) {
        let mut guard = RetiredLocalDrainGuard { list: self, armed: true };
        self.drain();
        // #[gamma::skip(stmt.delete_assign, reason = "drain leaves the list empty, so the guard's repeated drain cannot affect observable state")]
        // #[gamma::skip(literal.bool_flip, reason = "drain leaves the list empty, so the guard's repeated drain cannot affect observable state")]
        guard.armed = false;
    }

    /// Drains retired chunks while each next link remains reachable on panic.
    fn drain(&self) {
        while !self.head.get().is_null() {
            let current = self.head.get();
            if
            // #[gamma::skip(cond.always_false, tag = "timeout", reason = "November 4 campaign: this mutation exceeded the test timeout")]
            current.is_null() {
                return;
            }
            // SAFETY: the list owns this live node and has exclusive access
            // to its link. Reentrant teardown callbacks can push only through
            // the separate list head, and the retained reference prevents
            // provider-cache reuse until the link is cleared.
            unsafe {
                let fat = C::header_to_fat(current.as_ptr());
                let chunk = NonNull::new_unchecked(fat);
                let next = C::next(chunk);
                C::set_next(chunk, ChunkLink::null());
                self.head.set(next);
                Self::release_retired_chunk(chunk);
            }
        }
    }

    /// Release the list's `+1` on a chunk that has been unlinked.
    ///
    /// # Safety
    ///
    /// Caller must have just removed `chunk` from this list and must not
    /// retain any further references to it.
    unsafe fn release_retired_chunk(chunk: NonNull<C>) {
        // SAFETY: caller hands over the list's `+1`. Release the `+1`; if it
        // was the last reference, route through teardown to recycle.
        unsafe {
            if C::dec_ref(chunk) {
                C::teardown_and_release(chunk);
            }
        }
    }
}

/// Resumes retired-chunk cleanup if the main drain unwinds from a node drop.
struct RetiredLocalDrainGuard<'a, A: Allocator + Clone, C: ?Sized + ChunkOps<A>> {
    /// List whose nodes remain linked when cleanup unwinds.
    list: &'a RetiredLocalChunks<A, C>,
    /// Whether this guard must resume the interrupted drain.
    armed: bool,
}

impl<A: Allocator + Clone, C: ?Sized + ChunkOps<A>> Drop for RetiredLocalDrainGuard<'_, A, C> {
    fn drop(&mut self) {
        // #[gamma::skip(cond.always_true, reason = "a normally disarmed guard has an empty list, so draining it is observationally equivalent")]
        if self.armed {
            self.list.drain();
        }
    }
}

impl<A: Allocator + Clone, C: ?Sized + ChunkOps<A>> Drop for RetiredLocalChunks<A, C> {
    fn drop(&mut self) {
        self.clear();
    }
}

#[cfg(test)]
mod tests {
    use core::alloc::Layout;
    use std::panic::{AssertUnwindSafe, catch_unwind};
    use std::sync::Arc as StdArc;
    use std::sync::atomic::{AtomicBool, AtomicIsize, Ordering};

    use allocator_api2::alloc::{AllocError, Global};

    use super::*;
    use crate::internal::chunk_provider::{ChunkProvider, ChunkProviderConfig};
    use crate::internal::local_chunk::LocalChunk;
    use crate::internal::local_chunk_provider::LocalChunkProvider;

    /// Allocator wrapper that panics once after forwarding deallocation.
    #[derive(Clone)]
    struct PanicOnceDeallocator {
        panic_next: StdArc<AtomicBool>,
        live_allocations: StdArc<AtomicIsize>,
    }

    impl PanicOnceDeallocator {
        /// Creates a wrapper whose first successful deallocation panics.
        fn new() -> Self {
            Self {
                panic_next: StdArc::new(AtomicBool::new(true)),
                live_allocations: StdArc::new(AtomicIsize::new(0)),
            }
        }
    }

    // SAFETY: Every operation forwards to Global exactly once. The intentional
    // panic occurs only after deallocation has completed.
    unsafe impl Allocator for PanicOnceDeallocator {
        fn allocate(&self, layout: Layout) -> Result<NonNull<[u8]>, AllocError> {
            let pointer = Global.allocate(layout)?;
            self.live_allocations.fetch_add(1, Ordering::Relaxed);
            Ok(pointer)
        }

        unsafe fn deallocate(&self, ptr: NonNull<u8>, layout: Layout) {
            // SAFETY: The caller provides the allocation contract to this
            // implementation, which forwards it unchanged.
            unsafe { Global.deallocate(ptr, layout) };
            self.live_allocations.fetch_sub(1, Ordering::Relaxed);
            assert!(!self.panic_next.swap(false, Ordering::Relaxed), "planned deallocation panic");
        }
    }

    #[test]
    fn clearing_retired_chunks_unlinks_nodes_still_owned_by_escaped_handles() {
        let provider = ChunkProvider::new(Global, ChunkProviderConfig::default());
        let first = provider.acquire_oversized(64).unwrap();
        let second = provider.acquire_oversized(64).unwrap();
        let retired = RetiredLocalChunks::new();
        for chunk in [first, second] {
            // SAFETY: Each fresh chunk is live and exclusively owned.
            unsafe { chunk.as_ref() }.inc_ref();
            // SAFETY: The original reference moves into the list; the extra
            // reference models an escaped handle retained by this test.
            retired.push(unsafe { ChunkMutator::from_owned(chunk) });
        }
        // SAFETY: Both linked chunks remain live with list and escaped references.
        assert_eq!(unsafe { Chunk::next(second) }, first.cast::<u8>().as_ptr());
        retired.clear();
        assert!(retired.is_empty());
        for chunk in [first, second] {
            // SAFETY: The escaped reference keeps this unlinked chunk alive.
            assert!(unsafe { Chunk::next(chunk) }.is_null());
            // SAFETY: The test owns this chunk's only remaining reference.
            assert!(unsafe { Chunk::dec_ref(chunk) });
            // SAFETY: This test exclusively owns the now-zero-count chunk.
            unsafe { Chunk::teardown_and_release(chunk) };
        }
    }

    /// Pushing a chunkless (empty) mutator is a no-op: `forget_into_chunk`
    /// yields `None`, so `push` early-returns without retaining anything.
    #[test]
    fn push_chunkless_mutator_is_noop() {
        let retired = RetiredLocalChunks::<Global>::new();
        retired.push(ChunkMutator::<Global>::empty());
        // Nothing was retained; the list drops cleanly.
    }

    #[test]
    fn clear_resumes_drain_when_release_panics() {
        let allocator = PanicOnceDeallocator::new();
        let live_allocations = StdArc::clone(&allocator.live_allocations);
        let provider = ChunkProvider::new(allocator, ChunkProviderConfig::default());
        let retired = RetiredLocalChunks::new();

        for _ in 0..3 {
            let chunk = provider.acquire_oversized(64).unwrap();
            // SAFETY: `acquire_oversized` returns a live chunk with one
            // reference, which this mutator transfers to the list.
            retired.push(unsafe { ChunkMutator::from_owned(chunk) });
        }

        let result = catch_unwind(AssertUnwindSafe(|| retired.clear()));
        assert!(result.is_err());
        assert!(retired.is_empty());
        assert_eq!(live_allocations.load(Ordering::Relaxed), 0);
    }

    #[test]
    fn clear_local_chunks_preserves_tail_when_release_panics() {
        let allocator = PanicOnceDeallocator::new();
        let live_allocations = StdArc::clone(&allocator.live_allocations);
        let provider = LocalChunkProvider::new(allocator, ChunkProviderConfig::default());
        let retired = RetiredLocalChunks::<_, LocalChunk<_>>::new();

        for _ in 0..3 {
            let chunk = provider.acquire_oversized(64).unwrap();
            // SAFETY: the one-shot chunk is live and its acquired reference
            // transfers to the retired list through the mutator.
            retired.push(unsafe { ChunkMutator::from_owned(chunk) });
        }

        let result = catch_unwind(AssertUnwindSafe(|| retired.clear()));
        assert!(result.is_err());
        assert!(retired.is_empty());
        assert_eq!(live_allocations.load(Ordering::Relaxed), 0);
    }
}
