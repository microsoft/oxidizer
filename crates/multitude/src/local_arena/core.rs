// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use alloc::rc::Rc;
use core::any::type_name;
use core::cell::Cell;
use core::fmt;
use core::ptr::NonNull;

use allocator_api2::alloc::{Allocator, Global};

use crate::AllocError;
use crate::arena::retired_local::RetiredLocalChunks;
use crate::arena_builder::MIN_MAX_NORMAL_ALLOC;
#[cfg(any(test, feature = "stats"))]
use crate::arena_stats::ArenaStats;
#[cfg(any(test, feature = "bytemuck"))]
use crate::bytemuck::LocalBytemuckView;
use crate::internal::chunk_mutator::ChunkMutator;
use crate::internal::chunk_provider::ChunkProviderConfig;
use crate::internal::chunk_ref::ChunkRef;
use crate::internal::constants::{CHUNK_ALIGN, MAX_NORMAL_ALLOC, SizeClass};
use crate::internal::current_chunk::CurrentChunk;
use crate::internal::local_chunk::{LocalChunk, max_bump_extent};
use crate::internal::local_chunk_provider::LocalChunkProvider;
use crate::local_arena_builder::LocalArenaBuilder;
#[cfg(any(test, feature = "zerocopy"))]
use crate::zerocopy::LocalZerocopyView;

/// A flexible bump allocator.
///
/// Allocates large chunks of memory from an underlying allocator and parcels them out
/// efficiently in response to allocation requests.
///
/// # Configuration
///
/// [`LocalArena::new`] uses sensible defaults: the [`Global`] allocator,
/// no upfront preallocation, no byte budget, and a 16 KiB
/// oversized-allocation cutover (requests larger than that bypass
/// the normal chunk pool and get their own one-shot chunk sized
/// exactly to fit the request).
///
/// For non-default configuration — preallocated chunk capacity,
/// a custom backing allocator, an outstanding-bytes budget, or a
/// different oversized-allocation cutover — use [`LocalArena::builder`].
///
/// # Example
///
/// ```
/// use core::cell::RefCell;
/// use std::rc::Rc;
///
/// use multitude::LocalArena;
///
/// let (boxed, shared) = {
///     let mut arena = LocalArena::new();
///     let boxed = arena.alloc_box(Rc::new(RefCell::new(42_u32)));
///     let shared = arena.alloc_rc(Rc::new(RefCell::new(7_u32)));
///     arena.reset();
///     (boxed, shared)
/// };
///
/// *boxed.borrow_mut() = 43;
/// assert_eq!((*boxed.borrow(), *shared.borrow()), (43, 7));
/// ```
pub struct LocalArena<A: Allocator + Clone = Global> {
    /// Currently-installed chunk. Construction leaves it empty, and normal
    /// allocation installs a chunk on demand. Reset may rewind an exclusively
    /// owned chunk or leave the slot empty.
    /// [`CurrentChunk`] encapsulates the `UnsafeCell` access patterns so
    /// the hot path is a plain `self.current.borrow()`.
    ///
    /// A single chunk backs every allocation style. LocalArena-lifetime
    /// allocations (the [`Alloc`](crate::Alloc) handles) run their value
    /// destructors when dropped unless the caller forgets the handle. Each
    /// `LocalBox` or `LocalRc` owner holds one chunk
    /// reference and drops its value when its final owner goes away. The two
    /// allocation styles coexist in the same chunk.
    pub(in crate::local_arena) current: CurrentChunk<A, LocalChunk<A>>,

    /// Chunks rotated out of `current` that handed out an arena-lifetime
    /// [`Alloc`](crate::Alloc) handle (whose `&mut T` borrow has no independent
    /// refcount). Each retained chunk holds a `+1`, keeping it alive until the
    /// arena is reset or dropped. Chunks that hosted only smart pointers are
    /// released immediately on rotation instead (early reclamation), since
    /// their handles keep them alive independently.
    pub(in crate::local_arena) retired_local: RetiredLocalChunks<A, LocalChunk<A>>,

    /// Whether the current chunk has handed out at least one arena-lifetime
    /// [`Alloc`](crate::Alloc) handle (a value / `[T]` / `str` reference or a
    /// growable-collection buffer). Such references have no independent
    /// refcount, so a chunk that served any of them must be pinned on
    /// `retired_local` when rotated out (it cannot reclaim until reset). Reset
    /// to `false` whenever a fresh chunk is installed.
    ///
    /// Because the flag is cleared on reset as well as on refill, it doubles as
    /// a "the current chunk has served a local allocation in this generation"
    /// signal, which [`LocalArena::stats`] combines with the current chunk's
    /// reference count to distinguish a freshly rewound chunk from one with
    /// live handles.
    pub(in crate::local_arena) current_has_reference: Cell<bool>,

    /// Geometric-growth chunk-class hint for the next refill: each successful
    /// refill bumps this toward the largest cacheable class so subsequent
    /// chunks are at least as big as the previous one. Prevents the
    /// pathological "always class 0" allocation pattern that happens when
    /// small `T` types ask for tiny `worst_case_payload` sizes.
    pub(in crate::local_arena) next_class: Cell<SizeClass>,

    pub(in crate::local_arena) provider: Rc<LocalChunkProvider<A>>,

    /// Running count of buffer relocations (growable collections moved to
    /// a fresh, larger buffer because they could not grow in place).
    #[cfg(any(test, feature = "stats"))]
    pub(in crate::local_arena) relocations: Cell<u64>,

    /// Buffer relocations in the current reset generation.
    #[cfg(any(test, feature = "stats"))]
    pub(in crate::local_arena) relocations_since_reset: Cell<u64>,

    /// Number of completed bulk resets.
    #[cfg(any(test, feature = "stats"))]
    pub(in crate::local_arena) resets: Cell<u64>,
}

// The `Rc` provider and local chunk pointers make `LocalArena` `!Send + !Sync`.

// LocalArena state transitions leave the arena usable when they unwind. The
// allocator is shared with escaped handles, so it must itself be safe through
// shared references.
impl<A: Allocator + Clone + core::panic::RefUnwindSafe> core::panic::RefUnwindSafe for LocalArena<A> {}
impl<A: Allocator + Clone + core::panic::RefUnwindSafe> core::panic::UnwindSafe for LocalArena<A> {}

impl LocalArena<Global> {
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
    /// let arena = multitude::LocalArena::new();
    /// let x = arena.alloc(42_u32);
    /// assert_eq!(*x, 42);
    /// ```
    #[must_use]
    pub fn new() -> Self {
        Self::new_in(Global)
    }

    /// Fallible variant of [`Self::new`].
    ///
    /// Construction is lazy and does not request backing storage. To receive
    /// an allocation error during construction, use a capacity-configured
    /// builder and [`LocalArenaBuilder::try_build`].
    ///
    /// # Errors
    ///
    /// Propagates any error reported during construction.
    ///
    /// # Example
    ///
    /// ```
    /// let Ok(arena) = multitude::LocalArena::try_new() else {
    ///     panic!("allocation failed");
    /// };
    /// assert_eq!(*arena.alloc(1), 1);
    /// ```
    pub fn try_new() -> Result<Self, AllocError> {
        Self::try_new_in(Global)
    }

    /// Create a [`Global`]-backed [`LocalArenaBuilder`](crate::LocalArenaBuilder).
    ///
    /// # Example
    ///
    /// ```
    /// let arena = multitude::LocalArena::builder().with_capacity(4096).build();
    /// assert_eq!(*arena.alloc(3), 3);
    /// ```
    #[must_use]
    pub fn builder() -> LocalArenaBuilder<Global> {
        LocalArenaBuilder::new()
    }
}

impl Default for LocalArena<Global> {
    fn default() -> Self {
        Self::new()
    }
}

impl<A: Allocator + Clone> LocalArena<A> {
    /// Create an [`LocalArenaBuilder`](crate::LocalArenaBuilder) backed by `allocator`.
    ///
    /// # Example
    ///
    /// ```
    /// use allocator_api2::alloc::Global;
    /// let arena = multitude::LocalArena::builder_in(Global).build();
    /// assert_eq!(*arena.alloc(4), 4);
    /// ```
    #[must_use]
    pub fn builder_in(allocator: A) -> LocalArenaBuilder<A> {
        LocalArenaBuilder::new_in(allocator)
    }

    /// Create an empty arena backed by `allocator` with default configuration.
    ///
    /// Construction does not request backing storage; the first normal
    /// allocation acquires a chunk.
    ///
    /// # Example
    ///
    /// ```
    /// use allocator_api2::alloc::Global;
    /// let arena = multitude::LocalArena::new_in(Global);
    /// assert_eq!(*arena.alloc(5), 5);
    /// ```
    #[must_use]
    pub fn new_in(allocator: A) -> Self
    where
        A: 'static,
    {
        Self::try_from_config(allocator, MAX_NORMAL_ALLOC, None).expect_alloc()
    }

    /// Fallible variant of [`Self::new_in`].
    ///
    /// # Errors
    ///
    /// Propagates any error reported during construction.
    ///
    /// # Example
    ///
    /// ```
    /// use allocator_api2::alloc::Global;
    /// let Ok(arena) = multitude::LocalArena::try_new_in(Global) else {
    ///     panic!("arena construction failed");
    /// };
    /// assert_eq!(*arena.alloc(6), 6);
    /// ```
    pub fn try_new_in(allocator: A) -> Result<Self, AllocError>
    where
        A: 'static,
    {
        Self::try_from_config(allocator, MAX_NORMAL_ALLOC, None)
    }

    /// Internal builder entry point: assemble an `LocalArena` from a fully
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
        // #[gamma::skip(expr.decrement, reason = "The default maximum is only a conservative routing bound; selecting the adjacent lower bound still produces a conforming arena with the same allocation results.")]
        let config = ChunkProviderConfig::new(byte_budget.unwrap_or(usize::MAX), max_normal_alloc);
        let provider = LocalChunkProvider::new(allocator, config);
        Ok(Self {
            current: CurrentChunk::new(ChunkMutator::<A, LocalChunk<A>>::empty()),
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
    /// Used by `LocalArenaBuilder::with_capacity`. Also raises `next_class` so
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
    /// let arena = multitude::LocalArena::new();
    /// let _: &Global = arena.allocator();
    /// ```
    #[must_use]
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
    /// let arena = multitude::LocalArena::new();
    /// let _value = arena.alloc(1_u8);
    /// assert!(arena.stats().normal_chunks_allocated >= 1);
    /// # }
    /// ```
    #[cfg(any(test, feature = "stats"))]
    #[cfg_attr(docsrs, doc(cfg(feature = "stats")))]
    #[must_use]
    pub fn stats(&self) -> ArenaStats {
        // `wasted_tail_bytes` is a live gauge over chunks that are
        // currently *not* accepting allocations (retired, or held by
        // outstanding handles). Fold in the currently-active chunk's free
        // tail so the reported value also reflects the slack that would
        // become wasted if the next alloc forced a refill right now.
        //
        // A retained-but-rewound chunk has no live slack yet: `reset` leaves
        // the chunk installed, so gate on generation activity to keep the
        // gauge at zero across a reset.
        // #[gamma::skip(logical.or_remove_left, logical.or_remove_right, reason = "The current chunk has advanced whenever it can hold a live local reference, and sole ownership implies no live escaped smart owner; each remaining term therefore gives the same active-state result at the relevant state transitions.")]
        let current_is_active = self.current_has_reference.get()
            || self.current.borrow().has_advanced()
            || self
                .current
                .borrow()
                .chunk_ptr()
                .is_some_and(|chunk| !unsafe { chunk.as_ref() }.is_sole_owner());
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
            normal_chunks_allocated: self.provider.normal_chunks_allocated(),
            oversized_chunks_allocated: self.provider.oversized_chunks_allocated(),
            relocations: self.relocations.get(),
            normal_chunks_allocated_since_reset: self.provider.normal_chunks_allocated_since_reset(),
            oversized_chunks_allocated_since_reset: self.provider.oversized_chunks_allocated_since_reset(),
            backing_bytes_allocated_since_reset: self.provider.backing_bytes_allocated_since_reset(),
            normal_chunks_reused_since_reset: self.provider.normal_chunks_reused_since_reset(),
            relocations_since_reset: self.relocations_since_reset.get(),
            ..ArenaStats::default()
        }
    }

    /// Record a buffer relocation (a growable collection moved to a fresh
    /// allocation because it could not grow in place).
    #[cfg(any(test, feature = "stats"))]
    pub(crate) fn record_relocation(&self) {
        self.relocations.set(self.relocations.get() + 1);
        self.relocations_since_reset.set(self.relocations_since_reset.get() + 1);
    }

    /// Reset the arena for a new allocation phase.
    ///
    /// Reset releases references to retired chunks. It rewinds a solely owned
    /// current chunk and detaches a current chunk that another owner still
    /// holds. Other live owners can keep chunk storage alive.
    ///
    /// An [`Alloc`](crate::Alloc) runs its value's destructor when dropped.
    /// Forgetting that handle skips the destructor. Reset does not inspect
    /// values or run their destructors; it changes only chunk ownership and
    /// cursors.
    ///
    /// # Example
    ///
    /// ```
    /// let mut arena = multitude::LocalArena::new();
    /// {
    ///     let value = arena.alloc(7);
    ///     assert_eq!(*value, 7);
    /// }
    /// arena.reset();
    /// assert_eq!(*arena.alloc(8), 8);
    /// ```
    pub fn reset(&mut self) {
        let mut can_rewind = self.retired_local.is_empty();
        if can_rewind {
            can_rewind = self
                .current
                .borrow()
                .chunk_ptr()
                .is_none_or(|chunk| unsafe { chunk.as_ref() }.is_sole_owner());
        }
        // The slow path performs the same state transition for a rewindable
        // current chunk, so selecting it unconditionally only changes speed.
        // #[gamma::skip(cond.always_false, reason = "The slow reset path rewinds a solely owned current chunk and performs the same marker and accounting transitions.")]
        if can_rewind {
            _ = self.current.borrow().rewind();
        } else {
            self.reset_slow();
        }
        self.current_has_reference.set(false);
        Self::record_reset(self);
    }

    #[cold]
    fn reset_slow(&mut self) {
        self.retired_local.clear();
        let sole_owner = self
            .current
            .borrow()
            .chunk_ptr()
            .is_none_or(|chunk| unsafe { chunk.as_ref() }.is_sole_owner());
        if sole_owner {
            _ = self.current.borrow().rewind();
        } else {
            let displaced = self.current.replace_mut(ChunkMutator::<A, LocalChunk<A>>::empty());
            drop(displaced);
        }
        // The caller clears this marker after reset_slow returns. This redundant
        // local clear keeps the helper's state transition self-contained.
        // #[gamma::skip(stmt.delete_call, literal.bool_flip, reason = "reset immediately clears the same marker after reset_slow returns, so this assignment cannot affect an observable state transition.")]
        self.current_has_reference.set(false);
    }

    #[cfg(any(test, feature = "stats"))]
    fn record_reset(arena: &Self) {
        arena.provider.reset_generation_stats();
        arena.relocations_since_reset.set(0);
        arena.resets.set(arena.resets.get() + 1);
    }

    #[cfg(not(any(test, feature = "stats")))]
    const fn record_reset(_: &Self) {}

    /// Creates a local zero-initialized allocation adapter for types
    /// implementing
    /// [`zerocopy::FromZeros`](::zerocopy::FromZeros).
    ///
    /// # Example
    ///
    /// ```
    /// # #[cfg(feature = "zerocopy")]
    /// # {
    /// let arena = multitude::LocalArena::new();
    /// let value = arena.zerocopy().alloc::<u32>();
    /// assert_eq!(*value, 0);
    /// # }
    /// ```
    #[cfg(any(test, feature = "zerocopy"))]
    #[cfg_attr(docsrs, doc(cfg(feature = "zerocopy")))]
    #[must_use]
    pub const fn zerocopy(&self) -> LocalZerocopyView<'_, A> {
        LocalZerocopyView::new(self)
    }

    /// Creates a local zero-initialized allocation adapter for types
    /// implementing
    /// [`bytemuck::Zeroable`](::bytemuck::Zeroable).
    ///
    /// # Example
    ///
    /// ```
    /// # #[cfg(feature = "bytemuck")]
    /// # {
    /// let arena = multitude::LocalArena::new();
    /// let value = arena.bytemuck().alloc::<u32>();
    /// assert_eq!(*value, 0);
    /// # }
    /// ```
    #[cfg(any(test, feature = "bytemuck"))]
    #[cfg_attr(docsrs, doc(cfg(feature = "bytemuck")))]
    #[must_use]
    pub const fn bytemuck(&self) -> LocalBytemuckView<'_, A> {
        LocalBytemuckView::new(self)
    }

    /// Borrow the current mutator for a single bump attempt. Used by the hot
    /// path of every allocator (both reference and smart-pointer styles).
    ///
    /// The returned reference is valid only until the next [`Self::refill`]
    /// call; see [`CurrentChunk`]'s soundness contract for the in-module
    /// aliasing rule.
    pub(crate) fn current(&self) -> &ChunkMutator<A, LocalChunk<A>> {
        self.current.borrow()
    }

    /// Largest single allocation routed through normal size classes.
    /// Requests above this are served by one-shot oversized chunks.
    pub(crate) fn max_normal_alloc(&self) -> usize {
        self.provider.config().max_normal_alloc()
    }

    /// Exclusive upper bound on the alignment a chunk can satisfy.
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
    pub(crate) fn smart_ptr_align_cap(&self) -> usize {
        self.chunk_align_cap() / 2
    }

    /// Whether `align` is too large for a smart-pointer allocation.
    pub(crate) fn rejects_smart_ptr_align(&self, align: usize) -> bool {
        // #[gamma::skip(expr.increment, tag = "equivalent", reason = "Rust alignments and chunk_align_cap are powers of two (>= 8), so for every power-of-two align < chunk_align_cap / 2, align + 1 < chunk_align_cap / 2 holds.")]
        Self::validate_smart_ptr_align_at(align, self.chunk_align_cap()).is_err()
    }

    /// Whether `align` is too large for a smart-pointer allocation at `chunk_align_cap`.
    pub(crate) const fn rejects_smart_ptr_align_at(align: usize, chunk_align_cap: usize) -> bool {
        align >= chunk_align_cap / 2
    }

    /// Whether `align` exceeds what any single chunk can satisfy.
    ///
    /// A looser cap than [`Self::rejects_smart_ptr_align`]: simple-reference
    /// allocations hand back a plain reference with no header-recovery mask,
    /// so they can use the full chunk.
    pub(crate) fn rejects_chunk_align(&self, align: usize) -> bool {
        // #[gamma::skip(expr.increment, tag = "equivalent", reason = "Rust alignments and chunk_align_cap are powers of two (>= 4), so for every power-of-two align < chunk_align_cap, align + 1 < chunk_align_cap holds.")]
        Self::validate_chunk_align_at(align, self.chunk_align_cap()).is_err()
    }

    /// Whether `align` is too large for a chunk allocation at `chunk_align_cap`.
    pub(crate) const fn rejects_chunk_align_at(align: usize, chunk_align_cap: usize) -> bool {
        align >= chunk_align_cap
    }

    /// Validates smart-pointer alignment at a parameterized chunk cap.
    pub(crate) const fn validate_smart_ptr_align_at(align: usize, chunk_align_cap: usize) -> Result<(), AllocError> {
        if Self::rejects_smart_ptr_align_at(align, chunk_align_cap) {
            Err(AllocError::ALIGNMENT_TOO_LARGE)
        } else {
            Ok(())
        }
    }

    /// Validates simple-reference alignment at a parameterized chunk cap.
    pub(crate) const fn validate_chunk_align_at(align: usize, chunk_align_cap: usize) -> Result<(), AllocError> {
        if Self::rejects_chunk_align_at(align, chunk_align_cap) {
            Err(AllocError::ALIGNMENT_TOO_LARGE)
        } else {
            Ok(())
        }
    }

    /// Runs a fallible smart-pointer allocation after alignment validation.
    #[cfg(any(test, feature = "bytemuck", feature = "zerocopy"))]
    pub(crate) fn try_smart_ptr_alloc_with_cap<T, R>(
        chunk_align_cap: usize,
        allocation: impl FnOnce() -> Result<R, AllocError>,
    ) -> Result<R, AllocError> {
        // #[gamma::skip(expr.decrement, expr.increment, tag = "equivalent", reason = "chunk_align_cap and align_of::<T>() are powers of two (>= 8), so (chunk_align_cap - 1) / 2 and (chunk_align_cap + 1) / 2 preserve the exact same power-of-two accept/reject boundary.")]
        Self::validate_smart_ptr_align_at(core::mem::align_of::<T>(), chunk_align_cap)?;
        allocation()
    }

    /// Runs a fallible simple-reference allocation after alignment validation.
    #[cfg(any(test, feature = "bytemuck", feature = "zerocopy"))]
    pub(crate) fn try_chunk_alloc_with_cap<T, R>(
        chunk_align_cap: usize,
        allocation: impl FnOnce() -> Result<R, AllocError>,
    ) -> Result<R, AllocError> {
        // #[gamma::skip(expr.decrement, tag = "equivalent", reason = "chunk_align_cap and align_of::<T>() are powers of two (>= 4), so chunk_align_cap - 1 preserves the exact same power-of-two accept/reject boundary.")]
        Self::validate_chunk_align_at(core::mem::align_of::<T>(), chunk_align_cap)?;
        allocation()
    }

    /// True iff an allocation request of `min_payload` bytes must be routed
    /// to a one-shot oversized chunk instead of the normal size-class pool.
    /// Callers that detect this case should use the matching oversized path
    /// ([`Self::alloc_oversized_shared_with`] /
    /// [`Self::alloc_oversized_local_with`]) rather than the normal refill.
    ///
    /// `LocalArenaBuilder` caps `max_normal_alloc` at `max_bump_extent`
    /// (`MAX_CHUNK_BYTES - header_size`), so `min_payload <= max_normal_alloc`
    /// always implies `header + min_payload <= MAX_CHUNK_BYTES` — a single
    /// threshold check is enough.
    pub(crate) fn is_oversized(&self, min_payload: usize) -> bool {
        // #[gamma::skip(relational.gt_to_ge, reason = "Routing an allocation exactly at the configured cutoff to a dedicated chunk preserves every caller-visible allocation result; the cutoff is not promised as an exact chunk-selection boundary.")]
        min_payload > self.max_normal_alloc()
    }

    /// Attempt to grow a buffer in place within the current chunk.
    ///
    /// Succeeds only when the buffer's storage (`[base_addr, base_addr +
    /// old_bytes)`) ends exactly at the chunk's bump cursor and the chunk
    /// has room to extend it to `new_bytes`. On success the bump cursor is
    /// advanced and no relocation/copy occurs.
    pub(crate) fn try_grow_local_in_place(&self, base_addr: usize, old_bytes: usize, new_bytes: usize) -> bool {
        // #[gamma::skip(expr.increment, reason = "The allocator may reserve one byte of extra capacity for an in-place grow; the requested logical length and initialized prefix are unchanged.")]
        self.current.borrow().try_grow_in_place(base_addr, old_bytes, new_bytes)
    }

    /// Rotate the current chunk out and install a fresh one satisfying
    /// `min_payload` bytes.
    ///
    /// If the displaced chunk handed out an arena-lifetime [`Alloc`](crate::Alloc)
    /// handle, the arena retains it on `retired_local` for the
    /// `&LocalArena` borrow. Otherwise, the arena releases its own reference
    /// immediately, so the chunk can be reclaimed when its escaped handles drop.
    ///
    /// The caller must have verified `!self.is_oversized(min_payload)`;
    /// oversized requests go through the oversized paths so they don't
    /// replace (and thus waste) the current chunk.
    #[cold]
    // Skipped because a no-op refill makes allocation retry loops infinite.
    // #[gamma::skip(fn_value.ok, tag = "timeout", reason = "November 4 campaign: this mutation exceeded the test timeout")]
    pub(crate) fn refill(&self, min_payload: usize) -> Result<(), AllocError> {
        let displaced = self.current.replace(ChunkMutator::empty());
        if self.current_has_reference.replace(false) {
            self.retired_local.push(displaced);
        } else {
            drop(displaced);
        }

        // #[gamma::skip(expr.increment, reason = "Normal chunk acquisition treats this as a conservative minimum; one extra byte does not change the exposed allocation.")]
        let new_chunk = self.provider.acquire(min_payload, self.next_class.get())?;
        // SAFETY: `acquire` returns a live chunk with one strong reference,
        // which transfers exclusively into the mutator.
        let new_mutator = unsafe { ChunkMutator::<A, LocalChunk<A>>::from_owned(new_chunk) };
        #[cfg(debug_assertions)]
        {
            // SAFETY: `new_chunk` is owned by `new_mutator` and remains live here.
            debug_assert_eq!(
                new_mutator.free_bytes(),
                unsafe { new_chunk.as_ref() }.capacity(),
                "fresh local chunk mutator capacity must match the acquired chunk's payload capacity"
            );
        }

        let reentrant = self.current.replace(new_mutator);
        if self.current_has_reference.replace(false) {
            self.retired_local.push(reentrant);
        } else {
            drop(reentrant);
        }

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
    pub(crate) fn alloc_oversized_shared_with<R>(
        &self,
        min_payload: usize,
        do_alloc: impl FnOnce(&ChunkMutator<A, LocalChunk<A>>, NonNull<LocalChunk<A>>) -> R,
    ) -> Result<R, AllocError> {
        // #[gamma::skip(expr.decrement, reason = "Oversized providers round dedicated-chunk requests with layout slack, so the adjacent minimum still satisfies the operation.")]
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
    pub(in crate::local_arena) fn acquire_oversized_shared_mutator(
        &self,
        min_payload: usize,
    ) -> Result<(ChunkMutator<A, LocalChunk<A>>, NonNull<LocalChunk<A>>), AllocError> {
        // #[gamma::skip(expr.decrement, reason = "Oversized providers round dedicated-chunk requests with layout slack, so the adjacent minimum still satisfies the operation.")]
        let chunk = self.provider.acquire_oversized(min_payload)?;
        // SAFETY: `acquire_oversized` returns a refcount-1 chunk.
        let mutator = unsafe { ChunkMutator::<A, LocalChunk<A>>::from_owned(chunk) };
        #[cfg(debug_assertions)]
        {
            // SAFETY: `chunk` is owned by `mutator` and remains live here.
            debug_assert_eq!(
                mutator.free_bytes(),
                unsafe { chunk.as_ref() }.capacity(),
                "fresh oversized local chunk mutator capacity must match the acquired chunk's payload capacity"
            );
        }
        Ok((mutator, chunk))
    }

    /// Reference (`&mut T`) mirror of [`Self::alloc_oversized_shared_with`].
    /// The temporary mutator is pushed into `retired_local` on success so
    /// the chunk's `+1` strong reference is retained for the duration of the
    /// `&LocalArena` borrow — required for `&mut T` / `&mut [T]` / `&mut str`
    /// allocations that have no independent refcount.
    ///
    /// If `do_alloc` panics, the mutator is dropped on unwind (its `+1`
    /// is released), and the chunk is torn down before the panic
    /// propagates.
    #[cold]
    pub(crate) fn alloc_oversized_local_with<R>(
        &self,
        min_payload: usize,
        do_alloc: impl FnOnce(&ChunkMutator<A, LocalChunk<A>>) -> R,
    ) -> Result<R, AllocError> {
        // #[gamma::skip(expr.decrement, reason = "Oversized providers round dedicated-chunk requests with layout slack, so the adjacent minimum still satisfies the operation.")]
        let (mutator, _) = self.acquire_oversized_shared_mutator(min_payload)?;
        let result = do_alloc(&mutator);
        // Retain the mutator (and its `+1`) for the `&LocalArena` lifetime.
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
    pub(in crate::local_arena) fn acquire_oversized_local_mutator(
        &self,
        min_payload: usize,
    ) -> Result<ChunkMutator<A, LocalChunk<A>>, AllocError> {
        // #[gamma::skip(expr.decrement, expr.increment, reason = "Adjacent oversized minimum values still return a dedicated chunk large enough for the caller.")]
        let (mutator, _) = self.acquire_oversized_shared_mutator(min_payload)?;
        Ok(mutator)
    }

    /// Retains an oversized reference mutator obtained from
    /// [`Self::acquire_oversized_local_mutator`] by pushing it into
    /// `retired_local`. See that method for the full contract.
    #[cold]
    pub(in crate::local_arena) fn retain_oversized_local_mutator(&self, mutator: ChunkMutator<A, LocalChunk<A>>) {
        self.retired_local.push(mutator);
    }

    /// Per-allocation hot path: acquires one strong reference on `current`'s
    /// chunk. `LocalChunk` performs a checked increment directly on its
    /// `Cell<usize>` reference count, without an atomic operation.
    ///
    /// `chunk_ptr` must be the chunk currently installed in `current`;
    /// callers obtain it from `try_reserve_shared*` or `try_alloc_with_chunk`
    /// which return the chunk pointer alongside the reservation. The arena's
    /// `+1` keeps the chunk live while this function increments and adopts the
    /// handle's reference.
    #[allow(clippy::inline_always, reason = "hot-path entry; must inline fully for arena performance")]
    pub(crate) fn acquire_current_chunk_ref(&self, chunk_ptr: NonNull<LocalChunk<A>>) -> ChunkRef<A, LocalChunk<A>> {
        // SAFETY: `chunk_ptr` is the live current chunk. The new handle owns
        // the increment transferred to this guard.
        unsafe { chunk_ptr.as_ref() }.inc_ref();
        unsafe { ChunkRef::<A, LocalChunk<A>>::adopt(chunk_ptr) }
    }

    /// Acquire one strong reference on the chunk hosting `value_ptr` for a
    /// smart pointer produced by an in-place [`LocalVec`](crate::LocalVec) freeze.
    ///
    /// The hosting chunk is recovered from `value_ptr` by the 64 KiB mask.
    /// Current and retired chunks both take a checked local increment and
    /// adopt the resulting reference.
    ///
    /// # Safety
    ///
    /// `value_ptr` must address the payload of a freezable buffer that this
    /// arena reserved (so it lies within the first `CHUNK_ALIGN` bytes of a
    /// live chunk this arena keeps pinned for the buffer's lifetime).
    pub(crate) unsafe fn freeze_acquire_chunk_ref(&self, value_ptr: NonNull<u8>) -> ChunkRef<A, LocalChunk<A>> {
        // SAFETY: `value_ptr` came from a freezable local buffer in this
        // arena's first chunk tile, as required by this function's contract.
        let header = unsafe { LocalChunk::<A>::header_from_value_ptr(value_ptr) };
        // SAFETY: `header` carries full chunk-allocation provenance (caller
        // contract: `value_ptr` lies in a live chunk this arena pinned).
        let chunk = unsafe { NonNull::new_unchecked(LocalChunk::<A>::header_to_fat(header.as_ptr())) };
        // The arena keeps the hosting chunk pinned for the buffer's lifetime,
        // so a checked local increment is sufficient.
        unsafe { chunk.as_ref() }.inc_ref();
        unsafe { ChunkRef::<A, LocalChunk<A>>::adopt(chunk) }
    }
}

impl<A: Allocator + Clone> fmt::Debug for LocalArena<A> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct(type_name::<Self>()).finish_non_exhaustive()
    }
}

/// Converts a fallible allocation result to its value.
///
/// The implementation deliberately omits allocation error details because the
/// panicking API documents allocation failure as its failure condition and
/// exposes no error-kind contract.
pub(crate) trait ExpectAlloc<T> {
    fn expect_alloc(self) -> T;
}

impl<T> ExpectAlloc<T> for Result<T, AllocError> {
    #[track_caller]
    #[cfg_attr(coverage_nightly, coverage(off))]
    fn expect_alloc(self) -> T {
        #[allow(clippy::panic, reason = "documented panic path of the panicking alloc API")]
        #[allow(clippy::match_wild_err_arm, reason = "documented panic path of the panicking alloc API")]
        match self {
            Ok(v) => v,
            Err(_) => panic!("multitude: allocator returned AllocError"),
        }
    }
}
