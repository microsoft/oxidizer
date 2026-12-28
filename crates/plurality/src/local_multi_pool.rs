// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

// Parallel family: keep this router in parity with `multi_pool.rs` using the
// checklist in `docs/IMPLEMENTATION.md`, "Parallel-family parity matrix &
// maintenance checklist".

use alloc::rc::Rc as StdRc;
use core::alloc::Layout;
use core::any::type_name;
use core::cell::Cell;
use core::fmt;
use core::mem::MaybeUninit;
use core::pin::Pin;

use allocator_api2::alloc::{Allocator, Global};

#[cfg(any(test, feature = "stats"))]
use crate::PoolStats;
use crate::layout_pool::LayoutPoolRef;
use crate::multi_pool::{
    LayoutSizing, RouteDirectory, RouterConfig, ValidatedChunkSizing, route_sizing_for_layout, route_sum_pools, route_with_layout,
    route_with_pool,
};
use crate::pool::{LocalCore, allocation_failed, occupy_borrowed};
use crate::slot::SlotCell;
use crate::{AllocError, LocalAlloc, LocalBox, LocalMultiPoolBuilder, LocalRc};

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
/// handles also coerce to trait objects and slices. A detached handle recovers
/// its backing pool when it is dropped.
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
    directory: RouteDirectory<A, LocalCore>,
    config: RouterConfig,
    allocator: A,
}

// Directory publication and cleanup use the shared no-live-borrow reservation
// sequence, so panic recovery preserves the key-to-pool invariant. Only the
// allocator can be observed after a caught panic, so it must be unwind safe.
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
            .field("max_layouts", &self.config.max_layouts)
            .field("chunks_allocated", &self.chunks_allocated())
            .field("len", &self.len())
            .finish_non_exhaustive()
    }
}

impl<A: Allocator + Clone> LocalMultiPool<A> {
    pub(crate) fn from_parts(sizing: ValidatedChunkSizing, max_chunks: Option<u32>, max_layouts: Option<usize>, allocator: A) -> Self {
        Self {
            _not_send_sync: core::marker::PhantomData,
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
    #[expect(
        clippy::inline_always,
        reason = "measured: out of line, the call costs more than the routing it wraps"
    )]
    #[inline(always)]
    fn with_pool<'router, T, R>(
        &'router self,
        f: impl FnOnce(LayoutPoolRef<'router, A, LocalCore>) -> Result<R, AllocError>,
    ) -> Result<R, AllocError> {
        route_with_pool::<T, R, A, LocalCore>(&self.directory, &self.config, &self.allocator, f)
    }

    /// Number of internal layout pools the pool has created.
    ///
    /// Types of identical size and alignment share one layout pool, as do types
    /// whose alignments differ only below the width of the slot metadata.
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
    fn sum_pools<'router>(&'router self, f: fn(LayoutPoolRef<'router, A, LocalCore>) -> u64) -> u64 {
        route_sum_pools(&self.directory, f)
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

    /// Returns `true` if no detached allocation is live.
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

    /// Returns the effective chunk cap for `T`'s layout.
    ///
    /// The result is clamped to the layout's representable chunk size. It is
    /// zero when the layout is too large to pool.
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
    /// creating a layout pool. The result saturates at zero. Detached allocations of every value
    /// type routed to the same layout contribute to the count. Lifetime-bound
    /// [`LocalAlloc`] handles can occupy slots included in the result, so a
    /// positive result does not guarantee that another allocation fits.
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
        found: impl FnOnce(LayoutPoolRef<'router, A, LocalCore>) -> R,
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
            // SAFETY: the router produced a fresh exclusive slot with one
            // detached claim for this allocator type.
            Ok(unsafe { LocalBox::from_slot(slot) })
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

    /// Allocates `value` and returns a [`LocalAlloc`], which borrows the pool.
    ///
    /// Its pool borrow avoids detached pool-claim updates, but it cannot outlive
    /// the pool.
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
            unsafe { occupy_borrowed(slot, value) };
            // SAFETY: the router produced an initialized exclusive slot that
            // transfers under this local multi-pool borrow.
            Ok(unsafe { LocalAlloc::from_slot(slot) })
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
            // SAFETY: the router produced an occupied slot with count one and
            // one detached claim for this allocator type.
            Ok(unsafe { LocalRc::from_slot(slot) })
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
        // SAFETY: the freshly allocated `LocalRc` has reference count one and
        // has neither escaped nor been cloned.
        unsafe { uninit.write_value(f()) };
        // SAFETY: the value was just written. This freshly reserved handle
        // never escaped or was cloned, so it is the sole owner, including any
        // type-erased alias.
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

    /// Reserves an uninitialized box slot for in-place construction.
    ///
    /// Call [`assume_init`](LocalBox::assume_init) after writing the value.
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
            // SAFETY: the fresh slot has valid uninitialized payload storage
            // and carries one detached claim.
            Ok(unsafe { LocalBox::from_slot(slot.cast::<SlotCell<MaybeUninit<T>, Cell<u32>>>()) })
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
            // SAFETY: the fresh slot is exclusively claimed and transferred
            // under this local multi-pool borrow.
            Ok(unsafe { LocalAlloc::from_slot(slot.cast::<SlotCell<MaybeUninit<T>, Cell<u32>>>()) })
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
            // SAFETY: the fresh slot is marked occupied with count one and one
            // detached claim for this allocator type.
            Ok(unsafe { LocalRc::from_slot(slot.cast::<SlotCell<MaybeUninit<T>, Cell<u32>>>()) })
        })
    }
}

/// Preserves the allocator lifetime requirement for pinned local multi-pool
/// allocations.
///
/// ```compile_fail
/// use allocator_api2::alloc::Global;
/// use plurality::LocalMultiPool;
///
/// let allocator = Global;
/// let pool = LocalMultiPool::builder().allocator(&allocator).build();
/// _ = pool.alloc_rc_pin(1_u32);
/// ```
///
/// ```compile_fail
/// use allocator_api2::alloc::Global;
/// use plurality::LocalMultiPool;
///
/// let allocator = Global;
/// let pool = LocalMultiPool::builder().allocator(&allocator).build();
/// _ = pool.try_alloc_rc_pin(1_u32);
/// ```
///
/// ```compile_fail
/// use allocator_api2::alloc::Global;
/// use plurality::LocalMultiPool;
///
/// let allocator = Global;
/// let pool = LocalMultiPool::builder().allocator(&allocator).build();
/// _ = pool.alloc_rc_pin_with(|| 1_u32);
/// ```
///
/// ```compile_fail
/// use allocator_api2::alloc::Global;
/// use plurality::LocalMultiPool;
///
/// let allocator = Global;
/// let pool = LocalMultiPool::builder().allocator(&allocator).build();
/// _ = pool.try_alloc_rc_pin_with(|| 1_u32);
/// ```
#[cfg(doctest)]
#[doc(hidden)]
struct LocalMultiPoolPinRequiresStaticAllocator;
