// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use alloc::rc::Rc as StdRc;
use alloc::vec::Vec;
use core::alloc::Layout;
use core::any::type_name;
use core::cell::{Cell, UnsafeCell};
use core::fmt;
use core::mem::MaybeUninit;
use core::pin::Pin;

use allocator_api2::alloc::{Allocator, Global};

use crate::error::AllocError;
use crate::layout_pool::{LayoutPool, LayoutPoolRef};
use crate::local_alloc::LocalAlloc;
use crate::local_box::LocalBox;
use crate::local_multi_builder::LocalMultiPoolBuilder;
use crate::local_rc::LocalRc;
use crate::multi_pool::{ChunkSizing, route_lookup, route_sum_pools, route_with_pool};
use crate::pool::{LocalCore, allocation_failed, occupy_local};
use crate::slot::SlotCell;
/// A single-threaded pool that accepts values of any type.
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
/// handles also coerce to trait objects and slices. Freeing costs no more than
/// it would from a pool dedicated to that one type, because a handle finds its
/// own pool by pointer recovery and never consults the router.
///
/// `LocalMultiPool` and its handles are `!Send + !Sync`. Detached
/// [`LocalBox`](crate::LocalBox) and [`LocalRc`](crate::LocalRc) handles may
/// outlive the pool on the same thread. [`LocalAlloc`](crate::LocalAlloc)
/// handles borrow it.
///
/// Production services should use [`builder`](Self::builder) to provide
/// application-owned resources. The convenience constructor and
/// [`Default`] are for examples and demos.
///
/// # Exhaustion and allocator failure
///
/// Capacity exhaustion covers two cases: the layout pool serving the request
/// cannot grow further, or the request is for an unseen layout and the pool
/// already holds its maximum number of layouts. Allocator failure additionally
/// covers the metadata of a layout pool created on first sight of a layout. The
/// `alloc_*` methods panic in either case; the `try_alloc_*` methods report an
/// [`AllocError`]. "Full" below always means capacity exhaustion alone;
/// "allocation failed" covers either cause.
///
/// ```
/// use plurality::LocalMultiPool;
///
/// let pool = LocalMultiPool::new();
/// let widget = pool.alloc_box(42_u64);
/// let name = pool.alloc_box(String::from("hello"));
/// assert_eq!(*widget, 42);
/// assert_eq!(&*name, "hello");
/// assert_eq!(pool.layouts(), 2);
/// ```
pub struct LocalMultiPool<A: Allocator + Clone = Global> {
    _not_send_sync: core::marker::PhantomData<StdRc<()>>,
    /// Keys, in first-seen order. Kept in their own vector so a lookup scans
    /// keys only, without striding over pool pointers it does not need.
    layouts: UnsafeCell<Vec<Layout>>,
    /// `pools[i]` serves `layouts[i]`. Never shorter than `layouts`, so a key
    /// is never visible without the pool that serves it.
    pools: UnsafeCell<Vec<LayoutPool<A, LocalCore>>>,
    sizing: ChunkSizing,
    max_chunks: Option<u32>,
    max_layouts: Option<usize>,
    allocator: A,
}

impl<A: Allocator + Clone + core::panic::RefUnwindSafe> core::panic::RefUnwindSafe for LocalMultiPool<A> {}
impl<A: Allocator + Clone + core::panic::RefUnwindSafe> core::panic::UnwindSafe for LocalMultiPool<A> {}

impl LocalMultiPool<Global> {
    /// Creates a local multi pool with default sizing and unbounded growth.
    ///
    /// Production services should use [`builder`](Self::builder) to supply the
    /// application-owned allocator. This constructor suits examples and demos.
    #[must_use]
    pub fn new() -> Self {
        LocalMultiPoolBuilder::new().build()
    }

    /// Starts a [`LocalMultiPoolBuilder`].
    #[must_use]
    pub fn builder() -> LocalMultiPoolBuilder<Global> {
        LocalMultiPoolBuilder::new()
    }
}

impl Default for LocalMultiPool<Global> {
    /// Creates a pool for examples and demos.
    ///
    /// Production services should use [`LocalMultiPool::builder`] to provide
    /// application-owned resources.
    fn default() -> Self {
        Self::new()
    }
}

impl<A: Allocator + Clone> fmt::Debug for LocalMultiPool<A> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct(type_name::<Self>())
            .field("layouts", &self.layouts())
            .field("max_layouts", &self.max_layouts)
            .field("chunks_allocated", &self.chunks_allocated())
            .field("len", &self.len())
            .finish_non_exhaustive()
    }
}

impl<A: Allocator + Clone> LocalMultiPool<A> {
    pub(crate) fn from_parts(sizing: ChunkSizing, max_chunks: Option<u32>, max_layouts: Option<usize>, allocator: A) -> Self {
        Self {
            _not_send_sync: core::marker::PhantomData,
            layouts: UnsafeCell::new(Vec::new()),
            pools: UnsafeCell::new(Vec::new()),
            sizing,
            max_chunks,
            max_layouts,
            allocator,
        }
    }

    /// Returns a pool view from the shared router.
    #[inline]
    fn lookup(&self, layout: Layout) -> Option<LayoutPoolRef<A, LocalCore>> {
        route_lookup(&self.layouts, &self.pools, layout)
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
    #[expect(
        clippy::inline_always,
        reason = "measured: out of line, the call costs more than the routing it wraps"
    )]
    #[inline(always)]
    fn with_pool<T, R>(&self, f: impl FnOnce(LayoutPoolRef<A, LocalCore>) -> Result<R, AllocError>) -> Result<R, AllocError> {
        route_with_pool::<T, R, A, LocalCore>(
            &self.layouts,
            &self.pools,
            self.sizing,
            self.max_chunks,
            self.max_layouts,
            &self.allocator,
            f,
        )
    }

    // ─── introspection ───────────────────────────────────────────────────

    /// Number of internal layout pools the pool has created.
    ///
    /// Types of identical size and alignment share one layout pool, as do types
    /// whose alignments differ only below the width of the slot metadata.
    #[must_use]
    pub fn layouts(&self) -> usize {
        // SAFETY: as for `lookup`.
        unsafe { (*self.layouts.get()).len() }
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
    #[inline]
    fn sum_pools(&self, f: fn(LayoutPoolRef<A, LocalCore>) -> u64) -> u64 {
        route_sum_pools(&self.pools, f)
    }

    /// Returns the number of live detached allocations across every layout.
    ///
    /// Cloning a [`LocalRc`] does not change this count because it does not
    /// create an allocation. Lifetime-bound [`LocalAlloc`] handles are
    /// excluded. The local sum invokes no user code and is exact on the
    /// current thread.
    #[must_use]
    pub fn len(&self) -> u64 {
        self.sum_pools(LayoutPoolRef::len)
    }

    /// `true` if no refcounted allocation is live (see [`len`](Self::len)).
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
        self.with_layout_of::<T, _>(LayoutPoolRef::chunk_size, || {
            let layout = crate::geometry::routing_key::<Cell<u32>>(Layout::new::<T>());
            let stride = crate::geometry::stride::<Cell<u32>>(layout.size(), layout.align());
            crate::layout_pool::effective_chunk_size::<Cell<u32>>(layout, self.sizing.slots_for(stride))
        })
    }

    /// Effective chunk cap in force for `T`'s layout, after clamping. Zero for
    /// a layout too large to pool at all.
    #[must_use]
    pub fn max_chunks_of<T>(&self) -> u32 {
        self.with_layout_of::<T, _>(LayoutPoolRef::max_chunks, || {
            crate::layout_pool::effective_max_chunks(self.chunk_size_of::<T>(), self.max_chunks)
        })
    }

    /// Chunks held for `T`'s layout. Zero for an unseen layout.
    #[must_use]
    pub fn chunks_allocated_of<T>(&self) -> u32 {
        self.with_layout_of::<T, _>(LayoutPoolRef::chunks_allocated, || 0)
    }

    /// Live detached allocations of `T`'s layout. Zero for an unseen layout.
    ///
    /// Cloning a [`LocalRc`] does not create another allocation.
    #[must_use]
    pub fn len_of<T>(&self) -> u64 {
        self.with_layout_of::<T, _>(LayoutPoolRef::len, || 0)
    }

    /// Total slots across allocated chunks of `T`'s layout.
    #[must_use]
    pub fn capacity_of<T>(&self) -> u64 {
        self.with_layout_of::<T, _>(|pool| u64::from(pool.chunks_allocated()) * u64::from(pool.chunk_size()), || 0)
    }

    /// Maximum slots available to `T`'s layout.
    #[must_use]
    pub fn max_capacity_of<T>(&self) -> u64 {
        u64::from(self.max_chunks_of::<T>()) * u64::from(self.chunk_size_of::<T>())
    }

    /// Capacity not occupied by detached allocations of `T`.
    ///
    /// Lifetime-bound [`LocalAlloc`](crate::LocalAlloc) handles are excluded.
    #[must_use]
    pub fn available_of<T>(&self) -> u64 {
        self.capacity_of::<T>().saturating_sub(self.len_of::<T>())
    }

    /// Cumulative chunk and byte totals across every layout pool.
    ///
    /// These totals include chunks grown for [`LocalAlloc`] handles. They are
    /// chunk statistics, unlike [`len`](Self::len), which reports live
    /// detached allocations.
    ///
    /// ```
    /// # fn main() {
    /// # #[cfg(feature = "stats")] {
    /// use plurality::LocalMultiPool;
    ///
    /// let pool = LocalMultiPool::new();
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
    pub fn stats(&self) -> crate::PoolStats {
        crate::PoolStats {
            total_chunks_allocated: self.sum_pools(|pool| u64::from(pool.chunks_allocated())),
            total_bytes_allocated: self.sum_pools(LayoutPoolRef::bytes_allocated),
        }
    }

    /// Applies `found` to the pool serving `T`, or evaluates `absent` when the
    /// layout has not been seen. Never creates a layout pool.
    ///
    /// The view is copied out before `found` runs, so neither closure executes
    /// while a directory borrow is live.
    #[inline]
    fn with_layout_of<T, R>(&self, found: impl FnOnce(LayoutPoolRef<A, LocalCore>) -> R, absent: impl FnOnce() -> R) -> R {
        let layout = crate::geometry::routing_key::<Cell<u32>>(Layout::new::<T>());
        match self.lookup(layout) {
            Some(view) => found(view),
            None => absent(),
        }
    }

    // ─── LocalBox<T> (unique owner) ───────────────────────────────────────────
    //
    // Every entry point below moves its value — or its construction closure —
    // into the routing closure, so a request the router rejects drops what it
    // was given only after every directory borrow has been released. Dropping
    // it may itself allocate from this pool.

    /// Allocates `value` and returns a unique [`LocalBox`](crate::LocalBox).
    ///
    /// # Panics
    /// Panics if allocation fails. Use [`try_alloc_box`](Self::try_alloc_box)
    /// to handle capacity exhaustion and allocator failure.
    ///
    /// ```
    /// use plurality::LocalMultiPool;
    ///
    /// let pool = LocalMultiPool::new();
    /// let value = pool.alloc_box([1_u8, 2, 3]);
    /// assert_eq!(*value, [1, 2, 3]);
    /// ```
    #[inline]
    pub fn alloc_box<T>(&self, value: T) -> LocalBox<T, A> {
        match self.try_alloc_box(value) {
            Ok(b) => b,
            Err(err) => allocation_failed(err),
        }
    }

    /// Allocates a value produced by `f` and returns a unique [`LocalBox`](crate::LocalBox). `f` is
    /// not called if allocation fails.
    ///
    /// # Panics
    /// Panics if allocation fails.
    #[inline]
    pub fn alloc_box_with<T, F: FnOnce() -> T>(&self, f: F) -> LocalBox<T, A> {
        match self.try_alloc_box_with(f) {
            Ok(b) => b,
            Err(err) => allocation_failed(err),
        }
    }

    /// Fallible [`alloc_box`](Self::alloc_box).
    ///
    /// # Errors
    /// Returns [`AllocError`] if no slot is available; `value` is dropped.
    #[inline]
    pub fn try_alloc_box<T>(&self, value: T) -> Result<LocalBox<T, A>, AllocError> {
        self.with_pool::<T, _>(|pool| {
            // SAFETY: the router selected `pool` for `Layout::new::<T>()`,
            // which is `alloc_slot`'s precondition.
            let slot = unsafe { pool.alloc_slot::<T>() }?;
            // SAFETY: `slot` was just popped and is owned exclusively here.
            unsafe { pool.core().occupy_box(slot, value) };
            Ok(LocalBox::from_slot(slot))
        })
    }

    /// Fallible [`alloc_box_with`](Self::alloc_box_with).
    ///
    /// # Errors
    /// Returns [`AllocError`] if no slot is available; `f` is not called.
    #[inline]
    pub fn try_alloc_box_with<T, F: FnOnce() -> T>(&self, f: F) -> Result<LocalBox<T, A>, AllocError> {
        let mut uninit = self.try_alloc_uninit_box::<T>()?;
        // RAII `uninit` frees the slot if `f()` panics, so no capacity leak.
        uninit.write_value(f());
        // SAFETY: the value was just written.
        Ok(unsafe { uninit.assume_init() })
    }

    // ─── LocalAlloc<'pool, T> (unique, lifetime-bound, cheapest) ──────────────

    /// Allocates `value` and returns a [`LocalAlloc`], which borrows the pool.
    ///
    /// This is the cheapest handle but it cannot outlive the pool.
    ///
    /// # Panics
    /// Panics if allocation fails.
    #[inline]
    pub fn alloc<T>(&self, value: T) -> LocalAlloc<'_, T, A> {
        match self.try_alloc(value) {
            Ok(a) => a,
            Err(err) => allocation_failed(err),
        }
    }

    /// Allocates a value produced by `f` and returns a [`LocalAlloc`].
    ///
    /// `f` is not called if allocation fails.
    ///
    /// # Panics
    /// Panics if allocation fails.
    #[inline]
    pub fn alloc_with<T, F: FnOnce() -> T>(&self, f: F) -> LocalAlloc<'_, T, A> {
        match self.try_alloc_with(f) {
            Ok(a) => a,
            Err(err) => allocation_failed(err),
        }
    }

    /// Fallible [`alloc`](Self::alloc).
    ///
    /// # Errors
    /// Returns [`AllocError`] if no slot is available; `value` is dropped.
    #[inline]
    pub fn try_alloc<T>(&self, value: T) -> Result<LocalAlloc<'_, T, A>, AllocError> {
        self.with_pool::<T, _>(|pool| {
            // SAFETY: the router selected `pool` for `Layout::new::<T>()`,
            // which is `alloc_slot`'s precondition.
            let slot = unsafe { pool.alloc_slot::<T>() }?;
            // SAFETY: `slot` was just popped and is owned exclusively here.
            unsafe { occupy_local(slot, value) };
            Ok(LocalAlloc::from_slot(slot))
        })
    }

    /// Fallible [`alloc_with`](Self::alloc_with).
    ///
    /// # Errors
    /// Returns [`AllocError`] if no slot is available; `f` is not called.
    #[inline]
    pub fn try_alloc_with<T, F: FnOnce() -> T>(&self, f: F) -> Result<LocalAlloc<'_, T, A>, AllocError> {
        let mut uninit = self.try_alloc_uninit::<T>()?;
        // RAII `uninit` frees the slot if `f()` panics, so no capacity leak.
        uninit.write(f());
        // SAFETY: the value was just written.
        Ok(unsafe { uninit.assume_init() })
    }

    // ─── LocalRc<T> (shared, non-atomic refcount, !Send) ──────────────────────

    /// Allocates `value` and returns a shared, non-atomically refcounted
    /// [`LocalRc`].
    ///
    /// # Panics
    /// Panics if allocation fails.
    #[inline]
    pub fn alloc_rc<T>(&self, value: T) -> LocalRc<T, A> {
        match self.try_alloc_rc(value) {
            Ok(r) => r,
            Err(err) => allocation_failed(err),
        }
    }

    /// Allocates a value produced by `f` and returns a [`LocalRc`].
    ///
    /// # Panics
    /// Panics if allocation fails.
    #[inline]
    pub fn alloc_rc_with<T, F: FnOnce() -> T>(&self, f: F) -> LocalRc<T, A> {
        match self.try_alloc_rc_with(f) {
            Ok(r) => r,
            Err(err) => allocation_failed(err),
        }
    }

    /// Fallible [`alloc_rc`](Self::alloc_rc).
    ///
    /// # Errors
    /// Returns [`AllocError`] if no slot is available; `value` is dropped.
    #[inline]
    pub fn try_alloc_rc<T>(&self, value: T) -> Result<LocalRc<T, A>, AllocError> {
        self.with_pool::<T, _>(|pool| {
            // SAFETY: the router selected `pool` for `Layout::new::<T>()`,
            // which is `alloc_slot`'s precondition.
            let slot = unsafe { pool.alloc_slot::<T>() }?;
            // SAFETY: `slot` was just popped and is owned exclusively here.
            unsafe { pool.core().occupy(slot, value) };
            Ok(LocalRc::from_slot(slot))
        })
    }

    /// Fallible [`alloc_rc_with`](Self::alloc_rc_with).
    ///
    /// # Errors
    /// Returns [`AllocError`] if no slot is available; `f` is not called.
    #[inline]
    pub fn try_alloc_rc_with<T, F: FnOnce() -> T>(&self, f: F) -> Result<LocalRc<T, A>, AllocError> {
        let mut uninit = self.try_alloc_uninit_rc::<T>()?;
        // RAII `uninit` frees the slot if `f()` panics, so no capacity leak.
        uninit.write_value(f());
        // SAFETY: the value was just written.
        Ok(unsafe { uninit.assume_init() })
    }

    /// Allocates `value` and returns a construction-time pinned [`LocalRc`].
    ///
    /// No ordinary `Rc` to the allocation is exposed before it is pinned,
    /// matching [`alloc::rc::Rc::pin`].
    ///
    /// # Panics
    /// Panics if allocation fails.
    #[inline]
    pub fn alloc_rc_pin<T>(&self, value: T) -> Pin<LocalRc<T, A>>
    where
        A: 'static,
    {
        match self.try_alloc_rc_pin(value) {
            Ok(r) => r,
            Err(err) => allocation_failed(err),
        }
    }

    /// Allocates a value produced by `f` and returns a construction-time pinned
    /// shared [`LocalRc`].
    ///
    /// # Panics
    /// Panics if allocation fails.
    #[inline]
    pub fn alloc_rc_pin_with<T, F: FnOnce() -> T>(&self, f: F) -> Pin<LocalRc<T, A>>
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
    /// # Errors
    /// Returns [`AllocError`] if no slot is available; `value` is dropped.
    #[inline]
    pub fn try_alloc_rc_pin<T>(&self, value: T) -> Result<Pin<LocalRc<T, A>>, AllocError>
    where
        A: 'static,
    {
        let fresh = self.try_alloc_rc(value)?;
        // SAFETY: `fresh` was just constructed here and no alias has escaped.
        Ok(unsafe { LocalRc::into_pin_fresh(fresh) })
    }

    /// Fallible [`alloc_rc_pin_with`](Self::alloc_rc_pin_with).
    ///
    /// # Errors
    /// Returns [`AllocError`] if no slot is available; `f` is not called.
    #[inline]
    pub fn try_alloc_rc_pin_with<T, F: FnOnce() -> T>(&self, f: F) -> Result<Pin<LocalRc<T, A>>, AllocError>
    where
        A: 'static,
    {
        let fresh = self.try_alloc_rc_with(f)?;
        // SAFETY: `fresh` was just constructed here and no alias has escaped.
        Ok(unsafe { LocalRc::into_pin_fresh(fresh) })
    }

    // ─── uninitialized placement ─────────────────────────────────────────

    /// Reserves a slot for `T` and returns an uninitialized [`LocalBox`](crate::LocalBox), for placing
    /// a value directly into pool memory. Call
    /// [`assume_init`](LocalBox::assume_init) once written.
    ///
    /// # Panics
    /// Panics if allocation fails.
    ///
    /// ```
    /// use plurality::LocalMultiPool;
    ///
    /// let pool = LocalMultiPool::new();
    /// let mut slot = pool.alloc_uninit_box::<u64>();
    /// slot.write(7);
    /// // SAFETY: the value was just written.
    /// let value = unsafe { slot.assume_init() };
    /// assert_eq!(*value, 7);
    /// ```
    #[must_use]
    #[inline]
    pub fn alloc_uninit_box<T>(&self) -> LocalBox<MaybeUninit<T>, A> {
        match self.try_alloc_uninit_box::<T>() {
            Ok(b) => b,
            Err(err) => allocation_failed(err),
        }
    }

    /// Fallible [`alloc_uninit_box`](Self::alloc_uninit_box).
    ///
    /// # Errors
    /// Returns [`AllocError`] if no slot is available.
    #[inline]
    pub fn try_alloc_uninit_box<T>(&self) -> Result<LocalBox<MaybeUninit<T>, A>, AllocError> {
        self.with_pool::<T, _>(|pool| {
            // SAFETY: the router selected `pool` for `Layout::new::<T>()`,
            // which is `alloc_slot`'s precondition.
            let slot = unsafe { pool.alloc_slot::<T>() }?;
            // A `Box` never reads the slot refcount, so (like `Alloc`) only
            // the pool refcount needs bumping here.
            pool.core().bump_pool_ref();
            Ok(LocalBox::from_slot(slot.cast::<SlotCell<MaybeUninit<T>, Cell<u32>>>()))
        })
    }

    /// Reserves a slot for `T` and returns an uninitialized [`LocalAlloc`].
    ///
    /// # Panics
    /// Panics if allocation fails.
    #[must_use]
    #[inline]
    pub fn alloc_uninit<T>(&self) -> LocalAlloc<'_, MaybeUninit<T>, A> {
        match self.try_alloc_uninit::<T>() {
            Ok(a) => a,
            Err(err) => allocation_failed(err),
        }
    }

    /// Fallible [`alloc_uninit`](Self::alloc_uninit).
    ///
    /// # Errors
    /// Returns [`AllocError`] if no slot is available.
    #[inline]
    pub fn try_alloc_uninit<T>(&self) -> Result<LocalAlloc<'_, MaybeUninit<T>, A>, AllocError> {
        self.with_pool::<T, _>(|pool| {
            // SAFETY: the router selected `pool` for `Layout::new::<T>()`,
            // which is `alloc_slot`'s precondition.
            let slot = unsafe { pool.alloc_slot::<T>() }?;
            // An `Alloc` never reads the slot refcount (`push_free`
            // overwrites it on drop), so skip initializing it and
            // `pool_refcount`.
            Ok(LocalAlloc::from_slot(slot.cast::<SlotCell<MaybeUninit<T>, Cell<u32>>>()))
        })
    }

    /// Reserves a slot for `T` and returns an uninitialized [`LocalRc`].
    ///
    /// # Panics
    /// Panics if allocation fails.
    #[must_use]
    #[inline]
    pub fn alloc_uninit_rc<T>(&self) -> LocalRc<MaybeUninit<T>, A> {
        match self.try_alloc_uninit_rc::<T>() {
            Ok(r) => r,
            Err(err) => allocation_failed(err),
        }
    }

    /// Fallible [`alloc_uninit_rc`](Self::alloc_uninit_rc).
    ///
    /// # Errors
    /// Returns [`AllocError`] if no slot is available.
    #[inline]
    pub fn try_alloc_uninit_rc<T>(&self) -> Result<LocalRc<MaybeUninit<T>, A>, AllocError> {
        self.with_pool::<T, _>(|pool| {
            // SAFETY: the router selected `pool` for `Layout::new::<T>()`,
            // which is `alloc_slot`'s precondition.
            let slot = unsafe { pool.alloc_slot::<T>() }?;
            // SAFETY: freshly popped; mark occupied without writing a value.
            unsafe { pool.core().mark_occupied(slot) };
            Ok(LocalRc::from_slot(slot.cast::<SlotCell<MaybeUninit<T>, Cell<u32>>>()))
        })
    }
}
