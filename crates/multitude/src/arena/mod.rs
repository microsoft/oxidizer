// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

#![expect(clippy::inline_always, reason = "hot bump-allocator helpers must inline into their callers")]

//! Multithreaded counterpart to [`local_arena`](crate::local_arena).
//!
//! Keep both arena families aligned with the parity checklist in
//! `docs/IMPLEMENTATION.md`.

use alloc::sync::Arc as StdArc;
use core::any::type_name;
use core::cell::Cell;
use core::fmt;
use core::panic::{RefUnwindSafe, UnwindSafe};
use core::ptr::NonNull;

use allocator_api2::alloc::{Allocator, Global};
use retired_local::RetiredLocalChunks;

#[cfg(any(test, feature = "stats"))]
use crate::ArenaStats;
use crate::arena_builder::MIN_MAX_NORMAL_ALLOC;
#[cfg(any(test, feature = "bytemuck"))]
use crate::bytemuck::BytemuckView;
use crate::internal::chunk::{Chunk, max_bump_extent};
use crate::internal::chunk_mutator::ChunkMutator;
use crate::internal::chunk_provider::{ChunkProvider, ChunkProviderConfig};
use crate::internal::chunk_ref::ChunkRef;
use crate::internal::constants::{CHUNK_ALIGN, MAX_NORMAL_ALLOC, SizeClass};
use crate::internal::current_chunk::CurrentChunk;
#[cfg(any(test, feature = "zerocopy"))]
use crate::zerocopy::ZerocopyView;
use crate::{AllocError, ArenaBuilder};

/// Surplus of chunk strong refs the arena pre-credits to the
/// chunk's atomic `ref_count` at install time. The arena tracks
/// per-allocation handouts in a non-atomic local counter
/// (`local_shared_count`) and reconciles the surplus with a single
/// `fetch_sub(LARGE_SHARED_REF_SURPLUS - local_shared_count)` when
/// the chunk is retired (refill / reset / arena drop).
///
/// While the chunk is current, the atomic refcount stays
/// `>= 1 + LARGE_SHARED_REF_SURPLUS - drops_observed`. Concurrent
/// `Arc::drop` on other threads can only ever subtract; with this
/// surplus picked at 2^30 the refcount cannot underflow below the
/// per-chunk u16-capped allocation count, and concurrent
/// `Arc::clone` cannot overflow either (u32 leaves ~2^30 headroom).
///
/// Net cost of the per-allocation atomic disappears entirely; in
/// exchange we pay one extra atomic op per chunk install and one per
/// chunk retire.
const LARGE_SHARED_REF_SURPLUS: u32 = 1 << 30;

/// A flexible bump allocator.
///
/// Allocates large chunks of memory from an underlying allocator and parcels them out
/// efficiently in response to allocation requests.
///
/// # Configuration
///
/// [`Arena::new`] uses sensible defaults: the [`Global`] allocator,
/// no upfront preallocation, no byte budget, and a 16 KiB
/// oversized-allocation cutover (requests larger than that bypass
/// the normal chunk pool and get their own one-shot chunk sized
/// exactly to fit the request).
///
/// For non-default configuration — preallocated chunk capacity,
/// a custom backing allocator, an outstanding-bytes budget, or a
/// different oversized-allocation cutover — use [`Arena::builder`].
///
/// # Example
///
/// ```
/// use multitude::Arena;
///
/// let arena = Arena::new();
/// let x = arena.alloc(42_u32);
/// assert_eq!(*x, 42);
/// ```
pub struct Arena<A: Allocator + Clone = Global> {
    /// Currently-installed chunk. Construction leaves it empty, and normal
    /// allocation installs a chunk on demand. Reset may rewind an exclusively
    /// owned chunk or leave the slot empty.
    /// [`CurrentChunk`] encapsulates the `UnsafeCell` access patterns so
    /// the hot path is a plain `self.current.borrow()`.
    ///
    /// A single chunk backs every allocation style. Arena-lifetime
    /// allocations (the [`Alloc`](crate::Alloc) handles) run their value
    /// destructors when dropped unless the caller forgets the handle. Each
    /// `Box` or shared `Arc`/`Rc` owner family holds one chunk reference and
    /// drops its value when its final owner goes away. The two
    /// allocation styles coexist in the same chunk.
    current: CurrentChunk<A>,

    /// Non-atomic count of strong references the arena has handed out from
    /// `current`'s chunk for smart pointers since installing it. The chunk's
    /// atomic `ref_count` is pre-credited with `LARGE_SHARED_REF_SURPLUS` at
    /// install so each handout just bumps this counter — no atomic op in the
    /// per-allocation hot path. At retire (refill / reset / arena drop) the
    /// surplus is reconciled with a single
    /// `fetch_sub(LARGE_SHARED_REF_SURPLUS - local_shared_count)`, leaving the
    /// chunk's atomic count equal to the number of escaped handles. Simple
    /// references do not touch it. Stays at `0` whenever `current` holds an
    /// empty mutator.
    local_shared_count: Cell<u32>,

    /// Chunks rotated out of `current` that handed out an arena-lifetime
    /// [`Alloc`](crate::Alloc) handle (whose `&mut T` borrow has no independent
    /// refcount). Each retained chunk holds a `+1`, keeping it alive until the
    /// arena is reset or dropped. Chunks that hosted only smart pointers are
    /// released immediately on rotation instead (early reclamation), since
    /// their handles keep them alive independently.
    retired_local: RetiredLocalChunks<A>,

    /// Whether the current chunk has handed out at least one arena-lifetime
    /// [`Alloc`](crate::Alloc) handle (a value / `[T]` / `str` reference or a
    /// growable-collection buffer). Such references have no independent
    /// refcount, so a chunk that served any of them must be pinned on
    /// `retired_local` when rotated out (it cannot reclaim until reset). Reset
    /// to `false` whenever a fresh chunk is installed.
    ///
    /// Because the flag is cleared on reset as well as on refill, it doubles as
    /// a "the current chunk has served a local allocation in this generation"
    /// signal, which [`Arena::stats`] uses (together with `local_shared_count`)
    /// to tell a freshly rewound chunk from one with live slack.
    current_has_reference: Cell<bool>,

    /// Geometric-growth chunk-class hint for the next refill: each successful
    /// refill bumps this toward the largest cacheable class so subsequent
    /// chunks are at least as big as the previous one. Prevents the
    /// pathological "always class 0" allocation pattern that happens when
    /// small `T` types ask for tiny `worst_case_payload` sizes.
    next_class: Cell<SizeClass>,

    provider: StdArc<ChunkProvider<A>>,

    /// Running count of buffer relocations (growable collections moved to
    /// a fresh, larger buffer because they could not grow in place).
    #[cfg(any(test, feature = "stats"))]
    relocations: Cell<u64>,

    /// Buffer relocations in the current reset generation.
    #[cfg(any(test, feature = "stats"))]
    relocations_since_reset: Cell<u64>,

    /// Number of completed bulk resets.
    #[cfg(any(test, feature = "stats"))]
    resets: Cell<u64>,
}

// Fields make `Arena` sendable when `A: Send + Sync`, but `CurrentChunk` and
// `RefCell` keep it `!Sync`.

// Arena state transitions leave the arena usable when they unwind. The
// allocator is shared with escaped handles, so it must itself be safe through
// shared references.
impl<A: Allocator + Clone + RefUnwindSafe> RefUnwindSafe for Arena<A> {}
impl<A: Allocator + Clone + RefUnwindSafe> UnwindSafe for Arena<A> {}

impl Arena<Global> {
    /// Create an empty [`Global`]-backed arena with default configuration.
    ///
    /// No chunk is allocated up front: the first allocation lazily
    /// pulls in a chunk on the slow path.
    ///
    /// For non-default configuration, use [`Self::builder`].
    ///
    /// # Example
    ///
    /// ```
    /// let arena = multitude::Arena::new();
    /// let x = arena.alloc(42_u32);
    /// assert_eq!(*x, 42);
    /// ```
    #[must_use]
    #[inline]
    pub fn new() -> Self {
        Self::new_in(Global)
    }

    /// Fallible variant of [`Self::new`].
    ///
    /// Construction is lazy and does not request backing storage. To receive
    /// an allocation error during construction, use a capacity-configured
    /// builder and [`ArenaBuilder::try_build`].
    ///
    /// # Errors
    ///
    /// Propagates any error reported during construction.
    ///
    /// # Example
    ///
    /// ```
    /// fn example() -> Result<(), multitude::AllocError> {
    ///     let arena = multitude::Arena::try_new()?;
    ///     assert_eq!(*arena.try_alloc(1)?, 1);
    ///     Ok(())
    /// }
    /// example().unwrap();
    /// ```
    #[inline]
    pub fn try_new() -> Result<Self, AllocError> {
        Self::try_new_in(Global)
    }

    /// Create a [`Global`]-backed [`ArenaBuilder`](crate::ArenaBuilder).
    ///
    /// # Example
    ///
    /// ```
    /// let arena = multitude::Arena::builder().with_capacity(4096).build();
    /// assert_eq!(*arena.alloc(3), 3);
    /// ```
    #[must_use]
    #[inline]
    pub fn builder() -> ArenaBuilder<Global> {
        ArenaBuilder::new()
    }
}

impl Default for Arena<Global> {
    #[inline]
    fn default() -> Self {
        Self::new()
    }
}

impl<A: Allocator + Clone> Arena<A> {
    /// Create an [`ArenaBuilder`](crate::ArenaBuilder) backed by `allocator`.
    ///
    /// # Example
    ///
    /// ```
    /// use allocator_api2::alloc::Global;
    /// let arena = multitude::Arena::builder_in(Global).build();
    /// assert_eq!(*arena.alloc(4), 4);
    /// ```
    #[must_use]
    #[inline]
    pub fn builder_in(allocator: A) -> ArenaBuilder<A> {
        ArenaBuilder::new_in(allocator)
    }

    /// Create an empty arena backed by `allocator` with default configuration.
    ///
    /// Construction does not request backing storage; the first normal
    /// allocation acquires a chunk. To request up-front storage with reported
    /// allocation failures, configure [`Self::builder_in`] with
    /// [`ArenaBuilder::with_capacity`] and call [`ArenaBuilder::try_build`].
    ///
    /// # Example
    ///
    /// ```
    /// use allocator_api2::alloc::Global;
    /// let arena = multitude::Arena::new_in(Global);
    /// assert_eq!(*arena.alloc(5), 5);
    /// ```
    #[must_use]
    #[inline]
    pub fn new_in(allocator: A) -> Self
    where
        A: 'static,
    {
        expect_alloc(Self::try_from_config(allocator, MAX_NORMAL_ALLOC, None))
    }

    /// Fallible variant of [`Self::new_in`].
    ///
    /// Construction is lazy and does not request backing storage. Use
    /// [`Self::builder_in`] with a nonzero capacity when the first backing
    /// allocation must be reported by construction.
    ///
    /// # Errors
    ///
    /// Propagates any error reported during construction.
    ///
    /// # Example
    ///
    /// ```
    /// use allocator_api2::alloc::Global;
    /// fn example() -> Result<(), multitude::AllocError> {
    ///     let arena = multitude::Arena::try_new_in(Global)?;
    ///     assert_eq!(*arena.try_alloc(6)?, 6);
    ///     Ok(())
    /// }
    /// example().unwrap();
    /// ```
    #[inline]
    pub fn try_new_in(allocator: A) -> Result<Self, AllocError>
    where
        A: 'static,
    {
        Self::try_from_config(allocator, MAX_NORMAL_ALLOC, None)
    }

    /// Internal builder entry point: assemble an `Arena` from a fully
    /// resolved configuration. Construction is lazy: the current mutator
    /// starts empty and the first allocation pulls a real chunk via
    /// [`Self::refill`].
    #[expect(
        clippy::unnecessary_wraps,
        reason = "Result return is part of try_from_config's contract; callers propagate the error"
    )]
    pub(crate) fn try_from_config(allocator: A, max_normal_alloc: usize, byte_budget: Option<usize>) -> Result<Self, AllocError> {
        let upper = max_bump_extent::<A>();
        assert!(
            (MIN_MAX_NORMAL_ALLOC..=upper).contains(&max_normal_alloc),
            "max_normal_alloc must be in [{MIN_MAX_NORMAL_ALLOC}, {upper}], got {max_normal_alloc}",
        );
        let config = ChunkProviderConfig::new(byte_budget.unwrap_or(usize::MAX), max_normal_alloc);
        let provider = ChunkProvider::new(allocator, config);
        Ok(Self {
            current: CurrentChunk::new(ChunkMutator::<A>::empty()),
            local_shared_count: Cell::new(0),
            retired_local: RetiredLocalChunks::new(),
            current_has_reference: Cell::new(false),
            next_class: Cell::new(SizeClass::ZERO),
            provider,
            #[cfg(any(test, feature = "stats"))]
            relocations: Cell::new(0),
            #[cfg(any(test, feature = "stats"))]
            relocations_since_reset: Cell::new(0),
            #[cfg(any(test, feature = "stats"))]
            resets: Cell::new(0),
        })
    }

    /// Pre-warm the chunk cache with one chunk in the given size class.
    /// Used by `ArenaBuilder::with_capacity`. Also raises `next_class` so
    /// the first refill consumes the cached chunk.
    pub(crate) fn preallocate_one(&self, class: SizeClass) -> Result<(), AllocError> {
        self.provider.preallocate(class)?;
        // #[gamma::skip(relational.gt_to_ge, reason = "At equality this only writes the same SizeClass back to its Cell")]
        if class > self.next_class.get() {
            self.next_class.set(class);
        }
        Ok(())
    }

    /// Borrow the backing allocator.
    ///
    /// # Example
    ///
    /// ```
    /// use allocator_api2::alloc::Global;
    /// let arena = multitude::Arena::new();
    /// let _: &Global = arena.allocator();
    /// ```
    #[must_use]
    #[inline]
    pub fn allocator(&self) -> &A {
        self.provider.allocator()
    }

    /// Snapshot of the arena's lifetime, live, and current-generation
    /// statistics.
    ///
    /// # Example
    ///
    /// ```
    /// # #[cfg(feature = "stats")]
    /// # {
    /// let arena = multitude::Arena::new();
    /// let _value = arena.alloc(1_u8);
    /// assert!(arena.stats().normal_chunks_allocated >= 1);
    /// # }
    /// ```
    #[cfg(any(test, feature = "stats"))]
    #[cfg_attr(docsrs, doc(cfg(feature = "stats")))]
    #[must_use]
    #[inline]
    pub fn stats(&self) -> ArenaStats {
        let chunks = self.provider.chunk_alloc_stats();
        let generation = self.provider.generation_stats();
        // `wasted_tail_bytes` is a live gauge over chunks that are
        // currently *not* accepting allocations (retired, or held by
        // outstanding handles). Fold in the currently-active chunk's free
        // tail so the reported value also reflects the slack that would
        // become wasted if the next alloc forced a refill right now.
        //
        // A retained-but-rewound chunk has no live slack yet: `reset` leaves
        // the chunk installed, so gate on generation activity to keep the
        // gauge at zero across a reset.
        let current_is_active = self.current_has_reference.get() || self.local_shared_count.get() != 0;
        let current_free = if current_is_active {
            u64::from(self.current.borrow().wasted_tail_for_stats())
        } else {
            0
        };
        ArenaStats {
            total_bytes_allocated: self.provider.bytes_allocated(),
            peak_bytes_allocated: self.provider.peak_bytes_allocated(),
            cached_chunks: self.provider.cached_chunks(),
            cached_bytes: self.provider.cached_bytes(),
            normal_chunks_reused: self.provider.normal_chunks_reused(),
            resets: self.resets.get(),
            wasted_tail_bytes: self.provider.wasted_tail_bytes() + current_free,
            normal_chunks_allocated: chunks.normal(),
            oversized_chunks_allocated: chunks.oversized(),
            relocations: self.relocations.get(),
            normal_chunks_allocated_since_reset: generation.normal_allocated(),
            oversized_chunks_allocated_since_reset: generation.oversized_allocated(),
            backing_bytes_allocated_since_reset: generation.backing_bytes_allocated(),
            normal_chunks_reused_since_reset: generation.normal_reused(),
            relocations_since_reset: self.relocations_since_reset.get(),
            ..ArenaStats::default()
        }
    }

    /// Record a buffer relocation (a growable collection moved to a fresh
    /// allocation because it could not grow in place).
    #[cfg(any(test, feature = "stats"))]
    #[inline(always)]
    pub(crate) fn record_relocation(&self) {
        self.relocations.set(self.relocations.get() + 1);
        self.relocations_since_reset.set(self.relocations_since_reset.get() + 1);
    }

    /// Reset the arena for a new allocation phase.
    ///
    /// Reset releases the arena's references to retired chunks. It rewinds a
    /// solely owned current chunk and detaches a current chunk that another
    /// owner still holds. A final release can make a chunk eligible for the
    /// cache, but other owners can keep its storage alive.
    ///
    /// An [`Alloc`](crate::Alloc) runs its value's destructor when dropped.
    /// Forgetting that handle skips the destructor. Reset does not inspect
    /// values or run their destructors; it only changes chunk ownership and
    /// cursors.
    ///
    /// # Example
    ///
    /// ```
    /// let mut arena = multitude::Arena::new();
    /// {
    ///     let value = arena.alloc(7);
    ///     assert_eq!(*value, 7);
    /// }
    /// arena.reset();
    /// assert_eq!(*arena.alloc(8), 8);
    /// ```
    pub fn reset(&mut self) {
        // #[gamma::skip(cond.always_true, reason = "With no shared references and no retired chunks, reset_slow clears an empty list and executes the identical rewind, marker reset, and reset accounting")]
        if self.local_shared_count.get() != 0 {
            self.reset_slow();
            return;
        }
        // #[gamma::skip(cond.always_true, reason = "The shared count is zero here; with an empty retired list reset_slow executes the identical rewind, marker reset, and reset accounting")]
        if !self.retired_local.is_empty() {
            self.reset_slow();
            return;
        }

        // The common local-only generation has no retired chunks to release
        // and no owning pointers to detach.
        _ = self.current.borrow().rewind();
        self.current_has_reference.set(false);
        Self::record_reset(self);
    }

    #[cold]
    #[inline(never)]
    fn reset_slow(&mut self) {
        self.retired_local.clear();
        let local = self.local_shared_count.replace(0);
        if local == 0 {
            // No owning pointer escaped from the current chunk. The exclusive
            // arena borrow also proves every arena-lifetime handle is gone, so
            // retaining the pre-credited mutator and rewinding it is safe.
            _ = self.current.borrow().rewind();
        } else {
            let displaced = self.current.replace_mut(ChunkMutator::<A>::empty());
            // Return the unused pre-credited surplus and the mutator's +1 with
            // one atomic operation. No reference destructors run here (the
            // `Alloc` handles already ran them).
            let refund = (LARGE_SHARED_REF_SURPLUS - local) as usize;
            // SAFETY: `local` counts every surplus reference handed out from
            // the current chunk, so the remainder is exactly the unused
            // pre-credit.
            unsafe { displaced.release_with_refund(refund) };
        }
        self.current_has_reference.set(false);
        Self::record_reset(self);
    }

    #[cfg(any(test, feature = "stats"))]
    #[inline]
    fn record_reset(arena: &Self) {
        arena.provider.reset_generation_stats();
        arena.relocations_since_reset.set(0);
        arena.resets.set(arena.resets.get() + 1);
    }

    #[cfg(not(any(test, feature = "stats")))]
    #[inline]
    const fn record_reset(_: &Self) {}

    /// Enables zero-initialized allocation for [`zerocopy::FromZeros`](::zerocopy::FromZeros) types.
    ///
    /// # Example
    ///
    /// ```
    /// # #[cfg(feature = "zerocopy")]
    /// # {
    /// let arena = multitude::Arena::new();
    /// let value = arena.zerocopy().alloc::<u32>();
    /// assert_eq!(*value, 0);
    /// # }
    /// ```
    #[cfg(any(test, feature = "zerocopy"))]
    #[cfg_attr(docsrs, doc(cfg(feature = "zerocopy")))]
    #[inline]
    #[must_use]
    pub const fn zerocopy(&self) -> ZerocopyView<'_, A> {
        ZerocopyView::new(self)
    }

    /// Enables zero-initialized allocation for [`bytemuck::Zeroable`](::bytemuck::Zeroable) types.
    ///
    /// # Example
    ///
    /// ```
    /// # #[cfg(feature = "bytemuck")]
    /// # {
    /// let arena = multitude::Arena::new();
    /// let value = arena.bytemuck().alloc::<u32>();
    /// assert_eq!(*value, 0);
    /// # }
    /// ```
    #[cfg(any(test, feature = "bytemuck"))]
    #[cfg_attr(docsrs, doc(cfg(feature = "bytemuck")))]
    #[inline]
    #[must_use]
    pub const fn bytemuck(&self) -> BytemuckView<'_, A> {
        BytemuckView::new(self)
    }

    /// Borrow the current mutator for a single bump attempt. Used by the hot
    /// path of every allocator (both reference and smart-pointer styles).
    ///
    /// The returned reference is valid only until the next [`Self::refill`]
    /// call; see [`CurrentChunk`]'s soundness contract for the in-module
    /// aliasing rule.
    #[inline(always)]
    pub(crate) fn current(&self) -> &ChunkMutator<A> {
        self.current.borrow()
    }

    /// Largest single allocation routed through normal size classes.
    /// Requests above this are served by one-shot oversized chunks.
    #[inline]
    pub(crate) fn max_normal_alloc(&self) -> usize {
        self.provider.config().max_normal_alloc()
    }

    /// Exclusive upper bound on the alignment a chunk can satisfy.
    #[inline(always)]
    #[expect(clippy::unused_self, reason = "callers use the arena as the source of allocation limits")]
    pub(crate) fn chunk_align_cap(&self) -> usize {
        // #[gamma::skip(expr.decrement, reason = "Only alignment rejection reads this production cap or its half; Rust alignments are powers of two, so CHUNK_ALIGN minus one and its truncated half reject exactly the same alignments as the original power-of-two boundaries")]
        CHUNK_ALIGN
    }

    /// Exclusive upper bound on the alignment a smart-pointer allocation
    /// can satisfy.
    ///
    /// Values at or above this cap can no longer be guaranteed to lie
    /// strictly inside the first [`CHUNK_ALIGN`] bytes of their chunk,
    /// which would break the header-recovery mask used by `Drop` and
    /// `deallocate`.
    #[cfg(test)]
    #[inline(always)]
    pub(crate) fn smart_ptr_align_cap(&self) -> usize {
        self.chunk_align_cap() / 2
    }

    /// Whether `align` is too large for a smart-pointer allocation.
    #[inline(always)]
    pub(crate) fn rejects_smart_ptr_align(&self, align: usize) -> bool {
        Self::validate_smart_ptr_align_at(align, self.chunk_align_cap()).is_err()
    }

    /// Validates a smart-pointer alignment against a supplied chunk cap.
    #[inline(always)]
    pub(crate) const fn rejects_smart_ptr_align_at(align: usize, chunk_align_cap: usize) -> bool {
        align >= chunk_align_cap / 2
    }

    /// Whether `align` exceeds what any single chunk can satisfy.
    ///
    /// A looser cap than [`Self::rejects_smart_ptr_align`]: simple-reference
    /// allocations hand back a plain reference with no header-recovery mask,
    /// so they can use the full chunk.
    #[inline(always)]
    pub(crate) fn rejects_chunk_align(&self, align: usize) -> bool {
        Self::validate_chunk_align_at(align, self.chunk_align_cap()).is_err()
    }

    /// Validates a simple-reference alignment against a supplied chunk cap.
    #[inline(always)]
    pub(crate) const fn rejects_chunk_align_at(align: usize, chunk_align_cap: usize) -> bool {
        align >= chunk_align_cap
    }

    /// Validates smart-pointer allocation alignment through the same path as production.
    #[inline(always)]
    pub(crate) const fn validate_smart_ptr_align_at(align: usize, chunk_align_cap: usize) -> Result<(), AllocError> {
        if Self::rejects_smart_ptr_align_at(align, chunk_align_cap) {
            Err(AllocError::ALIGNMENT_TOO_LARGE)
        } else {
            Ok(())
        }
    }

    /// Validates simple-reference allocation alignment through the same path as production.
    #[inline(always)]
    pub(crate) const fn validate_chunk_align_at(align: usize, chunk_align_cap: usize) -> Result<(), AllocError> {
        if Self::rejects_chunk_align_at(align, chunk_align_cap) {
            Err(AllocError::ALIGNMENT_TOO_LARGE)
        } else {
            Ok(())
        }
    }

    /// Runs a fallible smart-pointer allocation after validating `T` against a parameterized chunk cap.
    #[cfg(any(test, feature = "bytemuck", feature = "zerocopy"))]
    #[inline(always)]
    pub(crate) fn try_smart_ptr_alloc_with_cap<T, R>(
        chunk_align_cap: usize,
        allocation: impl FnOnce() -> Result<R, AllocError>,
    ) -> Result<R, AllocError> {
        Self::validate_smart_ptr_align_at(core::mem::align_of::<T>(), chunk_align_cap)?;
        allocation()
    }

    /// Runs an infallible smart-pointer allocation after validating `T` against a parameterized chunk cap.
    #[cfg(any(test, feature = "bytemuck", feature = "zerocopy"))]
    #[inline(always)]
    pub(crate) fn smart_ptr_alloc_with_cap<T, R>(
        chunk_align_cap: usize,
        message: &str,
        allocation: impl FnOnce() -> Result<R, AllocError>,
    ) -> R {
        Self::try_smart_ptr_alloc_with_cap::<T, R>(chunk_align_cap, allocation).expect(message)
    }

    /// Runs a fallible simple-reference slice allocation after validating `T` against a parameterized chunk cap.
    #[cfg(any(test, feature = "bytemuck", feature = "zerocopy"))]
    #[inline(always)]
    pub(crate) fn try_chunk_alloc_with_cap<T, R>(
        chunk_align_cap: usize,
        allocation: impl FnOnce() -> Result<R, AllocError>,
    ) -> Result<R, AllocError> {
        Self::validate_chunk_align_at(core::mem::align_of::<T>(), chunk_align_cap)?;
        allocation()
    }

    /// Runs an infallible simple-reference slice allocation after validating `T` against a parameterized chunk cap.
    #[cfg(any(test, feature = "bytemuck", feature = "zerocopy"))]
    #[inline(always)]
    pub(crate) fn chunk_alloc_with_cap<T, R>(
        chunk_align_cap: usize,
        message: &str,
        allocation: impl FnOnce() -> Result<R, AllocError>,
    ) -> R {
        Self::try_chunk_alloc_with_cap::<T, R>(chunk_align_cap, allocation).expect(message)
    }

    /// True iff an allocation request of `min_payload` bytes must be routed
    /// to a one-shot oversized chunk instead of the normal size-class pool.
    /// Callers that detect this case should use the matching oversized path
    /// ([`Self::alloc_oversized_shared_with`] /
    /// [`Self::alloc_oversized_local_with`]) rather than the normal refill.
    ///
    /// `ArenaBuilder` caps `max_normal_alloc` at `max_bump_extent`
    /// (`MAX_CHUNK_BYTES - header_size`), so `min_payload <= max_normal_alloc`
    /// always implies `header + min_payload <= MAX_CHUNK_BYTES` — a single
    /// threshold check is enough.
    #[inline]
    pub(crate) fn is_oversized(&self, min_payload: usize) -> bool {
        min_payload > self.max_normal_alloc()
    }

    /// Attempt to grow a buffer in place within the current chunk.
    ///
    /// Succeeds only when the buffer's storage (`[base_addr, base_addr +
    /// old_bytes)`) ends exactly at the chunk's bump cursor and the chunk
    /// has room to extend it to `new_bytes`. On success the bump cursor is
    /// advanced and no relocation/copy occurs.
    #[inline]
    pub(crate) fn try_grow_local_in_place(&self, base_addr: usize, old_bytes: usize, new_bytes: usize) -> bool {
        self.current.borrow().try_grow_in_place(base_addr, old_bytes, new_bytes)
    }

    /// Rotate the current chunk out and install a fresh one satisfying
    /// `min_payload` bytes.
    ///
    /// The displaced chunk's pre-credited surplus is reconciled first. If it
    /// handed out an arena-lifetime [`Alloc`](crate::Alloc) handle it is pinned
    /// on `retired_local` (kept alive for the `&Arena` borrow); otherwise it is
    /// released immediately so a smart-pointer-only chunk can reclaim early once
    /// its handles drop. The fresh chunk is pre-credited with a large ref
    /// surplus so the per-allocation hot path needs no atomic.
    ///
    /// The caller must have verified `!self.is_oversized(min_payload)`;
    /// oversized requests go through the oversized paths so they don't
    /// replace (and thus waste) the current chunk.
    #[cold]
    #[inline(never)]
    // Skipped because a no-op refill makes allocation retry loops infinite.
    // #[gamma::skip(fn_value.ok, tag = "timeout", reason = "November 4 campaign: this mutation exceeded the test timeout")]
    pub(crate) fn refill(&self, min_payload: usize) -> Result<(), AllocError> {
        // Reconcile the surplus on the old chunk before its mutator is
        // dropped/retired so the chunk's atomic refcount equals the number of
        // escaped handles regardless of how many we pre-credited.
        self.reconcile_shared_surplus();
        // Detach the displaced mutator. Retire it only if it handed out an
        // arena-lifetime reference (it must stay pinned so the `Alloc`'s
        // borrow remains valid for the whole `&Arena` lifetime); otherwise
        // drop it now to release its bytes before the new reservation, letting
        // a now-unreferenced chunk reclaim early. Neither path runs user code.
        let displaced = self.current.replace(ChunkMutator::<A>::empty());
        if self.current_has_reference.get() {
            self.retired_local.push(displaced);
        } else {
            drop(displaced);
        }
        // The freshly installed chunk has handed out nothing yet.
        self.current_has_reference.set(false);
        debug_assert_eq!(self.local_shared_count.get(), 0, "local_shared_count must be 0 after reconcile");
        let new_chunk = self.provider.acquire(min_payload, self.next_class.get())?;
        // Pre-credit a large surplus of refs on the new chunk so the
        // per-allocation hot path can just bump a non-atomic local counter —
        // the surplus absorbs any concurrent Arc::drop on other threads
        // (capacity-bounded handouts can't underflow it).
        // SAFETY: we hold the +1 from `acquire`; the chunk is live for the
        // duration of this borrow.
        unsafe { new_chunk.as_ref().pre_credit_refs(LARGE_SHARED_REF_SURPLUS as usize) };
        // SAFETY: `acquire` returns a refcount-1 chunk; the +1 moves into the
        // new mutator.
        let new_mutator = unsafe { ChunkMutator::<A>::from_owned(new_chunk) };
        let _ = self.current.replace(new_mutator);
        self.next_class.set(self.next_class.get().saturating_inc());
        Ok(())
    }

    /// Acquires a one-shot oversized chunk sized to fit
    /// `min_payload` bytes, builds a temporary [`ChunkMutator`] over it
    /// on the stack, and invokes `do_alloc` to perform the single
    /// allocation. The arena's current mutator is **not**
    /// touched, so subsequent small allocations continue to use the
    /// existing chunk.
    ///
    /// The temporary mutator is dropped before this function returns:
    /// it releases its own `+1` strong reference. If `do_alloc` retained a `+1`
    /// on the chunk (the smart-pointer case), the chunk stays alive via that
    /// ref; otherwise (e.g. an init panic before the `+1` was taken) the
    /// chunk is torn down here.
    #[cold]
    #[inline(never)]
    pub(crate) fn alloc_oversized_shared_with<R>(
        &self,
        min_payload: usize,
        do_alloc: impl FnOnce(&ChunkMutator<A>, NonNull<Chunk<A>>) -> R,
    ) -> Result<R, AllocError> {
        let (mutator, chunk) = self.acquire_oversized_shared_mutator(min_payload)?;
        Ok(do_alloc(&mutator, chunk))
    }

    /// Acquires an oversized mutator and its chunk pointer for direct
    /// initialization.
    ///
    /// Caller contract: the returned `mutator` owns the chunk's `+1`
    /// strong reference. Perform the bump reservation, take any
    /// smart-pointer `+1` via `acquire_chunk_ref`, then drop the
    /// mutator (it releases its `+1` automatically). If the smart-
    /// pointer ref was taken, the chunk stays alive via that ref;
    /// otherwise the chunk is torn down here.
    #[cold]
    #[inline(never)]
    fn acquire_oversized_shared_mutator(&self, min_payload: usize) -> Result<(ChunkMutator<A>, NonNull<Chunk<A>>), AllocError> {
        let chunk = self.provider.acquire_oversized(min_payload)?;
        // SAFETY: `acquire_oversized` returns a refcount-1 chunk.
        let mutator = unsafe { ChunkMutator::<A>::from_owned(chunk) };
        Ok((mutator, chunk))
    }

    /// Reference (`&mut T`) mirror of [`Self::alloc_oversized_shared_with`].
    /// The temporary mutator is pushed into `retired_local` on success so
    /// the chunk's `+1` strong reference is retained for the duration of the
    /// `&Arena` borrow — required for `&mut T` / `&mut [T]` / `&mut str`
    /// allocations that have no independent refcount.
    ///
    /// If `do_alloc` panics, the mutator is dropped on unwind (its `+1`
    /// is released), and the chunk is torn down before the panic
    /// propagates.
    #[cold]
    #[inline(never)]
    pub(crate) fn alloc_oversized_local_with<R>(
        &self,
        min_payload: usize,
        do_alloc: impl FnOnce(&ChunkMutator<A>) -> R,
    ) -> Result<R, AllocError> {
        let (mutator, _) = self.acquire_oversized_shared_mutator(min_payload)?;
        let result = do_alloc(&mutator);
        // Retain the mutator (and its `+1`) for the `&Arena` lifetime.
        self.retired_local.push(mutator);
        Ok(result)
    }

    /// Acquires an oversized mutator for direct initialization.
    ///
    /// Caller contract: invoke the bump allocator on the returned
    /// mutator, perform any value init, then call
    /// [`Self::retain_oversized_local_mutator`] to transfer the
    /// mutator's `+1` into `retired_local`. If anything between this
    /// call and the `retain_*` call unwinds, the mutator is dropped
    /// normally and the oversized chunk is torn down.
    #[cold]
    #[inline(never)]
    fn acquire_oversized_local_mutator(&self, min_payload: usize) -> Result<ChunkMutator<A>, AllocError> {
        let (mutator, _) = self.acquire_oversized_shared_mutator(min_payload)?;
        Ok(mutator)
    }

    /// Retains an oversized reference mutator obtained from
    /// [`Self::acquire_oversized_local_mutator`] by pushing it into
    /// `retired_local`. See that method for the full contract.
    #[cold]
    #[inline(never)]
    fn retain_oversized_local_mutator(&self, mutator: ChunkMutator<A>) {
        self.retired_local.push(mutator);
    }

    /// Per-allocation hot path: acquires one strong reference on `current`'s
    /// chunk by bumping the non-atomic `local_shared_count`. No atomic op:
    /// the surplus pre-credited at chunk install absorbs the handout.
    ///
    /// `expected_chunk` must match the chunk currently installed in `current`.
    /// The helper derives the adopted pointer from that live current owner
    /// rather than using a detached raw pointer as its liveness proof. The
    /// arena's `+1` plus the pre-credited surplus keep the chunk alive.
    #[expect(clippy::inline_always, reason = "hot-path entry; must inline fully for arena performance")]
    #[inline(always)]
    pub(crate) fn acquire_current_chunk_ref(&self, expected_chunk: NonNull<Chunk<A>>) -> ChunkRef<A> {
        let chunk_ptr = self
            .current()
            .chunk_ptr()
            .expect("current smart-pointer handouts require an installed chunk owner");
        assert_eq!(
            chunk_ptr, expected_chunk,
            "reservation chunk must remain installed until its reference is acquired"
        );
        // Wrap-protected: per-chunk handouts are bounded by the
        // chunk's u16-capped allocation count, well below `u32::MAX`.
        self.local_shared_count.set(self.local_shared_count.get().wrapping_add(1));
        // SAFETY: `chunk_ptr` comes from the live current mutator above, which
        // owns the chunk's base reference. We hand out one pre-credited surplus.
        unsafe { ChunkRef::<A>::adopt(chunk_ptr) }
    }

    /// Acquire one strong reference on the chunk hosting `value_ptr` for a
    /// smart pointer produced by an in-place [`Vec`](crate::Vec) freeze.
    ///
    /// The hosting chunk is recovered from `value_ptr` by the 64 KiB mask.
    /// If it is the chunk currently installed in `current`, the refcount is
    /// drawn from the pre-credited surplus (non-atomic, like every hot-path
    /// handout); otherwise the chunk is retired (pinned, already reconciled,
    /// carrying no surplus) and a plain atomic increment is used.
    ///
    /// # Safety
    ///
    /// `value_ptr` must address the payload of a freezable buffer that this
    /// arena reserved (so it lies within the first `CHUNK_ALIGN` bytes of a
    /// live chunk this arena keeps pinned for the buffer's lifetime).
    #[inline]
    pub(crate) unsafe fn freeze_acquire_chunk_ref(&self, value_ptr: NonNull<u8>) -> ChunkRef<A, Chunk<A>> {
        // SAFETY: `value_ptr` came from a freezable buffer in this arena's
        // first chunk tile, as required by this function's contract.
        let header = unsafe { Chunk::<A>::header_from_value_ptr(value_ptr) };
        // SAFETY: `header` carries full chunk-allocation provenance (caller
        // contract: `value_ptr` lies in a live chunk this arena pinned).
        let chunk = unsafe { NonNull::new_unchecked(Chunk::<A>::header_to_fat(header.as_ptr())) };
        if self.current.borrow().chunk_ptr() == Some(chunk) {
            self.acquire_current_chunk_ref(chunk)
        } else {
            // The chunk is pinned in `retired_local` for the buffer's lifetime
            // and its surplus was reconciled at retire, so a plain atomic `+1`
            // is the correct (and only) way to take a reference.
            crate::arena::alloc_value::acquire_chunk_ref::<A>(chunk)
        }
    }

    /// Reconcile the pre-credited surplus on `current`'s chunk with the
    /// locally-tracked handout count. After this call the chunk's atomic
    /// `ref_count` equals `1 + escaped_handles` (the `+1` is the mutator's
    /// own reference, released when the mutator drops). No-op when no chunk
    /// is currently installed.
    #[inline]
    fn reconcile_shared_surplus(&self) {
        let local = self.local_shared_count.replace(0);
        // `local_shared_count` is only ever non-zero while `current` holds a
        // real (non-empty) mutator whose chunk is the same one we
        // pre-credited against.
        let Some(chunk) = self.current.borrow().chunk_ptr() else {
            debug_assert_eq!(local, 0, "local_shared_count must be 0 when no chunk installed");
            return;
        };
        // Subtract the unused portion of the surplus: we pre-credited
        // `LARGE_SHARED_REF_SURPLUS` at install and handed out
        // `local` refs, so `LARGE_SHARED_REF_SURPLUS - local`
        // surplus refs remain unhanded-out and must be released.
        let refund = LARGE_SHARED_REF_SURPLUS - local;
        // SAFETY: arena holds the mutator's +1 plus the
        // pre-credited surplus on this chunk; we own exactly
        // `refund` previously-credited refs that were never handed
        // out.
        unsafe { chunk.as_ref().refund_refs(refund as usize) };
    }
}

impl<A: Allocator + Clone> Drop for Arena<A> {
    fn drop(&mut self) {
        // Reconcile any pre-credited surplus before the current mutator's
        // Drop releases its own +1. Without this, the chunk's atomic refcount
        // would still carry the surplus, preventing the chunk from reaching
        // zero and being torn down even when no handles remain.
        self.reconcile_shared_surplus();
        // Field drops (current, retired_local, provider Arc) run after this
        // returns and release all remaining +1s.
    }
}

impl<A: Allocator + Clone> fmt::Debug for Arena<A> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let full_name = type_name::<Self>();
        let name = full_name
            .split('<')
            .next()
            .expect("type names are nonempty")
            .rsplit("::")
            .next()
            .expect("type names contain a final identifier");
        f.debug_struct(name).finish_non_exhaustive()
    }
}

/// Converts a fallible allocation result into its value while preserving the
/// allocation error in panic diagnostics.
pub(crate) trait ExpectAlloc<T> {
    fn expect_alloc(self) -> T;
}

impl<T> ExpectAlloc<T> for Result<T, AllocError> {
    #[inline]
    #[track_caller]
    #[cfg_attr(coverage_nightly, coverage(off))]
    fn expect_alloc(self) -> T {
        #[expect(clippy::panic, reason = "documented panic path of the panicking alloc API")]
        match self {
            Ok(v) => v,
            Err(error) => panic!("multitude: allocation failed: {error}"),
        }
    }
}

/// Pointer wrapper that converts an [`AllocError`] to a panic. Used to
/// wrap fallible internal alloc paths with panicking facades.
#[cold]
#[inline(never)]
#[cfg_attr(coverage_nightly, coverage(off))]
fn expect_alloc<T>(r: Result<T, AllocError>) -> T {
    (r).expect_alloc()
}

#[cfg(test)]
mod reset_fast_path_tests {
    use super::Arena;

    #[test]
    fn reset_clears_fast_path_reference_marker() {
        let mut arena = Arena::new();
        let pointer = {
            let value = arena.alloc(7_u8);
            (&raw const *value).addr()
        };
        assert!(arena.current_has_reference.get());
        assert!(arena.retired_local.is_empty());
        _ = {
            let value = arena.alloc(9_u8);
            (&raw const *value).addr()
        };
        assert!(arena.current_has_reference.get());

        arena.reset();

        assert!(!arena.current_has_reference.get());
        assert!(arena.retired_local.is_empty());
        let reused = arena.alloc(11_u8);
        assert_eq!((&raw const *reused).addr(), pointer);
    }
}

#[cfg(test)]
mod align_guard_tests;
mod alloc_growable;
#[cfg(any(test, feature = "hashbrown"))]
mod alloc_hashbrown;
pub(crate) mod alloc_prefixed;
mod alloc_slice_arc;
mod alloc_slice_box;
mod alloc_slice_ref;
mod alloc_str;
mod alloc_uninit;
#[cfg(any(test, feature = "dst"))]
mod alloc_unsized;
#[cfg(any(test, feature = "utf16"))]
mod alloc_utf16;
pub(crate) mod alloc_value;
mod reserve;
pub(crate) mod retired_local;
#[cfg(test)]
mod state_tests;
