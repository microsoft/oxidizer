// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

// Parallel family: keep this router in parity with `local_multi_pool.rs` using
// the checklist in `docs/IMPLEMENTATION.md`, "Parallel-family parity matrix &
// maintenance checklist".

//! A pool for values of any type.
//!
//! The router that maps a value's layout to the [`LayoutPool`] serving it, and
//! the allocation surface layered on top of it. See
//! `docs/design/multi-pool.md` for the user-visible model and
//! `docs/implementation/multi-pool.md` for the reentrancy ordering the cold
//! path follows.

#![expect(
    clippy::multiple_unsafe_ops_per_block,
    reason = "directory lookup and publication take tightly coupled borrows under the single allocator-thread precondition and the pool-before-key invariant; splitting them would repeat the same proof without adding clarity"
)]

use alloc::vec::Vec;
use core::alloc::Layout;
use core::any::type_name;
use core::cell::UnsafeCell;
use core::fmt;
use core::mem::MaybeUninit;
use core::pin::Pin;

use allocator_api2::alloc::{Allocator, Global};

#[cfg(any(test, feature = "stats"))]
use crate::PoolStats;
use crate::atomic::AtomicU32;
use crate::directory::{self, Displaced};
use crate::layout_pool::{LayoutPool, LayoutPoolRef};
use crate::pool::{AtomicCore, PoolCoreOps, allocation_failed, occupy_borrowed};
use crate::slot::{MAX_CHUNK_SIZE_SLOTS, SlotCell};
use crate::{Alloc, AllocError, Arc, Box, MultiPoolBuilder, Rc};

#[cfg(test)]
mod reservation_tests {
    use core::cell::Cell;
    use core::ptr::NonNull;

    use super::*;

    #[test]
    fn first_reservation_failure_does_not_reserve_or_inspect_the_layout_directory() {
        let result = route_try_reserve_one_with(
            || Err::<(), _>(AllocError::ALLOCATOR_FAILED),
            || panic!("the layout directory must not be reserved after the pool reservation fails"),
            || panic!("failed reservation must not inspect either directory"),
        );
        assert_eq!(result, Err::<((), ()), _>(AllocError::ALLOCATOR_FAILED));
    }

    #[test]
    fn directory_reservation_propagates_the_second_failure_without_taking_a_snapshot() {
        let pool_calls = Cell::new(0);
        let result = route_try_reserve_one_with(
            || {
                pool_calls.set(pool_calls.get() + 1);
                Ok(31)
            },
            || Err::<(), _>(AllocError::ALLOCATOR_FAILED),
            || panic!("a failed reservation cannot proceed to directory inspection"),
        );
        assert_eq!(result, Err(AllocError::ALLOCATOR_FAILED));
        assert_eq!(pool_calls.get(), 1);
    }

    #[test]
    fn directory_reservation_retries_when_only_the_layout_directory_lost_its_room() {
        let pool_calls = Cell::new(0);
        let layout_calls = Cell::new(0);
        let snapshots = Cell::new(0);
        let result = route_try_reserve_one_with(
            || {
                pool_calls.set(pool_calls.get() + 1);
                Ok(pool_calls.get())
            },
            || {
                layout_calls.set(layout_calls.get() + 1);
                Ok(layout_calls.get())
            },
            || {
                snapshots.set(snapshots.get() + 1);
                (snapshots.get(), true, snapshots.get() == 3)
            },
        );
        assert_eq!(result, Ok((3, 3)));
        assert_eq!(pool_calls.get(), 3);
        assert_eq!(layout_calls.get(), 3);
        assert_eq!(snapshots.get(), 3);
    }

    #[test]
    #[cfg(debug_assertions)]
    #[should_panic(expected = "reservation retried without an intervening install")]
    fn directory_reservation_rejects_repeated_retries_without_progress() {
        // The repeated count violates the progress check. The last row lets the
        // attempt finish if that check is missing.
        let mut snapshots = [(1, true, false), (1, true, false), (2, true, true)].into_iter();
        let _result = route_try_reserve_one_with(|| Ok(()), || Ok(()), || snapshots.next().unwrap());
    }

    #[test]
    fn reached_layout_cap_rejects_before_cloning_the_user_allocator() {
        struct Counted<'a>(&'a Cell<usize>);

        impl Clone for Counted<'_> {
            fn clone(&self) -> Self {
                self.0.set(self.0.get() + 1);
                Self(self.0)
            }
        }

        // SAFETY: allocation and deallocation use the same Global allocator and unchanged layouts.
        unsafe impl Allocator for Counted<'_> {
            fn allocate(&self, layout: Layout) -> Result<NonNull<[u8]>, allocator_api2::alloc::AllocError> {
                Global.allocate(layout)
            }

            unsafe fn deallocate(&self, ptr: NonNull<u8>, layout: Layout) {
                // SAFETY: the caller provides the unchanged allocation and layout returned by Global.
                unsafe { Global.deallocate(ptr, layout) };
            }
        }

        let clones = Cell::new(0);
        let pool = MultiPool::builder().allocator(Counted(&clones)).max_layouts(0).build();
        let before = clones.get();
        assert!(matches!(pool.try_alloc(73u8), Err(AllocError::CAPACITY_EXHAUSTED)));
        assert_eq!(clones.get(), before);
    }

    #[test]
    fn route_directory_reports_room_for_both_reservations() {
        let dir = RouteDirectory::<Global, AtomicCore>::new();
        assert!(!dir.pool_has_room());
        assert!(!dir.layout_has_room());

        let _pool_reservation = dir.reserve_pool().unwrap();
        assert!(dir.pool_has_room());
        assert!(!dir.layout_has_room());

        let dir = RouteDirectory::<Global, AtomicCore>::new();
        let _layout_reservation = dir.reserve_layout().unwrap();
        assert!(!dir.pool_has_room());
        assert!(dir.layout_has_room());

        let _pool_reservation = dir.reserve_pool().unwrap();
        assert!(dir.pool_has_room());
        assert!(dir.layout_has_room());
    }

    #[test]
    fn unrepresentable_layout_has_no_routing_pool_or_sizing() {
        let pool = MultiPool::<Global>::new();
        // This layout fits `Layout` but cannot also carry slot metadata.
        let unrepresentable = Layout::from_size_align(isize::MAX as usize - 1, 1).unwrap();

        assert!(matches!(
            route_pool_for_layout(&pool.directory, &pool.config, &pool.allocator, unrepresentable),
            Err(AllocError::UNREPRESENTABLE_LAYOUT)
        ));
        assert!(!route_with_layout(&pool.directory, unrepresentable, |_| true, || false));
        assert_eq!(
            route_sizing_for_layout(&pool.directory, &pool.config, unrepresentable),
            LayoutSizing::default()
        );
    }
}

/// Chunk sizing shared by every layout pool a [`MultiPool`] creates.
///
/// A byte target lets layouts of very different sizes commit comparable memory
/// per growth step; a fixed slot count gives every layout equal increments of
/// capacity. Ref: docs/design/multi-pool.md, "Sizing chunks by bytes".
#[derive(Clone, Copy, Debug)]
pub(crate) enum ChunkSizing {
    /// Each layout pool takes as many slots as fit in this many bytes.
    Bytes(usize),
    /// Every layout pool starts from this slot count.
    Slots(u32),
}

impl ChunkSizing {
    /// Validates this caller request for use by a routed pool.
    ///
    /// Per-layout clamp logic intentionally happens later, because each
    /// layout has different slot geometry. This boundary checks only request
    /// policy shared by routed pool builders.
    pub(crate) fn validate(self) -> ValidatedChunkSizing {
        match self {
            Self::Bytes(bytes) => assert!(bytes >= 1, "chunk_bytes must be >= 1"),
            Self::Slots(slots) => {
                assert!(slots >= 1, "chunk_size must be >= 1");
                assert!(
                    slots <= MAX_CHUNK_SIZE_SLOTS,
                    "chunk_size exceeds the largest slot count with a representable next power of two"
                );
            }
        }
        ValidatedChunkSizing(self)
    }

    /// Slots per chunk for a layout of `stride` bytes, before the layout pool
    /// applies its own overflow clamp.
    ///
    /// A chunk always holds at least one slot, so a value larger than the byte
    /// target on its own gets a chunk sized by the value.
    /// Ref: docs/design/multi-pool.md, "Bounding growth".
    pub(crate) fn slots_for(self, stride: usize) -> u32 {
        match self {
            Self::Bytes(target) => {
                // #[gamma::skip(literal.int_decrement, literal.int_increment, reason = "All callers supply a geometry stride containing two u32 metadata words, so stride is at least eight.")]
                let slots = target / stride.max(1);
                // #[gamma::skip(expr.decrement, reason = "Both fallback values exceed MAX_CHUNK_SIZE_SLOTS and are reduced to that same upper clamp.")]
                let slots = u32::try_from(slots).unwrap_or(u32::MAX).clamp(1, MAX_CHUNK_SIZE_SLOTS);
                // Rounding down keeps the chunk within the byte target. Chunk
                // sizes stay powers of two so that slot addressing remains
                // shift-and-mask arithmetic.
                1 << (u32::BITS - 1 - slots.leading_zeros())
            }
            Self::Slots(slots) => slots,
        }
    }
}

/// Chunk sizing that passed routed-builder request validation.
#[derive(Clone, Copy, Debug)]
pub(crate) struct ValidatedChunkSizing(ChunkSizing);

impl ValidatedChunkSizing {
    pub(crate) fn slots_for(self, stride: usize) -> u32 {
        self.0.slots_for(stride)
    }
}

/// Default byte target for a routed layout pool.
///
/// The value keeps small-value chunks near a page while retaining several
/// kilobyte-scale values in each chunk.
pub(crate) const DEFAULT_CHUNK_BYTES: usize = 4096;

/// Effective per-layout chunk dimensions resolved by a routed pool.
///
/// Named fields keep slot count distinct from chunk count at the internal
/// sizing boundary.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct LayoutSizing {
    pub(crate) chunk_size: u32,
    pub(crate) max_chunks: u32,
}

/// An object pool that accepts values of any type.
///
/// One pool object backs a heterogeneous working set: the type parameter
/// travels with the allocation rather than with the pool. Values are routed to
/// the internal pool serving their slot geometry, so each occupies the same
/// space it would in a pool dedicated to that one type — sizes are never
/// rounded up to share a size class.
///
/// Allocation hands back an owned or shared handle, either detachable or bound
/// to the pool's borrow. Each keeps its value at a stable address for as
/// long as it lives and is one pointer wide for a sized value; the detachable
/// handles also coerce to trait objects and slices. A detached handle recovers
/// its backing pool when it is dropped.
///
/// A multi pool is `Send` when its allocator is, and is not `Sync`: one thread
/// allocates at a time, while frees may happen anywhere. Values of types with
/// different thread affinities may share one pool, because the pool owns no
/// values — each handle carries its own bound.
///
/// # Exhaustion and allocator failure
///
/// Capacity exhaustion covers three cases: a layout pool cannot grow further,
/// an unseen layout reaches the layout-directory cap, or widening a requested
/// layout for slot metadata cannot be represented on the target. Configured
/// caps cannot resolve the last case. A representable layout that later needs
/// an unrepresentable one-slot chunk is instead an allocator failure, as are
/// failures to allocate chunk or pool metadata. The `alloc_*` methods panic in
/// either case; the `try_alloc_*` methods report an [`AllocError`]. "Full"
/// below always means capacity exhaustion alone; "allocation failed" covers
/// either cause.
///
/// ```
/// use plurality::MultiPool;
///
/// let pool = MultiPool::new();
/// let widget = pool.alloc_box(42_u64);
/// let name = pool.alloc_box(String::from("hello"));
/// assert_eq!(*widget, 42);
/// assert_eq!(&*name, "hello");
/// assert_eq!(pool.layouts(), 2);
/// ```
// Ref: docs/design/multi-pool.md, "Exact sizes, no size classes".
pub struct MultiPool<A: Allocator + Clone = Global> {
    directory: RouteDirectory<A, AtomicCore>,
    config: RouterConfig,
    allocator: A,
}

// SAFETY: all cross-thread state is atomic; the two directory vectors are
// touched only on the allocation path, which `!Sync` confines to one thread at
// a time; and the pool object owns no values, so a thread that receives one has
// no route to a value another thread placed in it — it can only draw free
// slots, which hold nothing live. Thread mobility for values is carried by the
// handles, each of which imposes its own bound.
// Ref: docs/DESIGN.md, invariant 7.
unsafe impl<A: Allocator + Clone + Send> Send for MultiPool<A> {}

impl<A: Allocator + Clone + core::panic::RefUnwindSafe> core::panic::RefUnwindSafe for MultiPool<A> {}
impl<A: Allocator + Clone + core::panic::RefUnwindSafe> core::panic::UnwindSafe for MultiPool<A> {}

impl MultiPool<Global> {
    /// Creates a multi pool with the default chunk sizing and unbounded growth.
    #[must_use]
    pub fn new() -> Self {
        MultiPoolBuilder::new().build()
    }

    /// Starts a [`MultiPoolBuilder`].
    #[must_use]
    pub fn builder() -> MultiPoolBuilder<Global> {
        MultiPoolBuilder::new()
    }
}

impl Default for MultiPool<Global> {
    fn default() -> Self {
        Self::new()
    }
}

impl<A: Allocator + Clone> fmt::Debug for MultiPool<A> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct(type_name::<Self>())
            .field("layouts", &self.layouts())
            .field("max_layouts", &self.config.max_layouts)
            .field("chunks_allocated", &self.chunks_allocated())
            .field("len", &self.len())
            .finish_non_exhaustive()
    }
}

impl<A: Allocator + Clone> MultiPool<A> {
    pub(crate) fn from_parts(sizing: ValidatedChunkSizing, max_chunks: Option<u32>, max_layouts: Option<usize>, allocator: A) -> Self {
        Self {
            directory: RouteDirectory::new(),
            config: RouterConfig::new(sizing, max_chunks, max_layouts),
            allocator,
        }
    }

    /// Runs `f` over the pool serving `T`, creating it on first sight.
    ///
    /// Every allocation entry point funnels through here, so the router's
    /// ordering discipline is stated once.
    ///
    /// Inlined unconditionally: left to its own judgment the compiler emits
    /// this helper out of line, and the resulting call frame, argument setup,
    /// `Result` returned through memory and second copy of the payload into the
    /// closure's slot cost more than everything the helper does. The typed path
    /// does not route and is unaffected. The price is code size, since the
    /// directory scan is replicated per entry point per element type.
    /// Ref: docs/implementation/performance.md, "Attributing the routing cost".
    #[expect(
        clippy::inline_always,
        reason = "measured: out of line, the call costs more than the routing it wraps"
    )]
    #[inline(always)]
    fn with_pool<'router, T, R>(
        &'router self,
        f: impl FnOnce(LayoutPoolRef<'router, A, AtomicCore>) -> Result<R, AllocError>,
    ) -> Result<R, AllocError> {
        route_with_pool::<T, R, A, AtomicCore>(&self.directory, &self.config, &self.allocator, f)
    }

    /// Number of internal layout pools the pool has created.
    ///
    /// Types of identical size and alignment share one layout pool, as do types
    /// whose alignments differ only below the width of the slot metadata.
    // Ref: docs/design/multi-pool.md, "Exact sizes, no size classes".
    #[must_use]
    pub fn layouts(&self) -> usize {
        self.directory.len()
    }

    /// The cap on internal layout pools, if any.
    #[must_use]
    pub fn max_layouts(&self) -> Option<usize> {
        self.config.max_layouts
    }

    /// Runs `f` over every layout pool, summing the results.
    ///
    /// Each view is copied out before `f` runs, so no directory borrow is live
    /// while `f` executes. Aggregate queries cost time proportional to the
    /// number of layout pools.
    fn sum_pools<'router>(&'router self, f: fn(LayoutPoolRef<'router, A, AtomicCore>) -> u64) -> u64 {
        route_sum_pools(&self.directory, f)
    }

    /// Live detached allocations (`Box`/`Arc`/`Rc`) across every layout.
    ///
    /// Lifetime-bound [`Alloc`](crate::Alloc) handles are **not** counted. A
    /// sum of independently read counters may describe a state the pool was
    /// never in; this is a reporting instrument, not a control-flow input.
    #[must_use]
    pub fn len(&self) -> u64 {
        self.sum_pools(LayoutPoolRef::len)
    }

    /// `true` if no detached allocation is live (see [`len`](Self::len)).
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Chunks held across every layout.
    #[must_use]
    pub fn chunks_allocated(&self) -> u64 {
        self.sum_pools(|pool| u64::from(pool.chunks_allocated()))
    }

    /// Total slots across every allocated chunk of every layout.
    #[must_use]
    pub fn capacity(&self) -> u64 {
        self.sum_pools(|pool| u64::from(pool.chunks_allocated()) * u64::from(pool.chunk_size()))
    }

    /// Effective slots per chunk in force for `T`'s layout.
    ///
    /// Reports the value the pool will actually use, after clamping. Never
    /// creates a layout pool. Zero for a layout too large to pool at all.
    #[must_use]
    pub fn chunk_size_of<T>(&self) -> u32 {
        self.sizing_of::<T>().chunk_size
    }

    /// Effective chunk cap in force for `T`'s layout, after clamping. Zero for
    /// a layout too large to pool at all.
    #[must_use]
    pub fn max_chunks_of<T>(&self) -> u32 {
        self.sizing_of::<T>().max_chunks
    }

    /// Chunks held for `T`'s layout. Zero for an unseen layout.
    #[must_use]
    pub fn chunks_allocated_of<T>(&self) -> u32 {
        self.with_layout_of::<T, _>(LayoutPoolRef::chunks_allocated, || 0)
    }

    /// Live detached allocations of `T`'s layout. Zero for an unseen layout.
    #[must_use]
    pub fn len_of<T>(&self) -> u64 {
        self.with_layout_of::<T, _>(LayoutPoolRef::len, || 0)
    }

    /// Total slots across allocated chunks of `T`'s layout.
    #[must_use]
    pub fn capacity_of<T>(&self) -> u64 {
        self.with_layout_of::<T, _>(|pool| u64::from(pool.chunks_allocated()) * u64::from(pool.chunk_size()), || 0)
    }

    /// Returns the effective slot ceiling for `T`'s layout.
    ///
    /// This is [`chunk_size_of::<T>()`](Self::chunk_size_of) multiplied by
    /// [`max_chunks_of::<T>()`](Self::max_chunks_of), after clamping. When
    /// `max_chunks` is omitted, it is the layout's addressable slot ceiling.
    /// Unlike [`Pool::max_capacity`](crate::Pool::max_capacity), this method
    /// therefore never returns an unbounded value. It returns zero for an
    /// unrepresentable layout and never creates a layout pool; a positive
    /// result does not consult `max_layouts` and does not guarantee that an
    /// unseen layout can be installed.
    #[must_use]
    pub fn max_capacity_of<T>(&self) -> u64 {
        let sizing = self.sizing_of::<T>();
        u64::from(sizing.max_chunks) * u64::from(sizing.chunk_size)
    }

    /// Returns available allocated slots for `T`'s routed layout.
    ///
    /// Unseen layouts and layouts that cannot be pooled return zero without
    /// creating a layout pool. The result saturates at zero and is approximate under concurrent
    /// frees, matching [`Pool::available`](crate::Pool::available). Detached
    /// allocations of every value type routed to the same layout contribute to
    /// the count. Lifetime-bound [`Alloc`] handles can occupy slots included in
    /// the result, so a positive result does not guarantee that another
    /// allocation fits.
    #[must_use]
    pub fn available_of<T>(&self) -> u64 {
        self.with_layout_of::<T, _>(
            |pool| {
                let capacity = u64::from(pool.chunks_allocated()) * u64::from(pool.chunk_size());
                capacity.saturating_sub(pool.len())
            },
            || 0,
        )
    }

    /// Lifetime totals summed across every layout pool.
    ///
    /// ```
    /// # fn main() {
    /// # #[cfg(feature = "stats")] {
    /// use plurality::MultiPool;
    ///
    /// let pool = MultiPool::new();
    /// assert_eq!(pool.stats().total_chunks_allocated, 0);
    ///
    /// let _a = pool.alloc_box(7_u64);
    /// let _b = pool.alloc_box([0_u8; 128]);
    /// let stats = pool.stats();
    /// assert_eq!(stats.total_chunks_allocated, 2);
    /// assert!(stats.total_bytes_allocated > 0);
    /// # }
    /// # }
    /// ```
    #[cfg(any(test, feature = "stats"))]
    #[cfg_attr(docsrs, doc(cfg(feature = "stats")))]
    #[must_use]
    pub fn stats(&self) -> PoolStats {
        PoolStats {
            total_chunks_allocated: self.sum_pools(|pool| u64::from(pool.chunks_allocated())),
            total_bytes_allocated: self.sum_pools(LayoutPoolRef::bytes_allocated),
        }
    }

    /// Applies `found` to the pool serving `T`, or evaluates `absent` when the
    /// layout has not been seen. Never creates a layout pool.
    ///
    /// The view is copied out before `found` runs, so neither closure executes
    /// while a directory borrow is live.
    fn with_layout_of<'router, T, R>(
        &'router self,
        found: impl FnOnce(LayoutPoolRef<'router, A, AtomicCore>) -> R,
        absent: impl FnOnce() -> R,
    ) -> R {
        route_with_layout(&self.directory, Layout::new::<T>(), found, absent)
    }

    /// Resolves `T`'s sizing through one router lookup.
    fn sizing_of<T>(&self) -> LayoutSizing {
        route_sizing_for_layout(&self.directory, &self.config, Layout::new::<T>())
    }

    //
    // Every entry point below moves its value — or its construction closure —
    // into the routing closure, so a request the router rejects drops what it
    // was given only after every directory borrow has been released. Dropping
    // it may itself allocate from this pool.

    /// Allocates `value` and returns a unique [`Box`].
    ///
    /// # Panics
    /// Panics for capacity exhaustion or allocator failure. An unrepresentable
    /// routing layout is capacity exhaustion; failure while obtaining chunk or
    /// metadata memory is allocator failure.
    ///
    /// ```
    /// use plurality::MultiPool;
    ///
    /// let pool = MultiPool::new();
    /// let value = pool.alloc_box([1_u8, 2, 3]);
    /// assert_eq!(*value, [1, 2, 3]);
    /// ```
    #[inline]
    pub fn alloc_box<T>(&self, value: T) -> Box<T, A> {
        match self.try_alloc_box(value) {
            Ok(b) => b,
            Err(err) => allocation_failed(err),
        }
    }

    /// Allocates a value produced by `f` and returns a unique [`Box`]. `f` is
    /// not called if allocation fails.
    ///
    /// # Panics
    /// Panics for capacity exhaustion or allocator failure. An unrepresentable
    /// routing layout is capacity exhaustion; failure while obtaining chunk or
    /// metadata memory is allocator failure.
    #[inline]
    pub fn alloc_box_with<T, F: FnOnce() -> T>(&self, f: F) -> Box<T, A> {
        match self.try_alloc_box_with(f) {
            Ok(b) => b,
            Err(err) => allocation_failed(err),
        }
    }

    /// Fallible [`alloc_box`](Self::alloc_box).
    ///
    /// # Errors
    /// Returns [`AllocError`] for capacity exhaustion or allocator failure. An
    /// unrepresentable routing layout is capacity exhaustion; failure while
    /// obtaining chunk or metadata memory is allocator failure. Rejected values
    /// are dropped, and `_with` closures are not called.
    #[inline]
    pub fn try_alloc_box<T>(&self, value: T) -> Result<Box<T, A>, AllocError> {
        self.with_pool::<T, _>(|pool| {
            // SAFETY: the router selected `pool` for `Layout::new::<T>()`,
            // which is `alloc_slot`'s precondition.
            let slot = unsafe { pool.alloc_slot::<T>() }?;
            // SAFETY: `slot` was just popped and is owned exclusively here.
            unsafe { pool.core().occupy_box(slot, value) };
            // SAFETY: the slot is exclusively claimed and initialized, and
            // `occupy_box` installed its detached pool claim. The selected
            // layout pool has this `MultiPool`'s allocator type `A`.
            Ok(unsafe { Box::from_slot(slot) })
        })
    }

    /// Fallible [`alloc_box_with`](Self::alloc_box_with).
    ///
    /// # Errors
    /// Returns [`AllocError`] for capacity exhaustion or allocator failure. An
    /// unrepresentable routing layout is capacity exhaustion; failure while
    /// obtaining chunk or metadata memory is allocator failure. Rejected values
    /// are dropped, and `_with` closures are not called.
    #[inline]
    pub fn try_alloc_box_with<T, F: FnOnce() -> T>(&self, f: F) -> Result<Box<T, A>, AllocError> {
        let mut uninit = self.try_alloc_uninit_box::<T>()?;
        // RAII `uninit` frees the slot if `f()` panics, so no capacity leak.
        uninit.write_value(f());
        // SAFETY: the value was just written.
        Ok(unsafe { uninit.assume_init() })
    }

    /// Allocates `value` and returns a shared [`Arc`].
    ///
    /// # Panics
    /// Panics for capacity exhaustion or allocator failure. An unrepresentable
    /// routing layout is capacity exhaustion; failure while obtaining chunk or
    /// metadata memory is allocator failure.
    #[inline]
    pub fn alloc_arc<T>(&self, value: T) -> Arc<T, A>
    where
        T: Send + Sync,
    {
        match self.try_alloc_arc(value) {
            Ok(a) => a,
            Err(err) => allocation_failed(err),
        }
    }

    /// Allocates a value produced by `f` and returns a shared [`Arc`].
    ///
    /// # Panics
    /// Panics for capacity exhaustion or allocator failure. An unrepresentable
    /// routing layout is capacity exhaustion; failure while obtaining chunk or
    /// metadata memory is allocator failure.
    #[inline]
    pub fn alloc_arc_with<T, F: FnOnce() -> T>(&self, f: F) -> Arc<T, A>
    where
        T: Send + Sync,
    {
        match self.try_alloc_arc_with(f) {
            Ok(a) => a,
            Err(err) => allocation_failed(err),
        }
    }

    /// Fallible [`alloc_arc`](Self::alloc_arc).
    ///
    /// # Errors
    /// Returns [`AllocError`] for capacity exhaustion or allocator failure. An
    /// unrepresentable routing layout is capacity exhaustion; failure while
    /// obtaining chunk or metadata memory is allocator failure. Rejected values
    /// are dropped, and `_with` closures are not called.
    #[inline]
    pub fn try_alloc_arc<T>(&self, value: T) -> Result<Arc<T, A>, AllocError>
    where
        T: Send + Sync,
    {
        self.with_pool::<T, _>(|pool| {
            // SAFETY: the router selected `pool` for `Layout::new::<T>()`,
            // which is `alloc_slot`'s precondition.
            let slot = unsafe { pool.alloc_slot::<T>() }?;
            // SAFETY: `slot` was just popped and is owned exclusively here.
            unsafe { pool.core().occupy(slot, value) };
            // SAFETY: the slot is exclusively claimed, initialized, and
            // carries one atomic slot count and one detached pool claim. The
            // selected layout pool has this `MultiPool`'s allocator type `A`.
            Ok(unsafe { Arc::from_slot(slot) })
        })
    }

    /// Fallible [`alloc_arc_with`](Self::alloc_arc_with).
    ///
    /// # Errors
    /// Returns [`AllocError`] for capacity exhaustion or allocator failure. An
    /// unrepresentable routing layout is capacity exhaustion; failure while
    /// obtaining chunk or metadata memory is allocator failure. Rejected values
    /// are dropped, and `_with` closures are not called.
    #[inline]
    pub fn try_alloc_arc_with<T, F: FnOnce() -> T>(&self, f: F) -> Result<Arc<T, A>, AllocError>
    where
        T: Send + Sync,
    {
        let mut uninit = self.try_alloc_uninit_arc::<T>()?;
        // RAII `uninit` frees the slot if `f()` panics, so no capacity leak.
        // SAFETY: the freshly allocated `Arc` has reference count one and has
        // neither escaped nor been cloned.
        unsafe { uninit.write_value(f()) };
        // SAFETY: the value was just written.
        Ok(unsafe { uninit.assume_init() })
    }

    /// Allocates `value` and returns a construction-time pinned shared [`Arc`].
    ///
    /// No ordinary `Arc` to the allocation is exposed before it is pinned,
    /// matching [`alloc::sync::Arc::pin`].
    ///
    /// Pinning requires `A: 'static`; see [crate#pinning](crate#pinning).
    ///
    /// # Panics
    /// Panics for capacity exhaustion or allocator failure. An unrepresentable
    /// routing layout is capacity exhaustion; failure while obtaining chunk or
    /// metadata memory is allocator failure.
    #[inline]
    pub fn alloc_arc_pin<T>(&self, value: T) -> Pin<Arc<T, A>>
    where
        T: Send + Sync,
        A: 'static,
    {
        match self.try_alloc_arc_pin(value) {
            Ok(a) => a,
            Err(err) => allocation_failed(err),
        }
    }

    /// Allocates a value produced by `f` and returns a pinned shared [`Arc`].
    ///
    /// Pinning requires `A: 'static`; see [crate#pinning](crate#pinning).
    ///
    /// # Panics
    /// Panics for capacity exhaustion or allocator failure. An unrepresentable
    /// routing layout is capacity exhaustion; failure while obtaining chunk or
    /// metadata memory is allocator failure.
    #[inline]
    pub fn alloc_arc_pin_with<T, F: FnOnce() -> T>(&self, f: F) -> Pin<Arc<T, A>>
    where
        T: Send + Sync,
        A: 'static,
    {
        match self.try_alloc_arc_pin_with(f) {
            Ok(a) => a,
            Err(err) => allocation_failed(err),
        }
    }

    /// Fallible [`alloc_arc_pin`](Self::alloc_arc_pin).
    ///
    /// Pinning requires `A: 'static`; see [crate#pinning](crate#pinning).
    ///
    /// # Errors
    /// Returns [`AllocError`] for capacity exhaustion or allocator failure. An
    /// unrepresentable routing layout is capacity exhaustion; failure while
    /// obtaining chunk or metadata memory is allocator failure. Rejected values
    /// are dropped, and `_with` closures are not called.
    #[inline]
    pub fn try_alloc_arc_pin<T>(&self, value: T) -> Result<Pin<Arc<T, A>>, AllocError>
    where
        T: Send + Sync,
        A: 'static,
    {
        let fresh = self.try_alloc_arc(value)?;
        // SAFETY: `fresh` was just constructed here and no alias has escaped.
        Ok(unsafe { Arc::into_pin_fresh(fresh) })
    }

    /// Fallible [`alloc_arc_pin_with`](Self::alloc_arc_pin_with).
    ///
    /// Pinning requires `A: 'static`; see [crate#pinning](crate#pinning).
    ///
    /// # Errors
    /// Returns [`AllocError`] for capacity exhaustion or allocator failure. An
    /// unrepresentable routing layout is capacity exhaustion; failure while
    /// obtaining chunk or metadata memory is allocator failure. Rejected values
    /// are dropped, and `_with` closures are not called.
    #[inline]
    pub fn try_alloc_arc_pin_with<T, F: FnOnce() -> T>(&self, f: F) -> Result<Pin<Arc<T, A>>, AllocError>
    where
        T: Send + Sync,
        A: 'static,
    {
        let fresh = self.try_alloc_arc_with(f)?;
        // SAFETY: `fresh` was just constructed here and no alias has escaped.
        Ok(unsafe { Arc::into_pin_fresh(fresh) })
    }

    /// Allocates `value` and returns an [`Alloc`] — a unique handle that borrows
    /// the pool.
    ///
    /// The handle skips pool reference-count updates, but cannot outlive the
    /// pool.
    ///
    /// # Panics
    /// Panics for capacity exhaustion or allocator failure. An unrepresentable
    /// routing layout is capacity exhaustion; failure while obtaining chunk or
    /// metadata memory is allocator failure.
    #[inline]
    pub fn alloc<T>(&self, value: T) -> Alloc<'_, T, A> {
        match self.try_alloc(value) {
            Ok(a) => a,
            Err(err) => allocation_failed(err),
        }
    }

    /// Allocates a value produced by `f` and returns an [`Alloc`]. `f` is not
    /// called if allocation fails.
    ///
    /// # Panics
    /// Panics for capacity exhaustion or allocator failure. An unrepresentable
    /// routing layout is capacity exhaustion; failure while obtaining chunk or
    /// metadata memory is allocator failure.
    #[inline]
    pub fn alloc_with<T, F: FnOnce() -> T>(&self, f: F) -> Alloc<'_, T, A> {
        match self.try_alloc_with(f) {
            Ok(a) => a,
            Err(err) => allocation_failed(err),
        }
    }

    /// Fallible [`alloc`](Self::alloc).
    ///
    /// # Errors
    /// Returns [`AllocError`] for capacity exhaustion or allocator failure. An
    /// unrepresentable routing layout is capacity exhaustion; failure while
    /// obtaining chunk or metadata memory is allocator failure. Rejected values
    /// are dropped, and `_with` closures are not called.
    #[inline]
    pub fn try_alloc<T>(&self, value: T) -> Result<Alloc<'_, T, A>, AllocError> {
        self.with_pool::<T, _>(|pool| {
            // SAFETY: the router selected `pool` for `Layout::new::<T>()`,
            // which is `alloc_slot`'s precondition.
            let slot = unsafe { pool.alloc_slot::<T>() }?;
            // SAFETY: `slot` was just popped and is owned exclusively here.
            unsafe { occupy_borrowed(slot, value) };
            // SAFETY: the slot is exclusively claimed and initialized; this
            // handle transfers it under the MultiPool borrow.
            Ok(unsafe { Alloc::from_slot(slot) })
        })
    }

    /// Fallible [`alloc_with`](Self::alloc_with).
    ///
    /// # Errors
    /// Returns [`AllocError`] for capacity exhaustion or allocator failure. An
    /// unrepresentable routing layout is capacity exhaustion; failure while
    /// obtaining chunk or metadata memory is allocator failure. Rejected values
    /// are dropped, and `_with` closures are not called.
    #[inline]
    pub fn try_alloc_with<T, F: FnOnce() -> T>(&self, f: F) -> Result<Alloc<'_, T, A>, AllocError> {
        let mut uninit = self.try_alloc_uninit::<T>()?;
        // RAII `uninit` frees the slot if `f()` panics, so no capacity leak.
        uninit.write(f());
        // SAFETY: the value was just written.
        Ok(unsafe { uninit.assume_init() })
    }

    /// Allocates `value` and returns a shared, non-atomically refcounted [`Rc`].
    ///
    /// # Panics
    /// Panics for capacity exhaustion or allocator failure. An unrepresentable
    /// routing layout is capacity exhaustion; failure while obtaining chunk or
    /// metadata memory is allocator failure.
    #[inline]
    pub fn alloc_rc<T>(&self, value: T) -> Rc<T, A> {
        match self.try_alloc_rc(value) {
            Ok(r) => r,
            Err(err) => allocation_failed(err),
        }
    }

    /// Allocates a value produced by `f` and returns an [`Rc`].
    ///
    /// # Panics
    /// Panics for capacity exhaustion or allocator failure. An unrepresentable
    /// routing layout is capacity exhaustion; failure while obtaining chunk or
    /// metadata memory is allocator failure.
    #[inline]
    pub fn alloc_rc_with<T, F: FnOnce() -> T>(&self, f: F) -> Rc<T, A> {
        match self.try_alloc_rc_with(f) {
            Ok(r) => r,
            Err(err) => allocation_failed(err),
        }
    }

    /// Fallible [`alloc_rc`](Self::alloc_rc).
    ///
    /// # Errors
    /// Returns [`AllocError`] for capacity exhaustion or allocator failure. An
    /// unrepresentable routing layout is capacity exhaustion; failure while
    /// obtaining chunk or metadata memory is allocator failure. Rejected values
    /// are dropped, and `_with` closures are not called.
    #[inline]
    pub fn try_alloc_rc<T>(&self, value: T) -> Result<Rc<T, A>, AllocError> {
        self.with_pool::<T, _>(|pool| {
            // SAFETY: the router selected `pool` for `Layout::new::<T>()`,
            // which is `alloc_slot`'s precondition.
            let slot = unsafe { pool.alloc_slot::<T>() }?;
            // SAFETY: `slot` was just popped and is owned exclusively here.
            unsafe { pool.core().occupy(slot, value) };
            // SAFETY: the slot is exclusively claimed, initialized, and
            // carries one non-atomic slot count and one detached pool claim.
            // The selected layout pool has this `MultiPool`'s allocator type
            // `A`.
            Ok(unsafe { Rc::from_slot(slot) })
        })
    }

    /// Fallible [`alloc_rc_with`](Self::alloc_rc_with).
    ///
    /// # Errors
    /// Returns [`AllocError`] for capacity exhaustion or allocator failure. An
    /// unrepresentable routing layout is capacity exhaustion; failure while
    /// obtaining chunk or metadata memory is allocator failure. Rejected values
    /// are dropped, and `_with` closures are not called.
    #[inline]
    pub fn try_alloc_rc_with<T, F: FnOnce() -> T>(&self, f: F) -> Result<Rc<T, A>, AllocError> {
        let mut uninit = self.try_alloc_uninit_rc::<T>()?;
        // RAII `uninit` frees the slot if `f()` panics, so no capacity leak.
        // SAFETY: the freshly allocated `Rc` has reference count one and has
        // neither escaped nor been cloned.
        unsafe { uninit.write_value(f()) };
        // SAFETY: the value was just written.
        Ok(unsafe { uninit.assume_init() })
    }

    /// Allocates `value` and returns a construction-time pinned shared [`Rc`].
    ///
    /// No ordinary `Rc` to the allocation is exposed before it is pinned,
    /// matching [`alloc::rc::Rc::pin`].
    ///
    /// Pinning requires `A: 'static`; see [crate#pinning](crate#pinning).
    ///
    /// # Panics
    /// Panics for capacity exhaustion or allocator failure. An unrepresentable
    /// routing layout is capacity exhaustion; failure while obtaining chunk or
    /// metadata memory is allocator failure.
    #[inline]
    pub fn alloc_rc_pin<T>(&self, value: T) -> Pin<Rc<T, A>>
    where
        A: 'static,
    {
        match self.try_alloc_rc_pin(value) {
            Ok(r) => r,
            Err(err) => allocation_failed(err),
        }
    }

    /// Allocates a value produced by `f` and returns a pinned shared [`Rc`].
    ///
    /// Pinning requires `A: 'static`; see [crate#pinning](crate#pinning).
    ///
    /// # Panics
    /// Panics for capacity exhaustion or allocator failure. An unrepresentable
    /// routing layout is capacity exhaustion; failure while obtaining chunk or
    /// metadata memory is allocator failure.
    #[inline]
    pub fn alloc_rc_pin_with<T, F: FnOnce() -> T>(&self, f: F) -> Pin<Rc<T, A>>
    where
        A: 'static,
    {
        match self.try_alloc_rc_pin_with(f) {
            Ok(r) => r,
            Err(err) => allocation_failed(err),
        }
    }

    /// Fallible [`alloc_rc_pin`](Self::alloc_rc_pin).
    ///
    /// Pinning requires `A: 'static`; see [crate#pinning](crate#pinning).
    ///
    /// # Errors
    /// Returns [`AllocError`] for capacity exhaustion or allocator failure. An
    /// unrepresentable routing layout is capacity exhaustion; failure while
    /// obtaining chunk or metadata memory is allocator failure. Rejected values
    /// are dropped, and `_with` closures are not called.
    #[inline]
    pub fn try_alloc_rc_pin<T>(&self, value: T) -> Result<Pin<Rc<T, A>>, AllocError>
    where
        A: 'static,
    {
        let fresh = self.try_alloc_rc(value)?;
        // SAFETY: `fresh` was just constructed here and no alias has escaped.
        Ok(unsafe { Rc::into_pin_fresh(fresh) })
    }

    /// Fallible [`alloc_rc_pin_with`](Self::alloc_rc_pin_with).
    ///
    /// Pinning requires `A: 'static`; see [crate#pinning](crate#pinning).
    ///
    /// # Errors
    /// Returns [`AllocError`] for capacity exhaustion or allocator failure. An
    /// unrepresentable routing layout is capacity exhaustion; failure while
    /// obtaining chunk or metadata memory is allocator failure. Rejected values
    /// are dropped, and `_with` closures are not called.
    #[inline]
    pub fn try_alloc_rc_pin_with<T, F: FnOnce() -> T>(&self, f: F) -> Result<Pin<Rc<T, A>>, AllocError>
    where
        A: 'static,
    {
        let fresh = self.try_alloc_rc_with(f)?;
        // SAFETY: `fresh` was just constructed here and no alias has escaped.
        Ok(unsafe { Rc::into_pin_fresh(fresh) })
    }

    /// Reserves an uninitialized [`Box`] slot for in-place construction.
    ///
    /// Call [`assume_init`](crate::Box::assume_init) after writing the value.
    ///
    /// # Panics
    /// Panics for capacity exhaustion or allocator failure. An unrepresentable
    /// routing layout is capacity exhaustion; failure while obtaining chunk or
    /// metadata memory is allocator failure.
    ///
    /// ```
    /// use plurality::MultiPool;
    ///
    /// let pool = MultiPool::new();
    /// let mut slot = pool.alloc_uninit_box::<u64>();
    /// slot.write(7);
    /// // SAFETY: the value was just written.
    /// let value = unsafe { slot.assume_init() };
    /// assert_eq!(*value, 7);
    /// ```
    #[must_use]
    #[inline]
    pub fn alloc_uninit_box<T>(&self) -> Box<MaybeUninit<T>, A> {
        match self.try_alloc_uninit_box::<T>() {
            Ok(b) => b,
            Err(err) => allocation_failed(err),
        }
    }

    /// Fallible [`alloc_uninit_box`](Self::alloc_uninit_box).
    ///
    /// # Errors
    /// Returns [`AllocError`] for capacity exhaustion or allocator failure. An
    /// unrepresentable routing layout is capacity exhaustion; failure while
    /// obtaining chunk or metadata memory is allocator failure. Rejected values
    /// are dropped, and `_with` closures are not called.
    #[inline]
    pub fn try_alloc_uninit_box<T>(&self) -> Result<Box<MaybeUninit<T>, A>, AllocError> {
        self.with_pool::<T, _>(|pool| {
            // SAFETY: the router selected `pool` for `Layout::new::<T>()`,
            // which is `alloc_slot`'s precondition.
            let slot = unsafe { pool.alloc_slot::<T>() }?;
            // A `Box` never reads the slot refcount, so (like `Alloc`) only
            // the pool refcount needs bumping here.
            pool.core().bump_pool_ref();
            // SAFETY: the fresh slot has valid uninitialized storage and one
            // detached claim for this allocator type.
            Ok(unsafe { Box::from_slot(slot.cast::<SlotCell<MaybeUninit<T>, AtomicU32>>()) })
        })
    }

    /// Reserves a slot for `T` and returns an uninitialized [`Arc`]. Call
    /// [`assume_init`](crate::Arc::assume_init) once written.
    ///
    /// # Panics
    /// Panics for capacity exhaustion or allocator failure. An unrepresentable
    /// routing layout is capacity exhaustion; failure while obtaining chunk or
    /// metadata memory is allocator failure.
    #[must_use]
    #[inline]
    pub fn alloc_uninit_arc<T>(&self) -> Arc<MaybeUninit<T>, A>
    where
        T: Send + Sync,
    {
        match self.try_alloc_uninit_arc::<T>() {
            Ok(a) => a,
            Err(err) => allocation_failed(err),
        }
    }

    /// Fallible [`alloc_uninit_arc`](Self::alloc_uninit_arc).
    ///
    /// # Errors
    /// Returns [`AllocError`] for capacity exhaustion or allocator failure. An
    /// unrepresentable routing layout is capacity exhaustion; failure while
    /// obtaining chunk or metadata memory is allocator failure. Rejected values
    /// are dropped, and `_with` closures are not called.
    #[inline]
    pub fn try_alloc_uninit_arc<T>(&self) -> Result<Arc<MaybeUninit<T>, A>, AllocError>
    where
        T: Send + Sync,
    {
        self.with_pool::<T, _>(|pool| {
            // SAFETY: the router selected `pool` for `Layout::new::<T>()`,
            // which is `alloc_slot`'s precondition.
            let slot = unsafe { pool.alloc_slot::<T>() }?;
            // SAFETY: freshly popped; mark occupied without writing a value.
            unsafe { pool.core().mark_occupied(slot) };
            // SAFETY: the fresh slot has valid uninitialized storage, atomic
            // count one, and one detached pool claim.
            Ok(unsafe { Arc::from_slot(slot.cast::<SlotCell<MaybeUninit<T>, AtomicU32>>()) })
        })
    }

    /// Reserves a slot for `T` and returns an uninitialized [`Alloc`].
    ///
    /// # Panics
    /// Panics if allocation fails.
    #[must_use]
    #[inline]
    pub fn alloc_uninit<T>(&self) -> Alloc<'_, MaybeUninit<T>, A> {
        match self.try_alloc_uninit::<T>() {
            Ok(a) => a,
            Err(err) => allocation_failed(err),
        }
    }

    /// Fallible [`alloc_uninit`](Self::alloc_uninit).
    ///
    /// # Errors
    /// Returns [`AllocError`] for capacity exhaustion or allocator failure. An
    /// unrepresentable routing layout is capacity exhaustion; failure while
    /// obtaining chunk or metadata memory is allocator failure. Rejected values
    /// are dropped, and `_with` closures are not called.
    #[inline]
    pub fn try_alloc_uninit<T>(&self) -> Result<Alloc<'_, MaybeUninit<T>, A>, AllocError> {
        self.with_pool::<T, _>(|pool| {
            // SAFETY: the router selected `pool` for `Layout::new::<T>()`,
            // which is `alloc_slot`'s precondition.
            let slot = unsafe { pool.alloc_slot::<T>() }?;
            // An `Alloc` never reads the slot refcount (`push_free`
            // overwrites it on drop), so skip initializing it and
            // `pool_refcount`.
            // SAFETY: the fresh slot is exclusively claimed and transferred
            // under this multi-pool borrow.
            Ok(unsafe { Alloc::from_slot(slot.cast::<SlotCell<MaybeUninit<T>, AtomicU32>>()) })
        })
    }

    /// Reserves a slot for `T` and returns an uninitialized [`Rc`].
    ///
    /// # Panics
    /// Panics if allocation fails.
    #[must_use]
    #[inline]
    pub fn alloc_uninit_rc<T>(&self) -> Rc<MaybeUninit<T>, A> {
        match self.try_alloc_uninit_rc::<T>() {
            Ok(r) => r,
            Err(err) => allocation_failed(err),
        }
    }

    /// Fallible [`alloc_uninit_rc`](Self::alloc_uninit_rc).
    ///
    /// # Errors
    /// Returns [`AllocError`] for capacity exhaustion or allocator failure. An
    /// unrepresentable routing layout is capacity exhaustion; failure while
    /// obtaining chunk or metadata memory is allocator failure. Rejected values
    /// are dropped, and `_with` closures are not called.
    #[inline]
    pub fn try_alloc_uninit_rc<T>(&self) -> Result<Rc<MaybeUninit<T>, A>, AllocError> {
        self.with_pool::<T, _>(|pool| {
            // SAFETY: the router selected `pool` for `Layout::new::<T>()`,
            // which is `alloc_slot`'s precondition.
            let slot = unsafe { pool.alloc_slot::<T>() }?;
            // SAFETY: freshly popped; mark occupied without writing a value.
            unsafe { pool.core().mark_occupied(slot) };
            // SAFETY: the fresh slot has valid uninitialized storage, count
            // one, and one detached pool claim.
            Ok(unsafe { Rc::from_slot(slot.cast::<SlotCell<MaybeUninit<T>, AtomicU32>>()) })
        })
    }
}

/// Preserves the allocator lifetime requirement for pinned multi-pool allocations.
///
/// ```compile_fail
/// use allocator_api2::alloc::Global;
/// use plurality::MultiPool;
///
/// let allocator = Global;
/// let pool = MultiPool::builder().allocator(&allocator).build();
/// _ = pool.alloc_arc_pin(1_u32);
/// ```
///
/// ```compile_fail
/// use allocator_api2::alloc::Global;
/// use plurality::MultiPool;
///
/// let allocator = Global;
/// let pool = MultiPool::builder().allocator(&allocator).build();
/// _ = pool.alloc_rc_pin(1_u32);
/// ```
#[cfg(doctest)]
#[doc(hidden)]
struct MultiPoolPinRequiresStaticAllocator;

/// Owns matching routing-key and layout-pool directories.
///
/// A pool is published before its key, so every visible key has an initialized
/// pool. The private vectors prevent crate callers from pairing unrelated
/// directories.
pub(crate) struct RouteDirectory<A: Allocator, C: PoolCoreOps> {
    layouts: UnsafeCell<Vec<Layout>>,
    pools: UnsafeCell<Vec<LayoutPool<A, C>>>,
}

impl<A: Allocator, C: PoolCoreOps> RouteDirectory<A, C> {
    pub(crate) fn new() -> Self {
        Self {
            layouts: UnsafeCell::new(Vec::new()),
            pools: UnsafeCell::new(Vec::new()),
        }
    }

    fn lookup(&self, layout: Layout) -> Option<LayoutPoolRef<'_, A, C>> {
        // SAFETY: each directory borrow ends before lookup can call out, and
        // the returned pool view is copied before the method returns.
        unsafe {
            let index = (*self.layouts.get()).iter().position(|&candidate| candidate == layout)?;
            Some((&*self.pools.get())[index].as_ref())
        }
    }

    pub(crate) fn len(&self) -> usize {
        // SAFETY: routed pool wrappers are !Sync and this borrow is statement-local.
        unsafe { (*self.layouts.get()).len() }
    }

    fn pool_count(&self) -> usize {
        // SAFETY: as in `len`.
        unsafe { (*self.pools.get()).len() }
    }

    fn pool_at(&self, index: usize) -> LayoutPoolRef<'_, A, C> {
        // SAFETY: callers read an index below an observed stable pool count.
        // Counter callbacks cannot reenter the router.
        unsafe { (&*self.pools.get())[index].as_ref() }
    }

    fn reserve_pool(&self) -> Result<Displaced<LayoutPool<A, C>>, AllocError> {
        // SAFETY: reservation holds no vector borrow across allocator calls.
        unsafe { directory::reserve_one(&self.pools) }
    }

    fn reserve_layout(&self) -> Result<Displaced<Layout>, AllocError> {
        // SAFETY: as in `reserve_pool`.
        unsafe { directory::reserve_one(&self.layouts) }
    }

    fn pool_has_room(&self) -> bool {
        // SAFETY: no pool-vector borrow is live across this call.
        unsafe { directory::has_room(&self.pools) }
    }

    fn layout_has_room(&self) -> bool {
        // SAFETY: no layout-vector borrow is live across this call.
        unsafe { directory::has_room(&self.layouts) }
    }

    /// Publishes a layout pool and its routing key into the paired directories.
    ///
    /// # Safety
    ///
    /// The caller must have reserved room for one additional element in both
    /// directories, with no intervening allocator callback that could consume
    /// that room. Neither vector may reallocate during its push, and no
    /// directory borrow may be live.
    unsafe fn install(&self, layout: Layout, pool: LayoutPool<A, C>) -> LayoutPoolRef<'_, A, C> {
        debug_assert!(
            self.pool_has_room() && self.layout_has_room(),
            "reservation confirmed space in both directories and no allocator callback can consume it before publication"
        );

        // SAFETY: all earlier directory borrows ended before reservation
        // callbacks. The retained displaced buffers keep the reserved capacity
        // through both non-allocating pushes. Publishing the pool first keeps
        // every visible key paired with an initialized pool.
        unsafe {
            let pools = &mut *self.pools.get();
            pools.push(pool);
            let view = pools[pools.len() - 1].as_ref();
            (*self.layouts.get()).push(layout);
            view
        }
    }
}

/// Immutable sizing limits carried by a multi pool's router.
///
/// Keeping these values together lets routing pass one shared reference on
/// warm hits and postpone reading them until the outlined installation path.
pub(crate) struct RouterConfig {
    /// Controls how many slots a newly installed layout pool starts with.
    pub(crate) sizing: ValidatedChunkSizing,
    /// Caps the number of chunks a newly installed layout pool can allocate.
    pub(crate) max_chunks: Option<u32>,
    /// Caps the number of layout pools the router can install.
    pub(crate) max_layouts: Option<usize>,
}

impl RouterConfig {
    pub(crate) const fn new(sizing: ValidatedChunkSizing, max_chunks: Option<u32>, max_layouts: Option<usize>) -> Self {
        Self {
            sizing,
            max_chunks,
            max_layouts,
        }
    }
}

/// Finds the layout pool for `T`, installing it when the directory has no
/// matching entry.
///
/// The atomic and local callers copy out views and end directory borrows before
/// any callback that can reenter allocation.
#[inline]
pub(crate) fn route_pool_for<'router, T, A: Allocator + Clone, C: PoolCoreOps>(
    directory: &'router RouteDirectory<A, C>,
    config: &RouterConfig,
    allocator: &A,
) -> Result<LayoutPoolRef<'router, A, C>, AllocError> {
    route_pool_for_layout(directory, config, allocator, Layout::new::<T>())
}

/// Finds or creates the pool for a value layout.
fn route_pool_for_layout<'router, A: Allocator + Clone, C: PoolCoreOps>(
    directory: &'router RouteDirectory<A, C>,
    config: &RouterConfig,
    allocator: &A,
    layout: Layout,
) -> Result<LayoutPoolRef<'router, A, C>, AllocError> {
    let Some(layout) = crate::geometry::routing_key::<C::SlotLink>(layout) else {
        return Err(AllocError::UNREPRESENTABLE_LAYOUT);
    };
    match route_lookup(directory, layout) {
        Some(found) => Ok(found),
        None => route_install(directory, config, allocator, layout),
    }
}

/// Creates and installs a layout pool while tolerating same-thread reentry.
///
/// The post-construction reservation and rechecks are deliberately ordered as
/// one sequence. `Allocator::clone` can enter the pool before `pool` exists in
/// the directory, and directory growth can reenter when displaced buffers are
/// freed. All lookup and capacity borrows end before those callbacks, and the
/// displaced buffers remain owned through publication or abandonment. The
/// resulting directory is therefore rechecked before publication.
#[cold]
#[inline(never)]
fn route_install<'router, A: Allocator + Clone, C: PoolCoreOps>(
    directory: &'router RouteDirectory<A, C>,
    config: &RouterConfig,
    allocator: &A,
    layout: Layout,
) -> Result<LayoutPoolRef<'router, A, C>, AllocError> {
    if route_at_layout_cap(directory, config.max_layouts) {
        return Err(AllocError::CAPACITY_EXHAUSTED);
    }

    let stride = crate::geometry::stride::<C::SlotLink>(layout.size(), layout.align());
    let pool =
    // #[gamma::skip(try.propagate_to_unwrap, tag = "timeout", reason = "November 4 campaign: this mutation exceeded the test timeout")]
    LayoutPool::new(layout, config.sizing.slots_for(stride), config.max_chunks, allocator.clone())?;

    let _displaced = route_try_reserve_one(directory)?;

    if let Some(found) = route_lookup(directory, layout) {
        return Ok(found);
    }
    if route_at_layout_cap(directory, config.max_layouts) {
        return Err(AllocError::CAPACITY_EXHAUSTED);
    }

    // SAFETY: `_displaced` retains the room reserved above through publication.
    // Routed wrappers are !Sync, so no concurrent directory borrow can exist.
    Ok(unsafe { directory.install(layout, pool) })
}

/// Looks up a routing key and copies out a stable view of its pool.
#[inline]
pub(crate) fn route_lookup<A: Allocator, C: PoolCoreOps>(
    directory: &RouteDirectory<A, C>,
    layout: Layout,
) -> Option<LayoutPoolRef<'_, A, C>> {
    directory.lookup(layout)
}

/// Applies `found` to an existing pool, or evaluates `absent`.
pub(crate) fn route_with_layout<'router, R, A: Allocator, C: PoolCoreOps>(
    directory: &'router RouteDirectory<A, C>,
    layout: Layout,
    found: impl FnOnce(LayoutPoolRef<'router, A, C>) -> R,
    absent: impl FnOnce() -> R,
) -> R {
    let Some(layout) = crate::geometry::routing_key::<C::SlotLink>(layout) else {
        return absent();
    };
    match route_lookup(directory, layout) {
        Some(view) => found(view),
        None => absent(),
    }
}

/// Reports whether a new layout would exceed the configured cap.
#[inline]
fn route_at_layout_cap<A: Allocator, C: PoolCoreOps>(directory: &RouteDirectory<A, C>, max_layouts: Option<usize>) -> bool {
    max_layouts.is_some_and(|max| directory.len() >= max)
}

/// Reserves room for one entry in both parallel directories.
///
/// The caller must keep both returned displaced buffers owned until both
/// directory updates are published or the installation attempt is abandoned.
/// Releasing either buffer earlier can reenter routing and consume the reserved
/// capacity.
#[expect(
    clippy::type_complexity,
    reason = "the explicit result exposes both heterogeneous displaced-buffer owners to the sole caller so it can defer their deallocation through the directory rechecks and publication"
)]
fn route_try_reserve_one<A: Allocator, C: PoolCoreOps>(
    directory: &RouteDirectory<A, C>,
) -> Result<(Displaced<LayoutPool<A, C>>, Displaced<Layout>), AllocError> {
    route_try_reserve_one_with(
        || directory.reserve_pool(),
        || directory.reserve_layout(),
        || (directory.len(), directory.pool_has_room(), directory.layout_has_room()),
    )
}

/// Reserves directory room and repeats when reentry consumes the first reservation.
pub(crate) fn route_try_reserve_one_with<P, L>(
    mut reserve_pool: impl FnMut() -> Result<P, AllocError>,
    mut reserve_layout: impl FnMut() -> Result<L, AllocError>,
    mut snapshot: impl FnMut() -> (usize, bool, bool),
) -> Result<(P, L), AllocError> {
    let mut previous = None;
    loop {
        let displaced = (reserve_pool()?, reserve_layout()?);
        let (installed, pools_room, layouts_room) = snapshot();
        if pools_room && layouts_room {
            return Ok(displaced);
        }

        // A reentrant install consumes reserved room by publishing a layout,
        // so the installed count must advance before another reservation.
        debug_assert!(
            previous.is_none_or(|seen| installed > seen),
            "reservation retried without an intervening install"
        );
        // #[gamma::skip(stmt.delete_assign, option.some_to_none, reason = "previous only checks the debug invariant; a valid reentrant reservation retry has installed a new layout, increasing the actual count.")]
        previous = Some(installed);

        // Freeing displaced buffers can reenter the router, so do it before
        // reserving again.
        drop(displaced);
    }
}

/// Calls `f` after ending both router-directory borrows.
///
/// `f` receives a copied, non-owning layout-pool view and can reenter
/// allocation without a router-directory borrow outstanding.
#[expect(
    clippy::inline_always,
    reason = "measured: outlining this wrapper costs more than the routing it performs"
)]
#[inline(always)]
pub(crate) fn route_with_pool<'router, T, R, A: Allocator + Clone, C: PoolCoreOps>(
    directory: &'router RouteDirectory<A, C>,
    config: &RouterConfig,
    allocator: &A,
    f: impl FnOnce(LayoutPoolRef<'router, A, C>) -> Result<R, AllocError>,
) -> Result<R, AllocError> {
    f(route_pool_for::<T, A, C>(directory, config, allocator)?)
}

/// Resolves effective sizing for one normalized routing key.
pub(crate) fn route_sizing<A: Allocator, C: PoolCoreOps>(
    directory: &RouteDirectory<A, C>,
    config: &RouterConfig,
    layout: Layout,
) -> LayoutSizing {
    // #[gamma::skip(call.replace_with_default, call_result.default, reason = "Fast-path lookup; falling through computes the identical LayoutSizing from the immutable RouterConfig.")]
    if let Some(view) = route_lookup(directory, layout) {
        return LayoutSizing {
            chunk_size: view.chunk_size(),
            max_chunks: view.max_chunks(),
        };
    }

    let stride = crate::geometry::stride::<C::SlotLink>(layout.size(), layout.align());
    let chunk_size = crate::layout_pool::effective_chunk_size::<C::SlotLink>(layout, config.sizing.slots_for(stride));
    LayoutSizing {
        chunk_size,
        max_chunks: crate::layout_pool::effective_max_chunks(chunk_size, config.max_chunks),
    }
}

/// Resolves effective sizing for a value layout.
pub(crate) fn route_sizing_for_layout<A: Allocator, C: PoolCoreOps>(
    directory: &RouteDirectory<A, C>,
    config: &RouterConfig,
    layout: Layout,
) -> LayoutSizing {
    let Some(layout) = crate::geometry::routing_key::<C::SlotLink>(layout) else {
        // #[gamma::skip(return_value.default, reason = "LayoutSizing::default() is identical to Default::default().")]
        return LayoutSizing::default();
    };
    route_sizing(directory, config, layout)
}

/// Sums a counter over copied layout-pool views.
pub(crate) fn route_sum_pools<'router, A: Allocator, C: PoolCoreOps>(
    directory: &'router RouteDirectory<A, C>,
    f: fn(LayoutPoolRef<'router, A, C>) -> u64,
) -> u64 {
    let installed = directory.pool_count();
    let mut total = 0;
    for index in 0..installed {
        let view = directory.pool_at(index);
        total += f(view);
    }
    total
}
