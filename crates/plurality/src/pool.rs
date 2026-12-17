// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

// Parallel family: keep `local_pool.rs` in parity using the checklist in
// `docs/IMPLEMENTATION.md`, "Parallel-family parity matrix & maintenance checklist".

#![expect(
    clippy::multiple_unsafe_ops_per_block,
    reason = "pointer-recovery and slot-lifecycle paths group tightly-coupled unsafe operations under a single documented safety invariant; one block per operation would duplicate that invariant and obscure it"
)]

use alloc::boxed::Box as AllocBox;
use alloc::vec::Vec;
use core::alloc::Layout;
use core::any::type_name;
use core::cell::{Cell, UnsafeCell};
use core::fmt;
use core::marker::PhantomData;
use core::mem::{MaybeUninit, needs_drop};
use core::ops::ControlFlow;
use core::pin::Pin;
use core::ptr::{NonNull, drop_in_place};

use allocator_api2::alloc::{Allocator, Global};

#[cfg(any(test, feature = "stats"))]
use crate::PoolStats;
use crate::atomic::Ordering::{AcqRel, Acquire, Relaxed, Release};
use crate::atomic::{AtomicU32, AtomicUsize, fence};
use crate::chunk::ChunkHeader;
use crate::geometry::{self, RuntimeGeometry, SlotGeometry, TypedGeometry};
use crate::slot::{FREE_END, MAX_POOL_SLOTS, SlotCell};
use crate::{Alloc, AllocError, Arc, Box, PoolBuilder, Rc, directory};

/// Operations that distinguish the thread-safe and single-threaded pool cores.
///
/// # Safety
///
/// An implementation must preserve the pool's free-slot, ownership, and
/// publication invariants. `slot_link_new`, `slot_link_get`, and
/// `slot_link_set` must operate on the same metadata word used by the pool.
/// `pop_free` may invoke `resolve` only with a valid index in an allocated
/// initialized free-list slot, and it must claim that slot exclusively.
/// `push_free` and `splice_chain` must publish valid initialized slot chains.
/// Pool-reference operations must retain the pool while any pool, layout-pool,
/// or detached handle owns a reference, and `release_pool_ref` must return
/// [`ControlFlow::Break`] exactly when the released reference was the final
/// reference. A pool's chunk-count writes must remain confined to the
/// single-threaded, `!Sync` allocation side. Teardown may read the final chunk
/// count and directory entries only after `release_pool_ref` establishes the
/// required synchronization.
pub(crate) unsafe trait PoolCoreOps: Sized {
    /// Stores either an occupied slot's shared-handle count or a free slot's
    /// next global index; see [`SlotCell::refcount`].
    type SlotLink;

    fn slot_link_new(value: u32) -> Self::SlotLink;
    /// # Safety
    /// `slot_link` must be a valid initialized slot link.
    unsafe fn slot_link_get(slot_link: *mut Self::SlotLink) -> u32;
    /// # Safety
    /// `slot_link` must be a valid initialized slot link.
    unsafe fn slot_link_set(slot_link: *mut Self::SlotLink, value: u32);
    fn new() -> Self;
    /// Removes the head slot, resolving its global index without mutation.
    ///
    /// `resolve` may run more than once and must map the supplied global head
    /// index to that slot's address and next global index without reentering
    /// the free-list operations.
    fn pop_free(&self, resolve: impl Fn(u32) -> (NonNull<u8>, u32)) -> Option<NonNull<u8>>;
    /// # Safety
    /// `slot_link` and `global` must identify the same slot, which the caller
    /// exclusively controls and has not published.
    unsafe fn push_free(&self, slot_link: *mut Self::SlotLink, global: u32);
    /// # Safety
    /// `last_link` must address the initialized private chain's tail, and
    /// `base_index` must identify its first slot. The first slot need not be
    /// the base of a chunk.
    unsafe fn splice_chain(&self, last_link: *mut Self::SlotLink, base_index: u32);
    /// Returns the number of claims that keep this pool body alive.
    ///
    /// The owner contributes one claim, each live detached slot contributes
    /// one claim, and borrowed allocations and ordinary shared-handle clones
    /// contribute none. Releasing the final claim permits pool-body teardown.
    fn pool_refcount(&self) -> usize;
    fn bump_pool_ref(&self);
    fn release_pool_ref(&self) -> ControlFlow<()>;
    fn chunks_allocated(&self) -> u32;
    fn set_chunks_allocated(&self, count: u32);
    #[cfg(any(test, feature = "stats"))]
    fn add_bytes_allocated(&self, bytes: usize);
    #[cfg(any(test, feature = "stats"))]
    fn bytes_allocated(&self) -> usize;
}

/// Atomic pool-bookkeeping operations used by [`Pool`].
pub(crate) struct AtomicCore {
    free_head: AtomicU32,
    /// Pool-body claims under the [`PoolCoreOps::pool_refcount`] contract.
    pool_refcount: AtomicUsize,
    chunks_allocated: AtomicU32,
    #[cfg(any(test, feature = "stats"))]
    bytes_allocated: AtomicUsize,
}

/// Non-atomic pool-bookkeeping operations used by [`crate::LocalPool`].
pub(crate) struct LocalCore {
    free_head: Cell<u32>,
    /// Pool-body claims under the [`PoolCoreOps::pool_refcount`] contract.
    pool_refcount: Cell<usize>,
    chunks_allocated: Cell<u32>,
    #[cfg(any(test, feature = "stats"))]
    bytes_allocated: Cell<usize>,
}

// SAFETY: the free list uses acquire/release CAS publication and removes each
// index through one successful CAS. Only the allocation side of [`PoolCore`]
// and [`PoolInner`] can pop, enforcing the exclusive (`&mut self`-equivalent)
// single-popper restriction; concurrent producers only replace the head with a
// different slot. That prevents ABA without a version tag. See
// docs/implementation/pool-body.md, "Claiming a slot".
//
// Atomic pool references account for every owning pool, layout-pool, and
// detached handle; fetch-sub returns Break only for the transition to zero and
// acquires prior releases before teardown. Pool `!Sync` confines allocation
// and chunk-count writes to one thread. Every pool-reference release is
// `Release`, and the final release's `Acquire` fence orders that allocation
// side's chunk-count and directory writes before teardown.
unsafe impl PoolCoreOps for AtomicCore {
    type SlotLink = AtomicU32;

    #[inline]
    fn slot_link_new(value: u32) -> Self::SlotLink {
        AtomicU32::new(value)
    }

    #[inline]
    unsafe fn slot_link_get(slot_link: *mut Self::SlotLink) -> u32 {
        // SAFETY: the caller addresses an initialized atomic.
        unsafe { (*slot_link).load(Relaxed) }
    }

    #[inline]
    unsafe fn slot_link_set(slot_link: *mut Self::SlotLink, value: u32) {
        // SAFETY: the caller addresses an initialized atomic.
        unsafe { (*slot_link).store(value, Relaxed) };
    }

    #[inline]
    fn new() -> Self {
        Self {
            free_head: AtomicU32::new(FREE_END),
            pool_refcount: AtomicUsize::new(1),
            chunks_allocated: AtomicU32::new(0),
            #[cfg(any(test, feature = "stats"))]
            bytes_allocated: AtomicUsize::new(0),
        }
    }

    #[inline]
    fn pop_free(&self, resolve: impl Fn(u32) -> (NonNull<u8>, u32)) -> Option<NonNull<u8>> {
        loop {
            // Acquire observes the Release publication of every link in the
            // chain. Reading `next` from `head` is race- and ABA-free because
            // !Sync confines the allocator side to one popper. Concurrent
            // pushes may replace the head, but cannot remove or reuse `head`.
            let head = self.free_head.load(Acquire);
            if head == FREE_END {
                return None;
            }
            let (slot, next) = resolve(head);
            if
            // #[gamma::skip(cond.always_false, tag = "timeout", reason = "November 4 campaign: this mutation exceeded the test timeout")]
            // AcqRel carries the acquired link publication to the newly
            // exposed head. On failure, `.is_ok()` discards the returned head;
            // the retry immediately reloads the winning head through
            // `free_head.load(Acquire)` at the top of the loop.
            self.free_head.compare_exchange_weak(head, next, AcqRel, Acquire).is_ok() {
                return Some(slot);
            }
        }
    }

    #[inline]
    // A spurious weak-CAS failure cannot be forced deterministically.
    #[cfg_attr(coverage_nightly, coverage(off))]
    unsafe fn push_free(&self, slot_link: *mut Self::SlotLink, global: u32) {
        loop {
            let head = self.free_head.load(Relaxed);
            // SAFETY: the caller owns the free slot.
            unsafe { (*slot_link).store(head, Relaxed) };
            if
            // #[gamma::skip(cond.always_false, cond.negate, result.is_ok_to_is_err, tag = "timeout", reason = "November 4 campaign: this mutation exceeded the test timeout")]
            // Release publishes the stored link to the consumer's Acquire
            // load. Relaxed failure only discards this stale snapshot; the
            // retry links the slot to the next observed head.
            self.free_head.compare_exchange_weak(head, global, Release, Relaxed).is_ok() {
                return;
            }
        }
    }

    // A spurious weak-CAS failure cannot be forced deterministically.
    #[cfg_attr(coverage_nightly, coverage(off))]
    unsafe fn splice_chain(&self, last_link: *mut Self::SlotLink, base_index: u32) {
        loop {
            let head = self.free_head.load(Acquire);
            // SAFETY: the caller owns the private chain.
            unsafe { (*last_link).store(head, Relaxed) };
            if
            // #[gamma::skip(cond.always_false, cond.negate, result.is_ok_to_is_err, tag = "timeout", reason = "November 4 campaign: this mutation exceeded the test timeout")]
            // AcqRel observes the current chain and releases the completed
            // combined chain. On failure, `.is_ok()` discards the returned
            // head; the retry immediately reloads the winning head at the top
            // of the loop before rewriting `*last_link`.
            self.free_head.compare_exchange_weak(head, base_index, AcqRel, Acquire).is_ok() {
                return;
            }
        }
    }

    #[inline]
    fn pool_refcount(&self) -> usize {
        self.pool_refcount.load(Relaxed)
    }

    #[inline]
    fn bump_pool_ref(&self) {
        _ = self.pool_refcount.fetch_add(1, Relaxed);
    }

    #[inline]
    fn release_pool_ref(&self) -> ControlFlow<()> {
        if self.pool_refcount.fetch_sub(1, Release) == 1 {
            fence(Acquire);
            ControlFlow::Break(())
        } else {
            ControlFlow::Continue(())
        }
    }

    #[inline]
    fn chunks_allocated(&self) -> u32 {
        self.chunks_allocated.load(Relaxed)
    }

    #[inline]
    fn set_chunks_allocated(&self, count: u32) {
        self.chunks_allocated.store(count, Relaxed);
    }

    #[cfg(any(test, feature = "stats"))]
    #[inline]
    fn add_bytes_allocated(&self, bytes: usize) {
        self.bytes_allocated.fetch_add(bytes, Relaxed);
    }

    #[cfg(any(test, feature = "stats"))]
    #[inline]
    fn bytes_allocated(&self) -> usize {
        self.bytes_allocated.load(Relaxed)
    }
}

// SAFETY: `LocalCore` is confined to one thread by the `!Send + !Sync` wrappers.
// That removes races between pop, push, splice, chunk publication, and pool
// reference transitions, while the same ownership accounting as `AtomicCore`
// ensures every free-list index is claimed exactly once and Break is returned
// only at the final pool reference.
unsafe impl PoolCoreOps for LocalCore {
    type SlotLink = Cell<u32>;

    #[inline]
    fn slot_link_new(value: u32) -> Self::SlotLink {
        Cell::new(value)
    }

    #[inline]
    unsafe fn slot_link_get(slot_link: *mut Self::SlotLink) -> u32 {
        // SAFETY: the caller addresses an initialized cell.
        unsafe { (*slot_link).get() }
    }

    #[inline]
    unsafe fn slot_link_set(slot_link: *mut Self::SlotLink, value: u32) {
        // SAFETY: the caller addresses an initialized cell.
        unsafe { (*slot_link).set(value) };
    }

    #[inline]
    fn new() -> Self {
        Self {
            free_head: Cell::new(FREE_END),
            pool_refcount: Cell::new(1),
            chunks_allocated: Cell::new(0),
            #[cfg(any(test, feature = "stats"))]
            bytes_allocated: Cell::new(0),
        }
    }

    #[inline]
    fn pop_free(&self, resolve: impl Fn(u32) -> (NonNull<u8>, u32)) -> Option<NonNull<u8>> {
        let head = self.free_head.get();
        if head == FREE_END {
            return None;
        }
        let (slot, next) = resolve(head);
        self.free_head.set(next);
        Some(slot)
    }

    #[inline]
    unsafe fn push_free(&self, slot_link: *mut Self::SlotLink, global: u32) {
        // SAFETY: the caller owns the free slot.
        unsafe { (*slot_link).set(self.free_head.get()) };
        self.free_head.set(global);
    }

    unsafe fn splice_chain(&self, last_link: *mut Self::SlotLink, base_index: u32) {
        // SAFETY: the caller owns the private chain.
        unsafe { (*last_link).set(self.free_head.get()) };
        self.free_head.set(base_index);
    }

    #[inline]
    fn pool_refcount(&self) -> usize {
        self.pool_refcount.get()
    }

    #[inline]
    fn bump_pool_ref(&self) {
        self.pool_refcount.set(
            self.pool_refcount
                .get()
                .checked_add(1)
                .expect("pool reference count is bounded by one lifetime reference per slot plus the pool owner"),
        );
    }

    #[inline]
    fn release_pool_ref(&self) -> ControlFlow<()> {
        let count = self.pool_refcount.get();
        self.pool_refcount.set(count - 1);
        if count == 1 {
            ControlFlow::Break(())
        } else {
            ControlFlow::Continue(())
        }
    }

    #[inline]
    fn chunks_allocated(&self) -> u32 {
        self.chunks_allocated.get()
    }

    #[inline]
    fn set_chunks_allocated(&self, count: u32) {
        self.chunks_allocated.set(count);
    }

    #[cfg(any(test, feature = "stats"))]
    #[inline]
    fn add_bytes_allocated(&self, bytes: usize) {
        self.bytes_allocated.set(
            self.bytes_allocated
                .get()
                .checked_add(bytes)
                .expect("allocated address space bounds bytes"),
        );
    }

    #[cfg(any(test, feature = "stats"))]
    #[inline]
    fn bytes_allocated(&self) -> usize {
        self.bytes_allocated.get()
    }
}

/// Shared, refcounted state behind a pool.
#[repr(C)]
pub(crate) struct PoolCore<C: PoolCoreOps> {
    pub(crate) ops: C,
    /// Returns the core to its concrete `PoolInner<A, G>` type for teardown.
    pub(crate) teardown: unsafe fn(NonNull<Self>),
}

/// A value pointer that retains the core type of its originating pool.
///
/// The marker is zero-sized, so sized values still use one pointer and dynamic
/// values retain only their ordinary pointer metadata. Keeping the core in the
/// type makes refcount recovery and reclamation derive the slot metadata and
/// bookkeeping from the same originating pool.
#[repr(transparent)]
pub(crate) struct ErasedSlot<T: ?Sized, C: PoolCoreOps> {
    value: NonNull<T>,
    _core: PhantomData<fn() -> C>,
}

impl<T: ?Sized, C: PoolCoreOps> Clone for ErasedSlot<T, C> {
    // Required only as the supertrait bound of `Copy`; callers copy `ErasedSlot` by value.
    #[cfg_attr(coverage_nightly, coverage(off))]
    fn clone(&self) -> Self {
        *self
    }
}

impl<T: ?Sized, C: PoolCoreOps> Copy for ErasedSlot<T, C> {}

impl<T: ?Sized, C: PoolCoreOps> ErasedSlot<T, C> {
    /// Constructs a core-typed erased pointer from a transferred payload.
    ///
    /// # Safety
    ///
    /// `value` must address the transferred payload of a live occupied slot
    /// originating from a pool using `C`, and every slot and pool ownership
    /// claim must transfer exactly as the resulting handle requires.
    pub(crate) const unsafe fn from_value(value: NonNull<T>) -> Self {
        Self { value, _core: PhantomData }
    }

    pub(crate) const fn as_non_null(self) -> NonNull<T> {
        self.value
    }

    pub(crate) const fn as_ptr(self) -> *const T {
        self.value.as_ptr()
    }

    /// Returns a shared reference to the payload.
    ///
    /// # Safety
    ///
    /// The slot must remain live and initialized for `'a`, and no exclusive
    /// reference to the payload may exist or be created for that lifetime.
    #[expect(
        clippy::needless_lifetimes,
        reason = "the named lifetime makes the slot-liveness safety contract explicit"
    )]
    pub(crate) unsafe fn as_ref<'a>(&'a self) -> &'a T {
        // SAFETY: guaranteed by the caller.
        unsafe { self.value.as_ref() }
    }

    /// Returns an exclusive reference to the payload.
    ///
    /// # Safety
    ///
    /// The caller must hold the only live slot claim for this pointer and must
    /// not retain another shared or exclusive reference to the payload.
    pub(crate) unsafe fn as_mut(&mut self) -> &mut T {
        // SAFETY: guaranteed by the caller.
        unsafe { self.value.as_mut() }
    }
}

#[inline]
const fn unbounded_chunk_cap(chunk_size: u32, slot_limit: u64) -> u64 {
    slot_limit / chunk_size as u64
}

fn growth_chunk_cap(max_chunks: Option<u32>, chunk_size: u32, slot_limit: u64) -> u64 {
    max_chunks.map_or_else(|| unbounded_chunk_cap(chunk_size, slot_limit), u64::from)
}

#[cfg(test)]
mod growth_tests {
    use super::*;

    #[test]
    fn unbounded_growth_uses_the_actual_chunk_size_at_the_slot_index_ceiling() {
        assert_eq!(growth_chunk_cap(None, 1, MAX_POOL_SLOTS), MAX_POOL_SLOTS);
        assert_eq!(growth_chunk_cap(None, 2, MAX_POOL_SLOTS), MAX_POOL_SLOTS / 2);
        assert_eq!(growth_chunk_cap(Some(17), 2, MAX_POOL_SLOTS), 17);
    }

    #[cfg(not(loom))]
    #[test]
    fn real_growth_passes_the_actual_chunk_size_to_the_slot_ceiling_policy() {
        let mut pool = Pool::<u32>::builder().chunk_size(4).build();
        pool.set_growth_slot_limit(11);
        let values: alloc::vec::Vec<_> = (0..8).map(|value| pool.try_alloc_box(value).unwrap()).collect();
        assert_eq!(pool.chunks_allocated(), 2);
        assert!(pool.try_alloc_box(8).unwrap_err().is_capacity_exhausted());
        assert_eq!(
            values.iter().map(|value| **value).collect::<alloc::vec::Vec<_>>(),
            (0..8).collect::<alloc::vec::Vec<_>>()
        );
    }
}

/// Concrete pool state. `core` is first so its full-provenance pointer can be
/// cast back by the concrete teardown callback stored inside it.
///
/// Carries no element type: the geometry provider `G` supplies every layout
/// number the body needs, and — for a typed pool — the element-type marker.
/// Chunk memory is managed without ever reading or dropping value storage, so
/// the body has no use for the element type beyond its layout.
#[repr(C)]
pub(crate) struct PoolInner<A, G, C: PoolCoreOps> {
    pub(crate) core: PoolCore<C>,
    /// This pool's own address, captured from the pointer its allocation was
    /// created with.
    ///
    /// Every chunk header carries a copy so that the last handle to be dropped
    /// can free the pool. That pointer must be able to deallocate, so it cannot
    /// be derived from a `&self` borrow — such a pointer only permits reads and
    /// interior-mutable writes, and freeing through it is undefined behaviour.
    /// Ref: docs/implementation/pool-body.md, "Pointer recovery".
    pub(crate) me: NonNull<PoolCore<C>>,
    /// Slots per chunk (a power of two).
    pub(crate) chunk_size: u32,
    /// `log2(chunk_size)`.
    pub(crate) shift: u32,
    /// `chunk_size - 1`.
    pub(crate) mask: u32,
    /// Optional cap on the number of chunks.
    pub(crate) max_chunks: Option<u32>,
    /// Memory layout of one chunk (fixed, since `chunk_size` is fixed).
    pub(crate) chunk_layout: Layout,
    /// `chunk_index -> chunk base`. Written only on the allocator thread; read
    /// there on `pop` and (once quiescent) at teardown. `!Sync` is the gate.
    pub(crate) directory: UnsafeCell<Vec<NonNull<ChunkHeader>>>,
    /// Allocator used for chunk allocations.
    pub(crate) allocator: A,
    /// Supplies the slot offsets and stride this pool's chunks are laid out to.
    pub(crate) geometry: G,
}

/// A growable, fixed-slot object pool.
///
/// See the [crate-level documentation](crate) for the concurrency model. The
/// pool is `Send` when the allocator `A` is — whatever `T` is — so it can be
/// moved between threads, but it is **not** `Sync` (only one thread allocates
/// at a time). It produces four handle types — `Box`, `Alloc`, `Arc`, `Rc`.
/// `Box` and `Arc` are `Send` (when `T` and the allocator `A` are), so they may
/// be dropped from any thread; `Alloc` and `Rc` are `!Send` and stay on the
/// allocating thread.
pub struct Pool<T, A: Allocator = Global> {
    inner: NonNull<PoolInner<A, TypedGeometry<T, AtomicU32>, AtomicCore>>,
    /// Test-only slot ceiling used to exercise growth without huge allocations.
    #[cfg(all(test, not(loom)))]
    growth_slot_limit: u64,
}

#[cfg(test)]
#[test]
fn builder_stores_exact_two_slot_layout_and_accepts_slot_index_ceiling() {
    extern crate std;

    let pool = Pool::<u64>::builder().chunk_size(2).max_chunks(u32::MAX / 2).build();
    assert_eq!(
        pool.inner().chunk_layout,
        TypedGeometry::<u64, AtomicU32>::new().chunk_layout(2).unwrap()
    );
    assert_eq!(pool.max_chunks(), Some(u32::MAX / 2));
    std::panic::catch_unwind(|| Pool::<u64>::builder().chunk_size(2).max_chunks(u32::MAX / 2 + 1).build()).unwrap_err();
}

// SAFETY: all cross-thread state in `PoolInner` is atomic; the non-atomic
// directory is only ever touched by the single allocator thread (guaranteed by
// `!Sync`) or at teardown when the pool is quiescent.
//
// There is deliberately no `T: Send` bound. A pool object owns no values:
// every safely reachable value is owned through a handle, and a handle that
// crosses threads carries its own `T: Send` requirement. The pool exposes no
// iteration or drain, so a receiving thread has no route to a value some other
// thread placed here; it can only obtain free slots, which hold no live value.
// Teardown deallocates chunks without ever reading or dropping element
// storage, so it cannot touch a `T` either.
//
// This argument only holds while the pool object stays value-free, so it binds
// future API: no method may yield or drop a pooled value through the pool, and
// the pool may not become `Sync`. Ref: docs/DESIGN.md, invariant 7 ("The pool
// object neither yields nor drops pooled values").
unsafe impl<T, A: Allocator + Send> Send for Pool<T, A> {}

// Pool state transitions leave the pool usable when they unwind. The allocator
// may also be shared with detached handles, so it must itself be safe through
// shared references.
impl<T, A: Allocator + core::panic::RefUnwindSafe> core::panic::RefUnwindSafe for Pool<T, A> {}
impl<T, A: Allocator + core::panic::RefUnwindSafe> core::panic::UnwindSafe for Pool<T, A> {}

impl<T, A: Allocator> fmt::Debug for Pool<T, A> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct(type_name::<Self>())
            .field("chunk_size", &self.chunk_size())
            .field("max_chunks", &self.max_chunks())
            .field("chunks_allocated", &self.chunks_allocated())
            .field("len", &self.len())
            .finish()
    }
}

impl<T> Pool<T, Global> {
    /// Creates a pool with the default chunk size and unbounded growth.
    #[must_use]
    pub fn new() -> Self {
        PoolBuilder::new().build()
    }

    /// Starts a [`PoolBuilder`].
    #[must_use]
    pub fn builder() -> PoolBuilder<T, Global> {
        PoolBuilder::new()
    }
}

impl<T> Default for Pool<T, Global> {
    fn default() -> Self {
        Self::new()
    }
}

impl<T, A: Allocator> Pool<T, A> {
    /// Constructs the initial handle from a fresh pool allocation.
    ///
    /// # Safety
    /// `inner` must come from `Box::into_raw` for a fully initialized unique
    /// value with one pool reference and a published self address.
    pub(crate) unsafe fn from_inner(inner: NonNull<PoolInner<A, TypedGeometry<T, AtomicU32>, AtomicCore>>) -> Self {
        Self {
            inner,
            #[cfg(all(test, not(loom)))]
            growth_slot_limit: MAX_POOL_SLOTS,
        }
    }

    /// Overrides the growth ceiling for focused unit tests.
    #[cfg(all(test, not(loom)))]
    fn set_growth_slot_limit(&mut self, slots: u64) {
        self.growth_slot_limit = slots;
    }

    #[inline]
    fn inner(&self) -> &PoolInner<A, TypedGeometry<T, AtomicU32>, AtomicCore> {
        // SAFETY: `inner` is valid while this `Pool` holds a pool refcount.
        unsafe { self.inner.as_ref() }
    }

    /// Slots per chunk.
    #[must_use]
    pub fn chunk_size(&self) -> u32 {
        self.inner().chunk_size
    }

    /// The chunk cap, if any.
    #[must_use]
    pub fn max_chunks(&self) -> Option<u32> {
        self.inner().max_chunks
    }

    /// Number of chunks allocated so far.
    #[must_use]
    pub fn chunks_allocated(&self) -> u32 {
        self.inner().core.ops.chunks_allocated()
    }

    /// Snapshot of the pool's allocation statistics.
    ///
    /// See [`PoolStats`](crate::PoolStats) for the meaning of each field.
    /// Available under the `stats` crate feature.
    ///
    /// # Examples
    /// ```
    /// # fn main() {
    /// # #[cfg(feature = "stats")] {
    /// use plurality::Pool;
    ///
    /// let pool = Pool::<u64>::builder().chunk_size(4).build();
    /// assert_eq!(pool.stats().total_chunks_allocated, 0);
    ///
    /// let _held = pool.alloc_box(7);
    /// let stats = pool.stats();
    /// assert_eq!(stats.total_chunks_allocated, 1);
    /// assert!(stats.total_bytes_allocated > 0);
    /// # }
    /// # }
    /// ```
    #[cfg(any(test, feature = "stats"))]
    #[cfg_attr(docsrs, doc(cfg(feature = "stats")))]
    #[must_use]
    pub fn stats(&self) -> PoolStats {
        let inner = self.inner();
        PoolStats {
            total_chunks_allocated: u64::from(inner.core.ops.chunks_allocated()),
            total_bytes_allocated: inner.core.ops.bytes_allocated() as u64,
        }
    }

    /// Total slots across allocated chunks (`chunks_allocated * chunk_size`).
    #[must_use]
    pub fn capacity(&self) -> u64 {
        u64::from(self.chunks_allocated()) * u64::from(self.chunk_size())
    }

    /// Maximum capacity (`max_chunks * chunk_size`), or `None` if unbounded.
    #[must_use]
    pub fn max_capacity(&self) -> Option<u64> {
        self.inner().max_chunks.map(|m| u64::from(m) * u64::from(self.chunk_size()))
    }

    /// Number of live detached allocations (`Box`/`Arc`/`Rc`). Approximate
    /// under concurrent frees.
    ///
    /// Lifetime-bound [`Alloc`] handles are **not** counted.
    #[must_use]
    pub fn len(&self) -> u64 {
        // pool_refcount = 1 (the Pool handle) + live detached allocations.
        self.inner().core.ops.pool_refcount().saturating_sub(1) as u64
    }

    /// `true` if there are no live detached allocations (`Alloc` handles are
    /// not counted; see [`len`](Self::len)).
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Free slots in already-allocated chunks. Approximate under concurrency.
    ///
    /// Borrowed `Alloc` handles occupy slots without contributing to
    /// [`len`](Self::len). A positive result therefore does not guarantee that
    /// another allocation will succeed, even without concurrent frees.
    #[must_use]
    pub fn available(&self) -> u64 {
        self.capacity().saturating_sub(self.len())
    }

    // ─── Box<T> (unique owner) ───────────────────────────────────────────

    /// Allocates `value` and returns a unique [`Box`].
    ///
    /// # Panics
    /// Panics if allocation fails. Use [`try_alloc_box`](Self::try_alloc_box)
    /// to handle capacity exhaustion and allocator failure.
    #[inline]
    pub fn alloc_box(&self, value: T) -> Box<T, A> {
        match self.try_alloc_box(value) {
            Ok(b) => b,
            Err(err) => allocation_failed(err),
        }
    }

    /// Allocates a value produced by `f` and returns a unique [`Box`]. `f` is
    /// not called if allocation fails.
    ///
    /// # Panics
    /// Panics if allocation fails.
    #[inline]
    pub fn alloc_box_with<F: FnOnce() -> T>(&self, f: F) -> Box<T, A> {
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
    pub fn try_alloc_box(&self, value: T) -> Result<Box<T, A>, AllocError> {
        match self.alloc_slot() {
            Ok(slot) => {
                // SAFETY: `slot` was just popped and is owned exclusively here.
                unsafe { self.occupy_box(slot, value) };
                // SAFETY: the slot is exclusively claimed and initialized, and
                // `occupy_box` installed the detached handle's pool claim. It
                // came from this `Pool<T, A>`, so `A` is the originating
                // allocator type.
                Ok(unsafe { Box::from_slot(slot) })
            }
            Err(err) => Err(err),
        }
    }

    /// Fallible [`alloc_box_with`](Self::alloc_box_with).
    ///
    /// # Errors
    /// Returns [`AllocError`] if no slot is available; `f` is not called.
    #[inline]
    pub fn try_alloc_box_with<F: FnOnce() -> T>(&self, f: F) -> Result<Box<T, A>, AllocError> {
        let mut uninit = self.try_alloc_uninit_box()?;
        // RAII `uninit` frees the slot if `f()` panics, so no capacity leak.
        uninit.write_value(f());
        // SAFETY: the value was just written.
        Ok(unsafe { uninit.assume_init() })
    }

    // ─── Arc<T> (shared, atomic) ─────────────────────────────────────────

    /// Allocates `value` and returns a shared [`Arc`].
    ///
    /// # Panics
    /// Panics if allocation fails.
    #[inline]
    pub fn alloc_arc(&self, value: T) -> Arc<T, A>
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
    /// Panics if allocation fails.
    #[inline]
    pub fn alloc_arc_with<F: FnOnce() -> T>(&self, f: F) -> Arc<T, A>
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
    /// Returns [`AllocError`] if no slot is available; `value` is dropped.
    #[inline]
    pub fn try_alloc_arc(&self, value: T) -> Result<Arc<T, A>, AllocError>
    where
        T: Send + Sync,
    {
        match self.alloc_slot() {
            Ok(slot) => {
                // SAFETY: `slot` was just popped and is owned exclusively here.
                unsafe { self.occupy(slot, value) };
                // SAFETY: the slot is exclusively claimed, initialized, and
                // has one atomic slot count and one detached pool claim. It
                // came from this `Pool<T, A>`, so `A` is the originating
                // allocator type.
                Ok(unsafe { Arc::from_slot(slot) })
            }
            Err(err) => Err(err),
        }
    }

    /// Fallible [`alloc_arc_with`](Self::alloc_arc_with).
    ///
    /// # Errors
    /// Returns [`AllocError`] if no slot is available; `f` is not called.
    #[inline]
    pub fn try_alloc_arc_with<F: FnOnce() -> T>(&self, f: F) -> Result<Arc<T, A>, AllocError>
    where
        T: Send + Sync,
    {
        let mut uninit = self.try_alloc_uninit_arc()?;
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
    /// Panics if allocation fails.
    #[inline]
    pub fn alloc_arc_pin(&self, value: T) -> Pin<Arc<T, A>>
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
    /// Panics if allocation fails.
    #[inline]
    pub fn alloc_arc_pin_with<F: FnOnce() -> T>(&self, f: F) -> Pin<Arc<T, A>>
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
    /// Returns [`AllocError`] if no slot is available; `value` is dropped.
    #[inline]
    pub fn try_alloc_arc_pin(&self, value: T) -> Result<Pin<Arc<T, A>>, AllocError>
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
    /// Returns [`AllocError`] if no slot is available; `f` is not called.
    #[inline]
    pub fn try_alloc_arc_pin_with<F: FnOnce() -> T>(&self, f: F) -> Result<Pin<Arc<T, A>>, AllocError>
    where
        T: Send + Sync,
        A: 'static,
    {
        let fresh = self.try_alloc_arc_with(f)?;
        // SAFETY: `fresh` was just constructed here and no alias has escaped.
        Ok(unsafe { Arc::into_pin_fresh(fresh) })
    }

    // ─── Alloc<'pool, T> (unique, lifetime-bound) ────────────────────────

    /// Allocates `value` and returns an [`Alloc`] — a unique handle that borrows
    /// the pool. It cannot outlive the pool; its borrow avoids pool-reference
    /// updates during allocation and reclamation.
    ///
    /// # Panics
    /// Panics if allocation fails.
    #[inline]
    pub fn alloc(&self, value: T) -> Alloc<'_, T, A> {
        match self.try_alloc(value) {
            Ok(a) => a,
            Err(err) => allocation_failed(err),
        }
    }

    /// Allocates a value produced by `f` and returns an [`Alloc`]. `f` is not
    /// called if allocation fails.
    ///
    /// # Panics
    /// Panics if allocation fails.
    #[inline]
    pub fn alloc_with<F: FnOnce() -> T>(&self, f: F) -> Alloc<'_, T, A> {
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
    pub fn try_alloc(&self, value: T) -> Result<Alloc<'_, T, A>, AllocError> {
        match self.alloc_slot() {
            Ok(slot) => {
                // SAFETY: `slot` was just popped and is owned exclusively here.
                // #[gamma::skip(call_result.default, reason = "occupy_borrowed returns unit; default_after preserves initialization and its unit result.")]
                unsafe { occupy_borrowed(slot, value) };
                // SAFETY: the slot is exclusively claimed and initialized; the
                // returned handle transfers that ownership under this borrow.
                Ok(unsafe { Alloc::from_slot(slot) })
            }
            Err(err) => Err(err),
        }
    }

    /// Fallible [`alloc_with`](Self::alloc_with).
    ///
    /// # Errors
    /// Returns [`AllocError`] if no slot is available; `f` is not called.
    #[inline]
    pub fn try_alloc_with<F: FnOnce() -> T>(&self, f: F) -> Result<Alloc<'_, T, A>, AllocError> {
        let mut uninit = self.try_alloc_uninit()?;
        // RAII `uninit` frees the slot if `f()` panics, so no capacity leak.
        uninit.write(f());
        // SAFETY: the value was just written.
        Ok(unsafe { uninit.assume_init() })
    }

    // ─── Rc<T> (shared, non-atomic refcount, !Send) ──────────────────────

    /// Allocates `value` and returns a shared, non-atomically refcounted [`Rc`].
    ///
    /// # Panics
    /// Panics if allocation fails.
    #[inline]
    pub fn alloc_rc(&self, value: T) -> Rc<T, A> {
        match self.try_alloc_rc(value) {
            Ok(r) => r,
            Err(err) => allocation_failed(err),
        }
    }

    /// Allocates a value produced by `f` and returns an [`Rc`].
    ///
    /// # Panics
    /// Panics if allocation fails.
    #[inline]
    pub fn alloc_rc_with<F: FnOnce() -> T>(&self, f: F) -> Rc<T, A> {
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
    pub fn try_alloc_rc(&self, value: T) -> Result<Rc<T, A>, AllocError> {
        match self.alloc_slot() {
            Ok(slot) => {
                // SAFETY: `slot` was just popped and is owned exclusively here.
                unsafe { self.occupy(slot, value) };
                // SAFETY: the slot is exclusively claimed, initialized, and
                // has one non-atomic slot count and one detached pool claim.
                // It came from this `Pool<T, A>`, so `A` is the originating
                // allocator type.
                Ok(unsafe { Rc::from_slot(slot) })
            }
            Err(err) => Err(err),
        }
    }

    /// Fallible [`alloc_rc_with`](Self::alloc_rc_with).
    ///
    /// # Errors
    /// Returns [`AllocError`] if no slot is available; `f` is not called.
    #[inline]
    pub fn try_alloc_rc_with<F: FnOnce() -> T>(&self, f: F) -> Result<Rc<T, A>, AllocError> {
        let mut uninit = self.try_alloc_uninit_rc()?;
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
    /// Panics if allocation fails.
    #[inline]
    pub fn alloc_rc_pin(&self, value: T) -> Pin<Rc<T, A>>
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
    /// Panics if allocation fails.
    #[inline]
    pub fn alloc_rc_pin_with<F: FnOnce() -> T>(&self, f: F) -> Pin<Rc<T, A>>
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
    /// Returns [`AllocError`] if no slot is available; `value` is dropped.
    #[inline]
    pub fn try_alloc_rc_pin(&self, value: T) -> Result<Pin<Rc<T, A>>, AllocError>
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
    /// Returns [`AllocError`] if no slot is available; `f` is not called.
    #[inline]
    pub fn try_alloc_rc_pin_with<F: FnOnce() -> T>(&self, f: F) -> Result<Pin<Rc<T, A>>, AllocError>
    where
        A: 'static,
    {
        let fresh = self.try_alloc_rc_with(f)?;
        // SAFETY: `fresh` was just constructed here and no alias has escaped.
        Ok(unsafe { Rc::into_pin_fresh(fresh) })
    }

    // ─── uninitialized placement ─────────────────────────────────────────

    /// Reserves a slot and returns an uninitialized [`Box`], for placing a
    /// value directly into pool memory. Call
    /// [`assume_init`](crate::Box::assume_init) once written.
    ///
    /// # Panics
    /// Panics if allocation fails.
    #[must_use]
    #[inline]
    pub fn alloc_uninit_box(&self) -> Box<MaybeUninit<T>, A> {
        match self.try_alloc_uninit_box() {
            Ok(b) => b,
            Err(err) => allocation_failed(err),
        }
    }

    /// Fallible [`alloc_uninit_box`](Self::alloc_uninit_box).
    ///
    /// # Errors
    /// Returns [`AllocError`] if no slot is available.
    #[inline]
    pub fn try_alloc_uninit_box(&self) -> Result<Box<MaybeUninit<T>, A>, AllocError> {
        match self.alloc_slot() {
            Ok(slot) => {
                // A `Box` never reads the slot refcount, so (like `Alloc`) only
                // the pool refcount needs bumping here.
                self.bump_pool_ref();
                // SAFETY: the fresh slot has valid uninitialized storage and
                // one detached claim for this allocator type.
                Ok(unsafe { Box::from_slot(slot.cast::<SlotCell<MaybeUninit<T>, AtomicU32>>()) })
            }
            Err(err) => Err(err),
        }
    }

    /// Reserves a slot and returns an uninitialized [`Arc`]. Call
    /// [`assume_init`](crate::Arc::assume_init) once written.
    ///
    /// # Panics
    /// Panics if allocation fails.
    #[must_use]
    #[inline]
    pub fn alloc_uninit_arc(&self) -> Arc<MaybeUninit<T>, A>
    where
        T: Send + Sync,
    {
        match self.try_alloc_uninit_arc() {
            Ok(a) => a,
            Err(err) => allocation_failed(err),
        }
    }

    /// Fallible [`alloc_uninit_arc`](Self::alloc_uninit_arc).
    ///
    /// # Errors
    /// Returns [`AllocError`] if no slot is available.
    #[inline]
    pub fn try_alloc_uninit_arc(&self) -> Result<Arc<MaybeUninit<T>, A>, AllocError>
    where
        T: Send + Sync,
    {
        match self.alloc_slot() {
            Ok(slot) => {
                // SAFETY: freshly popped; mark occupied without writing a value.
                unsafe { self.mark_occupied(slot) };
                // SAFETY: the fresh slot has valid uninitialized storage,
                // atomic count one, and one detached pool claim.
                Ok(unsafe { Arc::from_slot(slot.cast::<SlotCell<MaybeUninit<T>, AtomicU32>>()) })
            }
            Err(err) => Err(err),
        }
    }

    /// Reserves a slot and returns an uninitialized [`Alloc`].
    ///
    /// # Panics
    /// Panics if allocation fails.
    #[must_use]
    #[inline]
    pub fn alloc_uninit(&self) -> Alloc<'_, MaybeUninit<T>, A> {
        match self.try_alloc_uninit() {
            Ok(a) => a,
            Err(err) => allocation_failed(err),
        }
    }

    /// Fallible [`alloc_uninit`](Self::alloc_uninit).
    ///
    /// # Errors
    /// Returns [`AllocError`] if no slot is available.
    #[inline]
    pub fn try_alloc_uninit(&self) -> Result<Alloc<'_, MaybeUninit<T>, A>, AllocError> {
        match self.alloc_slot() {
            Ok(slot) => {
                // An `Alloc` never reads the slot refcount (`push_free`
                // overwrites it on drop), so skip initializing it and
                // `pool_refcount`.
                // SAFETY: the fresh slot is exclusively claimed and transferred
                // under this pool's borrow.
                Ok(unsafe { Alloc::from_slot(slot.cast::<SlotCell<MaybeUninit<T>, AtomicU32>>()) })
            }
            Err(err) => Err(err),
        }
    }

    /// Reserves a slot and returns an uninitialized [`Rc`].
    ///
    /// # Panics
    /// Panics if allocation fails.
    #[must_use]
    #[inline]
    pub fn alloc_uninit_rc(&self) -> Rc<MaybeUninit<T>, A> {
        match self.try_alloc_uninit_rc() {
            Ok(r) => r,
            Err(err) => allocation_failed(err),
        }
    }

    /// Fallible [`alloc_uninit_rc`](Self::alloc_uninit_rc).
    ///
    /// # Errors
    /// Returns [`AllocError`] if no slot is available.
    #[inline]
    pub fn try_alloc_uninit_rc(&self) -> Result<Rc<MaybeUninit<T>, A>, AllocError> {
        match self.alloc_slot() {
            Ok(slot) => {
                // SAFETY: freshly popped; mark occupied without writing a value.
                unsafe { self.mark_occupied(slot) };
                // SAFETY: the fresh slot has valid uninitialized storage, count
                // one, and one detached pool claim.
                Ok(unsafe { Rc::from_slot(slot.cast::<SlotCell<MaybeUninit<T>, AtomicU32>>()) })
            }
            Err(err) => Err(err),
        }
    }

    // ─── internals ───────────────────────────────────────────────────────

    /// Writes `value` into a freshly popped slot, marks it occupied, and bumps
    /// the pool refcount.
    ///
    /// # Safety
    /// `slot` must have just been popped off the free list (no other reference
    /// to it exists).
    #[inline]
    unsafe fn occupy(&self, slot: NonNull<SlotCell<T, AtomicU32>>, value: T) {
        // SAFETY: exclusive ownership of the freshly popped slot.
        unsafe { self.inner().core.occupy(slot, value) };
    }

    /// Occupies a slot for a `Box` without initializing its unused slot
    /// refcount; `push_free` overwrites that field on drop.
    ///
    /// # Safety
    /// `slot` must have just been popped off the free list.
    #[inline]
    unsafe fn occupy_box(&self, slot: NonNull<SlotCell<T, AtomicU32>>, value: T) {
        // SAFETY: exclusive ownership of the freshly popped slot.
        unsafe { self.inner().core.occupy_box(slot, value) };
    }

    /// Marks a freshly popped slot occupied (refcount = 1) and bumps the pool
    /// refcount, without writing a value. Used by the shared `Arc`/`Rc` paths.
    ///
    /// # Safety
    /// `slot` must have just been popped off the free list.
    #[inline]
    unsafe fn mark_occupied(&self, slot: NonNull<SlotCell<T, AtomicU32>>) {
        // SAFETY: exclusive ownership of the freshly popped slot.
        unsafe { self.inner().core.mark_occupied(slot) };
    }

    /// Bumps the pool refcount for one new detached allocation (`Box`/`Arc`/`Rc`).
    #[inline]
    fn bump_pool_ref(&self) {
        self.inner().core.bump_pool_ref();
    }

    /// Pops a free slot, growing the pool if necessary. Returns `Err` only if
    /// allocation fails (see [`AllocError`] for the cause).
    #[inline]
    fn alloc_slot(&self) -> Result<NonNull<SlotCell<T, AtomicU32>>, AllocError> {
        #[cfg(all(test, not(loom)))]
        let slot_limit = self.growth_slot_limit;
        #[cfg(not(all(test, not(loom))))]
        let slot_limit = MAX_POOL_SLOTS;

        match self.inner().alloc_slot_with_limit(slot_limit) {
            Ok(slot) => Ok(slot.cast::<SlotCell<T, AtomicU32>>()),
            Err(err) => Err(err),
        }
    }
}

impl<A: Allocator, G, C> PoolInner<A, G, C>
where
    G: SlotGeometry<C::SlotLink>,
    C: PoolCoreOps,
{
    /// Pops a free slot, growing the pool if necessary. Returns the slot's
    /// address, which is also its value's address. Returns `Err` only if the
    /// allocation fails (see [`AllocError`] for the cause).
    #[inline]
    pub(crate) fn alloc_slot(&self) -> Result<NonNull<u8>, AllocError> {
        self.alloc_slot_with_limit(MAX_POOL_SLOTS)
    }

    /// Pops a free slot using the caller's slot-index ceiling.
    #[inline]
    pub(crate) fn alloc_slot_with_limit(&self, slot_limit: u64) -> Result<NonNull<u8>, AllocError> {
        if let Some(slot) = self.pop_free() {
            return Ok(slot);
        }
        self.alloc_slot_by_growing(slot_limit)
    }

    /// The empty-free-list half of [`alloc_slot`](Self::alloc_slot).
    ///
    /// Kept out of line so that the free-list pop stays the fall-through path
    /// and its result stays in a register. Inlining this here costs the hot
    /// path a branch and a spill/reload pair, because the second `pop_free`
    /// below merges with the first through a stack slot.
    #[cold]
    #[inline(never)]
    fn alloc_slot_by_growing(&self, slot_limit: u64) -> Result<NonNull<u8>, AllocError> {
        // `grow` reserves and returns the first slot of the new chunk (or an
        // `AllocError` if the pool can't grow).
        match self.grow(slot_limit) {
            Ok(slot) => Ok(slot),
            // A nested allocation may have published a chunk while ours was in
            // flight, leaving slots free even though growth is no longer
            // possible. That allocation has returned by now, so one more look
            // at the free list settles whether anything is there to hand out.
            // Ref: docs/implementation/reentrancy.md, "Growth".
            Err(err) => self.pop_free().ok_or(err),
        }
    }

    /// Pops a free slot, or returns `None` if the free list is empty.
    #[inline]
    fn pop_free(&self) -> Option<NonNull<u8>> {
        self.core.ops.pop_free(|head| {
            // SAFETY: the core only supplies a live free-list index.
            let slot = unsafe { self.slot_for_global(head) };
            // SAFETY: a free slot's link is initialized.
            let next = unsafe { C::slot_link_get(refcount_of(self.geometry, slot)) };
            (slot, next)
        })
    }

    /// Returns a pointer to a slot's reference count.
    ///
    /// # Safety
    /// `slot` must address a live slot of this pool.
    #[inline]
    unsafe fn refcount_at(&self, slot: NonNull<u8>) -> *mut C::SlotLink {
        // SAFETY: the caller guarantees `slot` belongs to this pool.
        unsafe { refcount_of::<G, C::SlotLink>(self.geometry, slot) }
    }

    /// Maps a global slot index to its slot pointer via the directory. Only
    /// called on the (single) allocator thread.
    ///
    /// # Safety
    /// `g` must be a valid global index for an allocated chunk.
    #[inline]
    unsafe fn slot_for_global(&self, g: u32) -> NonNull<u8> {
        let chunk_no = (g >> self.shift) as usize;
        let offset = (g & self.mask) as usize;
        // SAFETY: single-thread directory access; `chunk_no = g / chunk_size` is
        // `< chunks_allocated == directory.len()` for any valid free-list index.
        let chunk = unsafe {
            let dir = &*self.directory.get();
            *dir.get_unchecked(chunk_no)
        };
        // SAFETY: `offset < chunk_size`. The slot's value is field 0, so the
        // slot address and the value address coincide.
        unsafe { self.geometry.slot_at(chunk, offset) }
    }

    /// Hands an unpublished chunk back to the allocator, reporting `err`.
    ///
    /// # Safety
    /// `ptr` must be a chunk allocation of this pool that was never published
    /// to the directory.
    #[cold]
    unsafe fn discard_chunk<R>(&self, ptr: NonNull<ChunkHeader>, err: AllocError) -> Result<R, AllocError> {
        // SAFETY: the caller guarantees an unpublished chunk of this pool,
        // which is allocated with `chunk_layout`.
        unsafe { self.allocator.deallocate(ptr.cast::<u8>(), self.chunk_layout) };
        Err(err)
    }

    /// Allocates and installs one new chunk, reserves its first slot for the
    /// caller, and splices the rest onto the free list. Returns the reserved
    /// slot, or an [`AllocError`] identifying why the pool cannot grow (capacity
    /// limit vs. allocator failure). Runs only on the allocator thread.
    ///
    /// Growth tolerates the allocator re-entering the pool.
    /// Ref: docs/implementation/reentrancy.md, "Growth".
    #[cold]
    #[inline(never)]
    fn grow(&self, slot_limit: u64) -> Result<NonNull<u8>, AllocError> {
        let n = self.chunk_size;
        // Cap = the user's `max_chunks`, or for an unbounded pool the chunk count
        // that keeps every global index below the `FREE_END` sentinel.
        let cap = growth_chunk_cap(self.max_chunks, n, slot_limit);
        if u64::from(self.core.ops.chunks_allocated()) >= cap {
            return Err(AllocError::CAPACITY_EXHAUSTED);
        }

        // Allocate before claiming anything. Control leaves the pool here, and
        // an allocator that allocates from this pool runs a nested `grow` to
        // completion; deriving the chunk's identity afterwards means it derives
        // it from a count that already includes whatever the nested call
        // published. Ref: docs/implementation/reentrancy.md.
        let ptr = match self.allocator.allocate(self.chunk_layout) {
            Ok(p) => p.cast::<ChunkHeader>(),
            Err(_) => return Err(AllocError::ALLOCATOR_FAILED),
        };

        // Reserve the directory slot the chunk will be published into. This is
        // the last point control leaves the pool, so the publication below
        // cannot allocate and cannot be overtaken. The displaced buffer is
        // freed when this function returns, after publication.
        // SAFETY: no directory borrow is live here, and `!Sync` confines this
        // path to one thread.
        let _displaced = match unsafe { directory::reserve_one(&self.directory) } {
            Ok(displaced) => displaced,
            // SAFETY: `ptr` is the fresh allocation above, never published.
            Err(err) => return unsafe { self.discard_chunk(ptr, err) },
        };

        // Re-read the count now that control is back, and re-check the cap a
        // nested `grow` may have consumed. Without this the pool would overshoot
        // by the reentry depth, and an unbounded pool could derive slot indices
        // that reach the `FREE_END` sentinel.
        let chunks = self.core.ops.chunks_allocated();
        if u64::from(chunks) >= cap {
            // SAFETY: `ptr` is the fresh allocation above, never published.
            return unsafe { self.discard_chunk(ptr, AllocError::CAPACITY_EXHAUSTED) };
        }
        let base_index = chunks * n;

        // Mirrors the assertion in `RouteDirectory::install`: if the reservation
        // above ever stopped covering the push below, the push would reallocate
        // under a live `&mut` rather than fail loudly, and that is an aliasing
        // violation no test in the suite observes.
        debug_assert!(
            // SAFETY: no directory borrow is live here.
            unsafe { directory::has_room(&self.directory) },
            "the reservation above must leave room for this push"
        );

        // SAFETY: `ptr` is a fresh, exclusively owned allocation sized for one
        // chunk; the header and all slots are initialized before publishing.
        // Each slot links to `i + 1`; the last link and slot 0 are fixed up by
        // the splice and caller below. Value storage is deliberately left
        // uninitialized.
        unsafe {
            ptr.as_ptr().write(ChunkHeader {
                // Carries the provenance the pool allocation was created with,
                // so that a handle outliving the pool can free it.
                pool: self.me.cast(),
                base_index,
                chunk_index: chunks,
            });
            for i in 0..n {
                let slot = self.geometry.slot_at(ptr, i as usize);
                self.refcount_at(slot).write(C::slot_link_new(base_index + i + 1));
                self.index_at(slot).write(i);
            }
            // Pushes into the capacity reserved above, so it neither allocates
            // nor panics and needs no guard against a partial publication.
            (&mut *self.directory.get()).push(ptr);
        }
        self.core.ops.set_chunks_allocated(chunks + 1);
        // `Relaxed` suffices: the counter is only read via `stats()`, never to
        // establish a happens-before relationship.
        #[cfg(any(test, feature = "stats"))]
        self.core.ops.add_bytes_allocated(self.chunk_layout.size());

        // Splice the free slots (base_index+1 .. base_index+n-1) onto the head;
        // slot `base_index` is returned to the caller. The atomic core points
        // the private chain's last link at the current head and CAS-publishes
        // its first index; the local core performs those updates directly.
        if n > 1 {
            // SAFETY: `ptr` chunk is live; its last slot is index n-1.
            let last = unsafe { self.geometry.slot_at(ptr, (n - 1) as usize) };
            // SAFETY: `last` is the new chunk's (still-private) final slot.
            unsafe {
                // #[gamma::skip(call_result.default, reason = "splice_chain returns unit; default_after preserves its free-list updates.")]
                self.core.ops.splice_chain(self.refcount_at(last), base_index + 1);
            };
        }
        // SAFETY: slot 0 of the new chunk; never published, so exclusively ours.
        Ok(unsafe { self.geometry.slot_at(ptr, 0) })
    }

    /// Returns a pointer to a slot's in-chunk index.
    ///
    /// # Safety
    /// `slot` must address a live slot of this pool.
    #[inline]
    #[expect(
        clippy::cast_ptr_alignment,
        reason = "the index sits at its natural `u32` alignment within the `#[repr(C)]` slot"
    )]
    unsafe fn index_at(&self, slot: NonNull<u8>) -> *mut u32 {
        // SAFETY: the index follows the refcount within the slot.
        unsafe { slot.as_ptr().add(self.geometry.index_offset()).cast::<u32>() }
    }
}

/// Returns a raw pointer to a slot's refcount, given the slot's address.
///
/// # Safety
/// `slot` must address a live slot laid out by `geometry`.
#[inline]
unsafe fn refcount_of<G: SlotGeometry<S>, S>(geometry: G, slot: NonNull<u8>) -> *mut S {
    // SAFETY: the refcount follows the value within the slot.
    unsafe { slot.as_ptr().add(geometry.refcount_offset()).cast::<S>() }
}

impl<T, A: Allocator> Drop for Pool<T, A> {
    fn drop(&mut self) {
        let inner = self.inner();
        if inner.core.ops.release_pool_ref().is_break() {
            // SAFETY: a zero refcount grants exclusive ownership of the inner.
            // #[gamma::skip(call_result.default, reason = "teardown returns unit; default_after preserves all deallocation effects.")]
            unsafe { teardown(self.inner) };
        }
    }
}

/// Pushes a freed slot back onto the free list and returns the owning pool.
///
/// The atomic core uses an MPSC CAS loop. Its load only needs a recent head
/// value (a stale one just makes the CAS retry), and `Release` publishes the
/// link store to the consumer's `Acquire` load on pop. The local core performs
/// the same transition with direct non-atomic reads and writes.
///
/// # Safety
/// `slot` must be an occupied slot whose value has already been dropped.
/// `C` must be the core selected by the pool that allocated the slot.
#[inline]
unsafe fn push_free<T, C: PoolCoreOps>(slot: NonNull<SlotCell<T, C::SlotLink>>) -> NonNull<PoolCore<C>> {
    // SAFETY: recovery is valid for any live slot from this crate.
    unsafe {
        let index = (*slot.as_ptr()).index;
        let header = TypedGeometry::<T, C::SlotLink>::new().header_of(slot.cast::<u8>(), index);
        let pool = (*header.as_ptr()).pool.cast::<PoolCore<C>>();
        let global = (*header.as_ptr()).base_index + index;
        let inner = pool.as_ref();

        inner.ops.push_free(&raw mut (*slot.as_ptr()).refcount, global);
        pool
    }
}

/// Like [`free_slot`] but for a lifetime-bound `Alloc` or `LocalAlloc`: pushes
/// the slot back **without** touching `pool_refcount` (the handle never held
/// one). The pool's lifetime guarantees the inner is still alive, so no
/// teardown check.
///
/// # Safety
/// `slot` must be an occupied slot originating from a pool using core `C`,
/// whose value has already been dropped.
#[inline]
unsafe fn free_slot_borrowed<T, C: PoolCoreOps>(slot: NonNull<SlotCell<T, C::SlotLink>>) {
    // SAFETY: `slot` originates from a live pool using core `C` (caller contract).
    unsafe {
        _ = push_free::<T, C>(slot);
    }
}

struct ErasedSlotGuard<C: PoolCoreOps> {
    value: NonNull<u8>,
    size: usize,
    align: usize,
    marker: PhantomData<C>,
}

impl<C: PoolCoreOps> Drop for ErasedSlotGuard<C> {
    fn drop(&mut self) {
        // SAFETY: this guard is created only for the final owner of an occupied
        // slot and runs after normal or unwinding destruction of its value.
        // #[gamma::skip(call_result.default, reason = "free_slot_erased returns unit; default_after preserves slot reclamation.")]
        unsafe { free_slot_erased::<C>(self.value, self.size, self.align) };
    }
}

struct BorrowedSlotGuard<T, C: PoolCoreOps> {
    slot: NonNull<SlotCell<T, C::SlotLink>>,
}

impl<T, C: PoolCoreOps> Drop for BorrowedSlotGuard<T, C> {
    fn drop(&mut self) {
        // SAFETY: this guard is created only for the unique local owner and runs
        // after normal or unwinding destruction of its value.
        unsafe { free_slot_borrowed::<T, C>(self.slot) };
    }
}

/// Reclaims a slot from a pointer to its **value** (field 0 of `SlotCell<T>`),
/// for a possibly-unsized `T`, by reconstructing the slot and chunk layout from
/// the value's runtime size and alignment.
///
/// This erased path never names `SlotCell<T>` (which is illegal for unsized
/// `T`), so it can reclaim an unsized handle. For a `Sized` `T`,
/// `size_of_val`/`align_of_val` fold to the same constants the monomorphized
/// path uses, so the arithmetic collapses to the identical offsets.
///
/// # Safety
/// `value` must point at the initialized value of an occupied slot whose last
/// handle is being released; the value must not be accessed afterwards.
/// `C` must be the core selected by the pool that allocated the slot.
#[inline]
pub(crate) unsafe fn drop_and_free_val<T: ?Sized, C: PoolCoreOps>(value: ErasedSlot<T, C>) {
    // SAFETY: `value` refers to an occupied, initialized slot (caller contract).
    unsafe {
        // Read the pointer metadata (size/align) before running the destructor.
        let size = size_of_val(value.as_ref());
        let align = align_of_val(value.as_ref());
        // #[gamma::skip(cond.always_false, reason = "For a type without drop glue, drop_in_place is a no-op and the guard calls the same free_slot_erased function.")]
        if !needs_drop::<T>() {
            // #[gamma::skip(call_result.default, reason = "free_slot_erased returns unit; default_after preserves slot reclamation.")]
            free_slot_erased::<C>(value.as_non_null().cast::<u8>(), size, align);
            return;
        }
        let guard = ErasedSlotGuard::<C> {
            value: value.as_non_null().cast::<u8>(),
            size,
            align,
            marker: PhantomData,
        };
        drop_in_place(value.as_non_null().as_ptr());
        drop(guard);
    }
}

/// Pushes a freed slot back onto the free list and releases the pool refcount,
/// working purely from the value pointer plus the value's `size`/`align` — no
/// `SlotCell<T>` type needed. A [`RuntimeGeometry`] built from the value's exact
/// layout derives the slot metadata offsets and the chunk-header address,
/// yielding the same locations the allocating pool's own geometry evaluates.
/// Ref: docs/implementation/geometry.md.
///
/// # Safety
/// `value` must point at field 0 of an occupied slot; `size`/`align` must be the
/// value's true size and alignment; the value must already have been dropped.
/// `C` must be the core selected by the pool that allocated the slot.
#[inline]
#[expect(
    clippy::cast_ptr_alignment,
    reason = "the reconstructed `SlotCell` fields sit at their natural alignments within the chunk allocation by construction"
)]
unsafe fn free_slot_erased<C: PoolCoreOps>(value: NonNull<u8>, size: usize, align: usize) {
    let geometry = RuntimeGeometry::<C::SlotLink>::new(
        // SAFETY: the caller guarantees these are a live value's true size and
        // alignment, which therefore already satisfy the `Layout` invariants.
        unsafe { Layout::from_size_align_unchecked(size, align) },
    );

    // SAFETY: the addresses below come from the same formulas the geometry
    // evaluates for the concrete `T`, over the same size and alignment, so they
    // resolve to the same locations.
    unsafe {
        let base = value.as_ptr();
        let index = base.add(geometry.index_offset()).cast::<u32>().read();
        let refcount = base.add(geometry.refcount_offset()).cast::<C::SlotLink>();
        let header = geometry.header_of(value, index).as_ref();
        let pool = header.pool.cast::<PoolCore<C>>();
        let global = header.base_index + index;
        let inner = pool.as_ref();

        inner.ops.push_free(refcount, global);
        if inner.ops.release_pool_ref().is_break() {
            (inner.teardown)(pool);
        }
    }
}

/// Returns a raw pointer to the slot link, given a pointer to its value.
///
/// The originating `#[repr(C)]` slot stores its selected `SlotLink` at the
/// geometry offset after the value, which is field zero. The pointer therefore
/// stays valid while the caller's handle keeps the occupied slot alive.
/// Unsizing changes pointer metadata only, so the address still recovers the
/// same slot and initialized link.
///
/// # Safety
/// `value` must point at the valid occupied value of a live slot, and
/// `C::SlotLink` must be the slot-link type selected by the originating pool.
#[inline]
pub(crate) unsafe fn refcount_ptr<T: ?Sized, C: PoolCoreOps>(value: ErasedSlot<T, C>) -> *mut C::SlotLink {
    // SAFETY: `value` is field 0 of the slot, so the refcount follows it.
    // `value.as_ref()` forms a `&T` to the slot's value, which the caller
    // guarantees is a valid, live value for the duration of this call;
    // `size_of_val` then reads only the pointer metadata (length or vtable),
    // not the value's bytes.
    unsafe {
        let refcount_off = geometry::refcount_offset::<C::SlotLink>(size_of_val(value.as_ref()));
        value.as_non_null().as_ptr().cast::<u8>().add(refcount_off).cast()
    }
}

/// Drops and frees a borrowed value without changing the pool refcount.
///
/// # Safety
/// `slot` must be an occupied, initialized slot originating from a pool using
/// core `C` whose borrowed handle is being dropped; its value must not be
/// accessed afterwards.
#[inline]
pub(crate) unsafe fn drop_and_free_borrowed<T, C: PoolCoreOps>(slot: NonNull<SlotCell<T, C::SlotLink>>) {
    // SAFETY: the handle's owner is dropping an occupied slot from a pool using
    // core `C` (caller contract).
    unsafe {
        let guard = BorrowedSlotGuard::<T, C> { slot };
        SlotCell::drop_value(slot);
        drop(guard);
    }
}

/// Frees every chunk, the directory, and the `PoolInner` itself.
///
/// # Safety
/// The pool refcount must have just reached zero; the pool is quiescent.
#[cold]
#[inline(never)]
pub(crate) unsafe fn teardown<A: Allocator, G: SlotGeometry<C::SlotLink>, C: PoolCoreOps>(pool: NonNull<PoolInner<A, G, C>>) {
    // SAFETY: exclusive ownership; chunks were allocated with `chunk_layout`.
    unsafe {
        let inner = pool.as_ref();
        let layout = inner.chunk_layout;
        // `release_pool_ref` uses Release for every decrement and an Acquire
        // fence for the final decrement. That orders all prior `grow` directory
        // publications before teardown without another Acquire load.
        // Re-borrowed per chunk so that no directory borrow is live across the
        // `deallocate` call below, keeping the crate's rule that control never
        // leaves the pool while a directory is borrowed. The length is sampled
        // once rather than re-read per iteration, as `grow` does: teardown runs
        // at refcount zero, so no handle survives through which an allocator
        // could re-enter and publish a chunk.
        // Ref: docs/implementation/reentrancy.md.
        // The Release decrement / Acquire fence pair from the final
        // `release_pool_ref` observes this allocation-side count before
        // teardown, so this read needs no ordering of its own.
        let chunks = inner.core.ops.chunks_allocated() as usize;
        for i in 0..chunks {
            let chunk = (&*inner.directory.get())[i];
            // Loom's instrumented atomics must be dropped, not just freed,
            // or loom reports them leaked. A no-op (compiled out) otherwise.
            #[cfg(loom)]
            for i in 0..inner.chunk_size {
                let slot = inner.geometry.slot_at(chunk, i as usize);
                drop_in_place(refcount_of::<G, C::SlotLink>(inner.geometry, slot));
            }

            inner.allocator.deallocate(chunk.cast::<u8>(), layout);
        }
        drop(AllocBox::from_raw(pool.as_ptr()));
    }
}

/// Restores a type-erased core pointer to its concrete pool type.
///
/// # Safety
/// `core` must be the first field of a live `PoolInner<A, G>` whose refcount
/// just reached zero.
pub(crate) unsafe fn teardown_erased<A: Allocator, G: SlotGeometry<C::SlotLink>, C: PoolCoreOps>(core: NonNull<PoolCore<C>>) {
    // SAFETY: `PoolInner` is `#[repr(C)]` with `core` as its first field, and
    // this monomorphized callback was stored by that exact pool allocation.
    unsafe { teardown::<A, G, C>(core.cast::<PoolInner<A, G, C>>()) };
}

/// Records a freshly allocated pool's own address in its metadata.
///
/// # Safety
/// `raw` must address an initialized `PoolInner` that nothing has borrowed yet,
/// and must carry provenance over the whole pool allocation — it is the pointer
/// teardown eventually frees.
pub(crate) unsafe fn publish_address<A: Allocator, G: SlotGeometry<C::SlotLink>, C: PoolCoreOps>(raw: NonNull<PoolInner<A, G, C>>) {
    // SAFETY: the caller guarantees an initialized, unshared pool allocation.
    // `PoolInner` is `#[repr(C)]` with `core` first, so the cast addresses the
    // core without changing the pointer's provenance.
    unsafe { (*raw.as_ptr()).me = raw.cast::<PoolCore<C>>() };
}

impl<C: PoolCoreOps> PoolCore<C> {
    /// Writes `value` into a freshly popped slot, marks it occupied, and bumps
    /// the pool refcount.
    ///
    /// # Safety
    /// `slot` must have just been popped off this pool's free list (no other
    /// reference to it exists) and must be laid out for `T`.
    #[inline]
    pub(crate) unsafe fn occupy<T>(&self, slot: NonNull<SlotCell<T, C::SlotLink>>, value: T) {
        // SAFETY: exclusive ownership of the freshly popped slot.
        unsafe {
            self.mark_occupied(slot);
            SlotCell::write_value(slot, value);
        }
    }

    /// Occupies a slot for a `Box` without initializing its unused slot
    /// refcount; `push_free` overwrites that field on drop.
    ///
    /// # Safety
    /// As for [`occupy`](Self::occupy).
    #[inline]
    pub(crate) unsafe fn occupy_box<T>(&self, slot: NonNull<SlotCell<T, C::SlotLink>>, value: T) {
        self.bump_pool_ref();
        // SAFETY: exclusive ownership of the freshly popped slot.
        unsafe { SlotCell::write_value(slot, value) };
    }

    /// Marks a freshly popped slot occupied (refcount = 1) and bumps the pool
    /// refcount, without writing a value. Used by the shared `Arc`/`Rc` paths.
    ///
    /// # Safety
    /// As for [`occupy`](Self::occupy).
    #[inline]
    pub(crate) unsafe fn mark_occupied<T>(&self, slot: NonNull<SlotCell<T, C::SlotLink>>) {
        // SAFETY: exclusive ownership of the freshly popped slot.
        unsafe { C::slot_link_set(&raw mut (*slot.as_ptr()).refcount, 1) };
        self.bump_pool_ref();
    }

    /// Bumps the pool refcount for one new refcounted allocation
    /// (`Box`/`Arc`/`Rc`).
    #[inline]
    pub(crate) fn bump_pool_ref(&self) {
        self.ops.bump_pool_ref();
    }
}

/// Occupies a slot for an `Alloc` without touching either refcount. Its borrow
/// keeps the pool alive, and `push_free` overwrites the unused slot refcount on
/// drop.
///
/// # Safety
/// `slot` must have just been popped off a pool's free list and be laid out
/// for `T`.
#[inline]
pub(crate) unsafe fn occupy_borrowed<T, S>(slot: NonNull<SlotCell<T, S>>, value: T) {
    // SAFETY: exclusive ownership of the freshly popped slot.
    unsafe { SlotCell::write_value(slot, value) };
}

#[cold]
#[expect(
    clippy::panic,
    reason = "the panicking `alloc_*` methods document that they panic when allocation fails"
)]
#[inline(never)]
pub(crate) fn allocation_failed(err: AllocError) -> ! {
    panic!("plurality: {err}");
}

/// Preserves the allocator lifetime requirement for pinned pool allocations.
///
/// ```compile_fail
/// use allocator_api2::alloc::Global;
/// use plurality::Pool;
///
/// let allocator = Global;
/// let pool = Pool::<u32>::builder().allocator(&allocator).build();
/// _ = pool.alloc_arc_pin(1);
/// ```
///
/// ```compile_fail
/// use allocator_api2::alloc::Global;
/// use plurality::Pool;
///
/// let allocator = Global;
/// let pool = Pool::<u32>::builder().allocator(&allocator).build();
/// _ = pool.alloc_rc_pin(1);
/// ```
#[cfg(doctest)]
#[doc(hidden)]
struct PoolPinRequiresStaticAllocator;
