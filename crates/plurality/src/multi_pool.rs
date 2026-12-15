// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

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
use crate::directory::{self, Displaced};
use crate::layout_pool::{LayoutPool, LayoutPoolRef};
use crate::pool::{allocation_failed, occupy_borrowed};
use crate::slot::{MAX_CHUNK_SIZE_SLOTS, SlotCell};
use crate::{Alloc, AllocError, Arc, Box, MultiPoolBuilder, Rc};

#[cfg(test)]
mod reservation_tests {
    use core::cell::Cell;
    use core::ptr::NonNull;

    use super::*;

    #[test]
    fn first_reservation_failure_does_not_reserve_or_inspect_the_layout_directory() {
        let result = MultiPool::<Global>::try_reserve_one_with(
            || Err::<(), _>(AllocError::ALLOCATOR_FAILED),
            || panic!("the layout directory must not be reserved after the pool reservation fails"),
            || panic!("failed reservation must not inspect either directory"),
        );
        assert_eq!(result, Err::<((), ()), _>(AllocError::ALLOCATOR_FAILED));
    }

    #[test]
    fn directory_reservation_propagates_the_second_failure_without_taking_a_snapshot() {
        let pool_calls = Cell::new(0);
        let result = MultiPool::<Global>::try_reserve_one_with(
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
        let result = MultiPool::<Global>::try_reserve_one_with(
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
        let _result = MultiPool::<Global>::try_reserve_one_with(|| Ok(()), || Ok(()), || snapshots.next().unwrap());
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
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn route_directory_reports_room_for_both_reservations() {
        let dir = RouteDirectory::<Global>::new();
        assert!(!dir.pool_has_room());
        assert!(!dir.layout_has_room());
        assert!(!dir.has_room());

        let _pool_reservation = dir.reserve_pool().unwrap();
        assert!(dir.pool_has_room());
        assert!(!dir.layout_has_room());
        assert!(!dir.has_room());

        let dir = RouteDirectory::<Global>::new();
        let _layout_reservation = dir.reserve_layout().unwrap();
        assert!(!dir.pool_has_room());
        assert!(dir.layout_has_room());
        assert!(!dir.has_room());

        let _pool_reservation = dir.reserve_pool().unwrap();
        assert!(dir.pool_has_room());
        assert!(dir.layout_has_room());
        assert!(dir.has_room());
    }

    #[test]
    fn unrepresentable_layout_has_no_routing_pool_or_sizing() {
        let pool = MultiPool::<Global>::new();
        // This layout fits `Layout` but cannot also carry the pool's slot metadata.
        let unrepresentable = Layout::from_size_align(isize::MAX as usize - 1, 1).unwrap();

        assert!(matches!(
            pool.pool_for_layout(unrepresentable),
            Err(AllocError::UNREPRESENTABLE_LAYOUT)
        ));
        assert!(!pool.with_layout(unrepresentable, |_| true, || false));
        assert_eq!(
            pool.sizing_for_layout(unrepresentable),
            LayoutSizing {
                chunk_size: 0,
                max_chunks: 0,
            }
        );
    }
}

/// Effective per-layout chunk dimensions resolved by a [`MultiPool`].
///
/// Keeping the related values named prevents callers from confusing slot count
/// with chunk count at the internal sizing boundary.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct LayoutSizing {
    chunk_size: u32,
    max_chunks: u32,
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
    fn slots_for(self, stride: usize) -> u32 {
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

/// Chunk sizing that passed the routed builder's request validation.
///
/// The private field prevents internal construction paths from bypassing the
/// checks that public builders apply before creating a [`MultiPool`].
#[derive(Clone, Copy, Debug)]
pub(crate) struct ValidatedChunkSizing(ChunkSizing);

impl ValidatedChunkSizing {
    fn slots_for(self, stride: usize) -> u32 {
        self.0.slots_for(stride)
    }
}

/// Default byte target for a routed layout pool.
///
/// The value keeps small-value chunks near a page in size while allowing
/// several kilobyte-scale values in each chunk.
pub(crate) const DEFAULT_CHUNK_BYTES: usize = 4096;

/// Owns routing keys and layout pools as one correspondence-preserving unit.
///
/// `layouts[i]` serves `pools[i]`. A pool is pushed before its key, so every
/// visible key has an initialized pool even while publication is in progress.
/// Keeping both vectors private prevents crate callers from pairing unrelated
/// directories.
struct RouteDirectory<A: Allocator> {
    layouts: UnsafeCell<Vec<Layout>>,
    pools: UnsafeCell<Vec<LayoutPool<A>>>,
}

impl<A: Allocator> RouteDirectory<A> {
    fn new() -> Self {
        Self {
            layouts: UnsafeCell::new(Vec::new()),
            pools: UnsafeCell::new(Vec::new()),
        }
    }

    fn lookup(&self, layout: Layout) -> Option<LayoutPoolRef<A>> {
        // SAFETY: `MultiPool` is !Sync, and every directory borrow ends before
        // this method returns or calls user code.
        unsafe {
            let layouts = &*self.layouts.get();
            let index = layouts.iter().position(|&candidate| candidate == layout)?;
            let pools = &*self.pools.get();
            Some(pools[index].as_ref())
        }
    }

    fn len(&self) -> usize {
        // SAFETY: `MultiPool` is !Sync, and this shared borrow is statement-local.
        unsafe { (*self.layouts.get()).len() }
    }

    fn pool_count(&self) -> usize {
        // SAFETY: as in `len`.
        unsafe { (*self.pools.get()).len() }
    }

    fn pool_at(&self, index: usize) -> LayoutPoolRef<A> {
        // SAFETY: callers read an index below a pool count they observed while
        // the allocation path is confined to this thread. Reservation can
        // temporarily move elements, but the counter callbacks do not reenter
        // the multi pool, so the borrow and index remain valid.
        unsafe { (&*self.pools.get())[index].as_ref() }
    }

    fn reserve_pool(&self) -> Result<Displaced<LayoutPool<A>>, AllocError> {
        // SAFETY: the router does not hold a vector borrow across reservation.
        unsafe { directory::reserve_one(&self.pools) }
    }

    fn reserve_layout(&self) -> Result<Displaced<Layout>, AllocError> {
        // SAFETY: as in `reserve_pool`.
        unsafe { directory::reserve_one(&self.layouts) }
    }

    fn has_room(&self) -> bool {
        self.pool_has_room() && self.layout_has_room()
    }

    fn pool_has_room(&self) -> bool {
        // SAFETY: no pool borrow is live across this call.
        unsafe { directory::has_room(&self.pools) }
    }

    fn layout_has_room(&self) -> bool {
        // SAFETY: no layout borrow is live across this call.
        unsafe { directory::has_room(&self.layouts) }
    }

    fn install(&self, layout: Layout, pool: LayoutPool<A>) -> LayoutPoolRef<A> {
        debug_assert!(self.has_room(), "step 4 must leave room in both directories");

        // SAFETY: `MultiPool` is !Sync and reservation guarantees both pushes
        // use existing capacity, so neither push reallocates or invokes the
        // allocator. Publishing the pool first preserves the invariant that a
        // visible key always has its corresponding pool.
        unsafe {
            let pools = &mut *self.pools.get();
            pools.push(pool);
            let view = pools[pools.len() - 1].as_ref();
            (*self.layouts.get()).push(layout);
            view
        }
    }
}

/// An object pool that accepts values of any type.
///
/// One pool object backs a heterogeneous working set: the type parameter
/// travels with the allocation rather than with the pool. Values are routed to
/// the internal pool serving their slot geometry, so each occupies the same
/// space it would in a pool dedicated to that one type — sizes are never
/// rounded up to share a size class.
/// Ref: docs/design/multi-pool.md, "Exact sizes, no size classes".
///
/// Allocation hands back an owned or shared handle, either detachable or bound
/// to the pool's borrow. Each keeps its value at a stable address for as long
/// as it lives and is one pointer wide for a sized value; the detachable
/// handles also coerce to trait objects and slices. Borrowed handles skip pool
/// reference-count updates, but cannot outlive the multi pool.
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
pub struct MultiPool<A: Allocator + Clone = Global> {
    directory: RouteDirectory<A>,
    sizing: ValidatedChunkSizing,
    max_chunks: Option<u32>,
    max_layouts: Option<usize>,
    allocator: A,
}

// SAFETY: all cross-thread state is atomic; the directory is touched only on
// the allocation path, which `!Sync` confines to one thread at a time; and the
// pool object owns no values, so a thread that receives one has no route to a
// value another thread placed in it — it can only draw free slots, which hold
// nothing live. Thread mobility for values is carried by the handles, each of
// which imposes its own bound.
// Ref: docs/DESIGN.md, invariant 7.
unsafe impl<A: Allocator + Clone + Send> Send for MultiPool<A> {}

// Pool-before-key publication, guarded reservation cleanup, and non-callback
// counter updates preserve the directory and pool state across unwinding. The
// pool owns no payload values, while the allocator crosses the unwind boundary
// through shared references and must therefore be RefUnwindSafe.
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
            .field("max_layouts", &self.max_layouts)
            .field("chunks_allocated", &self.chunks_allocated())
            .field("len", &self.len())
            .finish_non_exhaustive()
    }
}

impl<A: Allocator + Clone> MultiPool<A> {
    pub(crate) fn from_parts(sizing: ValidatedChunkSizing, max_chunks: Option<u32>, max_layouts: Option<usize>, allocator: A) -> Self {
        Self {
            directory: RouteDirectory::new(),
            sizing,
            max_chunks,
            max_layouts,
            allocator,
        }
    }

    /// Returns a view of the pool serving `T`, creating it on first sight.
    ///
    /// The returned view borrows nothing: the caller allocates through it after
    /// every directory borrow has been released, so reentrant user code is free
    /// to grow the directory in the meantime.
    #[inline]
    fn pool_for<T>(&self) -> Result<LayoutPoolRef<A>, AllocError> {
        self.pool_for_layout(Layout::new::<T>())
    }

    /// Finds or creates the pool for a value layout.
    #[inline]
    fn pool_for_layout(&self, layout: Layout) -> Result<LayoutPoolRef<A>, AllocError> {
        // Step 1: scan for an existing entry.
        let layout = crate::geometry::routing_key(layout).ok_or(AllocError::UNREPRESENTABLE_LAYOUT)?;
        match self.lookup(layout) {
            Some(found) => Ok(found),
            None => self.install(layout),
        }
    }

    /// Creates the pool serving `layout` and installs it in the directory.
    ///
    /// `layout` is a routing key, not a value layout.
    ///
    /// Outlined and kept off the generic parameter so that an allocation whose
    /// layout is already known costs a scan and nothing else, and so that the
    /// directory-growth code is emitted once per allocator rather than once per
    /// element type.
    ///
    /// The step ordering below is load-bearing and is derived in
    /// `docs/implementation/multi-pool.md`, "Reentrancy". Every step that
    /// releases control to code outside this module is marked.
    #[cold]
    #[inline(never)]
    fn install(&self, layout: Layout) -> Result<LayoutPoolRef<A>, AllocError> {
        // Step 2: a miss against a reached layout cap is capacity exhaustion.
        // No borrow is held here, so the caller is free to drop a rejected
        // value — reentrant code — on the way out.
        if self.at_layout_cap() {
            return Err(AllocError::CAPACITY_EXHAUSTED);
        }

        // Step 3: build the pool. Fallible, touches no directory state, and
        // releases control to `A::clone` and to the global allocator, so a
        // reentrant allocation reaching either sees a consistent — merely
        // incomplete — directory.
        let stride = crate::geometry::stride(layout.size(), layout.align());
        let pool =
        // #[gamma::skip(try.propagate_to_unwrap, tag = "timeout", reason = "November 4 campaign: this mutation exceeded the test timeout")]
        LayoutPool::new(layout, self.sizing.slots_for(stride), self.max_chunks, self.allocator.clone())?;

        // Step 4: reserve after construction, so the reservation cannot be
        // consumed by a reentrant miss that happened during step 3. The
        // reservation is confirmed against both vectors before it is handed
        // back, and the displaced buffers are freed when this function returns
        // — after the pushes on the success path, and with nothing published on
        // an abandon or a cap return, so in neither case does an allocator call
        // separate a reservation from the push it guarantees.
        let _displaced = self.try_reserve_one()?;

        // Step 5: re-scan and re-check the cap. Step 3 released control twice.
        // Without the re-scan one layout could acquire two pools; without the
        // cap re-check, reentrant misses would overshoot the cap by their
        // depth.
        if let Some(found) = self.lookup(layout) {
            // Step 6: abandon without pushing. The borrow is already released,
            // so dropping `pool` — which runs the cloned allocator's destructor
            // and a global deallocation — is safe here.
            return Ok(found);
        }
        if self.at_layout_cap() {
            return Err(AllocError::CAPACITY_EXHAUSTED);
        }

        // Step 7: push `pools` first, then `layouts`, so `layouts.len() <=
        // pools.len()` holds at every instant and a key is never visible before
        // its pool. Both push into capacity reserved in step 4, so neither
        // reallocates and neither can fail.
        Ok(self.directory.install(layout, pool))
    }

    /// Scans the key vector for `layout`, returning a view of its pool.
    ///
    /// Releases both borrows before returning, so the caller may run reentrant
    /// code immediately.
    #[inline]
    fn lookup(&self, layout: Layout) -> Option<LayoutPoolRef<A>> {
        self.directory.lookup(layout)
    }

    /// `true` if a further layout would exceed the configured cap.
    #[inline]
    fn at_layout_cap(&self) -> bool {
        self.max_layouts.is_some_and(|max| self.directory.len() >= max)
    }

    /// Reserves room for one more entry in both vectors.
    ///
    /// The displaced buffers are returned rather than freed, so that no
    /// allocator call separates the reservation from the pushes it guarantees.
    /// A reentrant miss could otherwise consume the reserved room and force the
    /// infallible push to reallocate.
    ///
    /// Reserving the second vector is itself such a call, so the room reserved
    /// in the first is confirmed once both are in hand rather than assumed.
    /// Ref: docs/implementation/reentrancy.md, "Reserving two vectors at once".
    fn try_reserve_one(&self) -> Result<(Displaced<LayoutPool<A>>, Displaced<Layout>), AllocError> {
        Self::try_reserve_one_with(
            || self.directory.reserve_pool(),
            || self.directory.reserve_layout(),
            || {
                (
                    self.directory.len(),
                    self.directory.pool_has_room(),
                    self.directory.layout_has_room(),
                )
            },
        )
    }

    fn try_reserve_one_with<P, L>(
        mut reserve_pool: impl FnMut() -> Result<P, AllocError>,
        mut reserve_layout: impl FnMut() -> Result<L, AllocError>,
        mut snapshot: impl FnMut() -> (usize, bool, bool),
    ) -> Result<(P, L), AllocError> {
        let mut previous = None;
        loop {
            let displaced = (reserve_pool()?, reserve_layout()?);
            let (installed, pools_room, layouts_room) = snapshot();
            let reserved = pools_room && layouts_room;
            if reserved {
                return Ok(displaced);
            }

            // Reserved room is only ever consumed by a reentrant install, which
            // consumes it by publishing a layout of its own. The installed
            // count is therefore strictly increasing across iterations, and
            // every install costs a layout pool's worth of memory, so the loop
            // terminates.
            debug_assert!(
                previous.is_none_or(|seen| installed > seen),
                "reservation retried without an intervening install"
            );
            // #[gamma::skip(stmt.delete_assign, option.some_to_none, reason = "previous only checks the debug invariant; a valid reentrant reservation retry has installed a new layout, increasing the actual count.")]
            previous = Some(installed);

            // Freeing the buffers displaced by this attempt is another point
            // where control leaves the pool, so it happens here, before the
            // next attempt re-reserves and re-checks.
            drop(displaced);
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
    fn with_pool<T, R>(&self, f: impl FnOnce(LayoutPoolRef<A>) -> Result<R, AllocError>) -> Result<R, AllocError> {
        // Step 8: allocate through a view that borrows nothing.
        f(self.pool_for::<T>()?)
    }

    /// Number of internal layout pools the pool has created.
    ///
    /// Types of identical size and alignment share one layout pool, as do types
    /// whose alignments differ only below the width of the slot metadata.
    /// Ref: docs/design/multi-pool.md, "Exact sizes, no size classes".
    #[must_use]
    pub fn layouts(&self) -> usize {
        self.directory.len()
    }

    /// The cap on internal layout pools, if any.
    #[must_use]
    pub fn max_layouts(&self) -> Option<usize> {
        self.max_layouts
    }

    /// Runs `f` over every layout pool, summing the results.
    ///
    /// Each view is copied out before `f` runs, so no directory borrow is live
    /// while `f` executes. Aggregate queries cost time proportional to the
    /// number of layout pools.
    fn sum_pools(&self, f: fn(LayoutPoolRef<A>) -> u64) -> u64 {
        let installed = self.directory.pool_count();
        let mut total = 0;
        for index in 0..installed {
            let view = self.directory.pool_at(index);
            total += f(view);
        }
        total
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
        self.sizing_for_layout(Layout::new::<T>()).chunk_size
    }

    /// Returns the effective chunk cap for `T`'s layout.
    ///
    /// The result is zero for a layout too large to pool at all.
    #[must_use]
    pub fn max_chunks_of<T>(&self) -> u32 {
        self.sizing_for_layout(Layout::new::<T>()).max_chunks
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
    fn with_layout_of<T, R>(&self, found: impl FnOnce(LayoutPoolRef<A>) -> R, absent: impl FnOnce() -> R) -> R {
        self.with_layout(Layout::new::<T>(), found, absent)
    }

    /// Applies `found` to an existing layout pool, or calls `absent`.
    fn with_layout<R>(&self, layout: Layout, found: impl FnOnce(LayoutPoolRef<A>) -> R, absent: impl FnOnce() -> R) -> R {
        let Some(layout) = crate::geometry::routing_key(layout) else {
            return absent();
        };
        match self.lookup(layout) {
            Some(view) => found(view),
            None => absent(),
        }
    }

    /// Resolves effective chunk sizing for a value layout.
    fn sizing_for_layout(&self, layout: Layout) -> LayoutSizing {
        let Some(layout) = crate::geometry::routing_key(layout) else {
            return LayoutSizing {
                chunk_size: 0,
                max_chunks: 0,
            };
        };
        if let Some(pool) = self.lookup(layout) {
            return LayoutSizing {
                chunk_size: pool.chunk_size(),
                max_chunks: pool.max_chunks(),
            };
        }

        let stride = crate::geometry::stride(layout.size(), layout.align());
        let chunk_size = crate::layout_pool::effective_chunk_size(layout, self.sizing.slots_for(stride));
        LayoutSizing {
            chunk_size,
            max_chunks: crate::layout_pool::effective_max_chunks(chunk_size, self.max_chunks),
        }
    }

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
        uninit.write_value(f());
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
    /// The value is pinned while its shared owner is freshly constructed,
    /// before an ordinary [`Arc`] alias can escape.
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
    /// The value is pinned while its shared owner is freshly constructed,
    /// before an ordinary [`Arc`] alias can escape.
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
    /// The value is pinned while its shared owner is freshly constructed,
    /// before an ordinary [`Arc`] alias can escape.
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
        uninit.write_value(f());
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
    /// The value is pinned while its shared owner is freshly constructed,
    /// before an ordinary [`Rc`] alias can escape.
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
    /// The value is pinned while its shared owner is freshly constructed,
    /// before an ordinary [`Rc`] alias can escape.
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
    /// The value is pinned while its shared owner is freshly constructed,
    /// before an ordinary [`Rc`] alias can escape.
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
            // SAFETY: the fresh slot is exclusively claimed and has a valid
            // `MaybeUninit` payload plus one detached pool claim. The selected
            // layout pool has this `MultiPool`'s allocator type `A`.
            Ok(unsafe { Box::from_slot(slot.cast::<SlotCell<MaybeUninit<T>>>()) })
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
            // SAFETY: the fresh slot is exclusively claimed, marked occupied,
            // and carries one atomic count and detached pool claim. The
            // selected layout pool has this `MultiPool`'s allocator type `A`.
            Ok(unsafe { Arc::from_slot(slot.cast::<SlotCell<MaybeUninit<T>>>()) })
        })
    }

    /// Reserves a slot for `T` and returns an uninitialized [`Alloc`].
    ///
    /// # Panics
    /// Panics for capacity exhaustion or allocator failure. An unrepresentable
    /// routing layout is capacity exhaustion; failure while obtaining chunk or
    /// metadata memory is allocator failure.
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
            // SAFETY: the fresh slot is exclusively claimed and the handle
            // transfers it under the MultiPool borrow.
            Ok(unsafe { Alloc::from_slot(slot.cast::<SlotCell<MaybeUninit<T>>>()) })
        })
    }

    /// Reserves a slot for `T` and returns an uninitialized [`Rc`].
    ///
    /// # Panics
    /// Panics for capacity exhaustion or allocator failure. An unrepresentable
    /// routing layout is capacity exhaustion; failure while obtaining chunk or
    /// metadata memory is allocator failure.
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
            // SAFETY: the fresh slot is exclusively claimed, marked occupied,
            // and carries one non-atomic count and detached pool claim. The
            // selected layout pool has this `MultiPool`'s allocator type `A`.
            Ok(unsafe { Rc::from_slot(slot.cast::<SlotCell<MaybeUninit<T>>>()) })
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
