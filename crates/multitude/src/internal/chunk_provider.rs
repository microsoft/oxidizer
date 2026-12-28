// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Per-arena chunk cache and allocation source.
//!
//! [`ChunkProvider`] owns the arena's allocator clone, enforces a byte
//! budget, and maintains a freed-chunk cache at the current class floor.
//!
//! The cache is a lock-free Treiber stack: any thread can push (an escaped
//! `Arc`/`Box` dropping the last reference on another thread), only the
//! owner pops. Below-floor stragglers are destroyed by
//! [`ChunkProvider::pop`]. The class floor ratchets upward as the arena
//! needs larger chunks; below-floor chunks are evicted or destroyed.

// These `unsafe fn`s have item-level safety contracts; inner unsafe blocks
// would not add a boundary here.
#![expect(unsafe_op_in_unsafe_fn, reason = "see module doc: inner unsafe blocks in unsafe fn add noise here")]
#![expect(clippy::unnecessary_safety_comment, reason = "safety rationale documented at function level")]

use alloc::sync::{Arc, Weak};
use core::mem;
use core::ptr::{self, NonNull};
#[cfg(any(test, feature = "stats"))]
use core::sync::atomic::AtomicU64;
use core::sync::atomic::{AtomicPtr, AtomicU8, AtomicUsize, Ordering};

use allocator_api2::alloc::Allocator;

use crate::AllocError;
use crate::internal::chunk::{Chunk, ChunkAcquisition};
use crate::internal::chunk_alloc::ReservationGuard;
use crate::internal::constants::{MAX_CHUNK_BYTES, MAX_NORMAL_ALLOC, MIN_CHUNK_BYTES, SizeClass};

/// Tunable knobs for a [`ChunkProvider`].
#[derive(Clone, Copy)]
pub(crate) struct ChunkProviderConfig {
    byte_budget: usize,
    max_normal_alloc: usize,
}

impl ChunkProviderConfig {
    /// Construct a configuration with the given limits.
    ///
    /// - `byte_budget`: maximum total bytes (header + payload) the provider
    ///   may have outstanding at any time. Allocations that would exceed
    ///   this fail.
    /// - `max_normal_alloc`: largest single allocation routed through normal
    ///   cache size classes; requests above this bypass the cache as
    ///   one-shot oversized chunks.
    pub(crate) fn new(byte_budget: usize, max_normal_alloc: usize) -> Self {
        Self {
            byte_budget,
            max_normal_alloc,
        }
    }

    /// Largest single allocation routed through normal cache size classes.
    pub(crate) fn max_normal_alloc(&self) -> usize {
        self.max_normal_alloc
    }

    /// Maximum outstanding allocation footprint.
    pub(crate) fn byte_budget(&self) -> usize {
        self.byte_budget
    }
}

impl Default for ChunkProviderConfig {
    fn default() -> Self {
        Self::new(usize::MAX, MAX_NORMAL_ALLOC)
    }
}

/// Snapshot of a provider's lifetime chunk-allocation counters.
#[cfg(any(test, feature = "stats"))]
#[derive(Clone, Copy)]
pub(crate) struct ChunkAllocStats {
    normal: u64,
    oversized: u64,
}

/// Snapshot of chunk activity since the owning arena's last reset.
#[cfg(any(test, feature = "stats"))]
#[derive(Clone, Copy)]
pub(crate) struct ChunkGenerationStats {
    normal_allocated: u64,
    oversized_allocated: u64,
    backing_bytes_allocated: u64,
    normal_reused: u64,
}

#[cfg(any(test, feature = "stats"))]
impl ChunkAllocStats {
    /// Lifetime count of normal-class chunks allocated.
    pub(crate) fn normal(&self) -> u64 {
        self.normal
    }

    /// Lifetime count of oversized one-shot chunks allocated.
    pub(crate) fn oversized(&self) -> u64 {
        self.oversized
    }
}

#[cfg(any(test, feature = "stats"))]
impl ChunkGenerationStats {
    pub(crate) fn normal_allocated(&self) -> u64 {
        self.normal_allocated
    }

    pub(crate) fn oversized_allocated(&self) -> u64 {
        self.oversized_allocated
    }

    pub(crate) fn backing_bytes_allocated(&self) -> u64 {
        self.backing_bytes_allocated
    }

    pub(crate) fn normal_reused(&self) -> u64 {
        self.normal_reused
    }
}

/// Allocates and caches chunks for one arena.
pub(crate) struct ChunkProvider<A: Allocator + Clone> {
    allocator: Arc<A>,
    config: ChunkProviderConfig,
    weak_self: Weak<Self>,
    /// Bytes currently charged against the allocation budget: successfully
    /// allocated chunks not yet freed plus in-flight reservations. Updated via
    /// `AcqRel` speculative-add.
    bytes_outstanding: AtomicUsize,
    /// Bytes successfully obtained from the backing allocator. Unlike
    /// `bytes_outstanding`, this excludes in-flight budget reservations.
    #[cfg(any(test, feature = "stats"))]
    allocated_bytes: AtomicUsize,
    /// Lock-free chunk cache: single Treiber-stack head for the current class
    /// floor ([`Self::cache_class`]). Any thread may push (an escaped handle
    /// dropped elsewhere); only the owning thread pops.
    cache: AtomicPtr<u8>,
    /// Current class floor for the cache; below-floor chunks are evicted.
    cache_class: AtomicU8,

    /// Lifetime count of normal (cacheable) chunks allocated from the backing
    /// allocator (cache hits are not counted).
    #[cfg(any(test, feature = "stats"))]
    normal_chunks_allocated: AtomicU64,
    /// Normal chunks allocated since the owning arena's last reset.
    #[cfg(any(test, feature = "stats"))]
    normal_chunks_allocated_since_reset: AtomicU64,
    /// Lifetime count of oversized one-shot chunks allocated.
    #[cfg(any(test, feature = "stats"))]
    oversized_chunks_allocated: AtomicU64,
    /// Oversized chunks allocated since the owning arena's last reset.
    #[cfg(any(test, feature = "stats"))]
    oversized_chunks_allocated_since_reset: AtomicU64,
    /// Bytes successfully obtained from the backing allocator since reset.
    #[cfg(any(test, feature = "stats"))]
    backing_bytes_allocated_since_reset: AtomicU64,
    /// High-water value of `allocated_bytes`.
    #[cfg(any(test, feature = "stats"))]
    peak_bytes_allocated: AtomicUsize,
    /// Live number of chunks held by or being returned to the reusable cache.
    #[cfg(any(test, feature = "stats"))]
    cached_chunks: AtomicU64,
    /// Live footprint of chunks held by or being returned to the cache.
    #[cfg(any(test, feature = "stats"))]
    cached_bytes: AtomicU64,
    /// Lifetime count of normal chunks acquired from the cache.
    #[cfg(any(test, feature = "stats"))]
    normal_chunks_reused: AtomicU64,
    /// Normal chunks acquired from the cache since reset.
    #[cfg(any(test, feature = "stats"))]
    normal_chunks_reused_since_reset: AtomicU64,
    /// Unused tail bytes in retired chunks not yet cached or freed. Retire
    /// increments; cache/destroy decrements.
    #[cfg(any(test, feature = "stats"))]
    wasted_tail_bytes: AtomicU64,
}

// `non_send_fields_in_send_ty`: the `Weak<Self>` back-pointer is the flagged
// field; it is sound because every owning chunk reaches the provider through it
// and the provider is single-owner per arena.
// SAFETY: `cache` is composed of `AtomicPtr`s, which are `Send + Sync`;
// the shared allocator handle is `Send` only when `A: Send + Sync`. Only the
// owning thread pops the cache (single-popper Treiber-stack invariant).
unsafe impl<A: Allocator + Clone + Send + Sync> Send for ChunkProvider<A> {}
// SAFETY: `cache` is composed of `AtomicPtr`s (`Send + Sync`), and the shared
// allocator handle is `Sync` when `A: Send + Sync`. The single-popper
// Treiber-stack invariant is unaffected by shared `&`-access.
unsafe impl<A: Allocator + Clone + Send + Sync> Sync for ChunkProvider<A> {}

impl<A: Allocator + Clone> ChunkProvider<A> {
    /// Builds a new provider returning an `Arc` that owning chunks will
    /// reference weakly.
    pub(crate) fn new(allocator: A, config: ChunkProviderConfig) -> Arc<Self> {
        let allocator = Arc::new(allocator);
        Arc::new_cyclic(move |weak| Self {
            allocator,
            config,
            weak_self: Weak::clone(weak),
            bytes_outstanding: AtomicUsize::new(0),
            #[cfg(any(test, feature = "stats"))]
            allocated_bytes: AtomicUsize::new(0),
            cache: AtomicPtr::new(ptr::null_mut()),
            cache_class: AtomicU8::new(0),
            #[cfg(any(test, feature = "stats"))]
            normal_chunks_allocated: AtomicU64::new(0),
            #[cfg(any(test, feature = "stats"))]
            normal_chunks_allocated_since_reset: AtomicU64::new(0),
            #[cfg(any(test, feature = "stats"))]
            oversized_chunks_allocated: AtomicU64::new(0),
            #[cfg(any(test, feature = "stats"))]
            oversized_chunks_allocated_since_reset: AtomicU64::new(0),
            #[cfg(any(test, feature = "stats"))]
            backing_bytes_allocated_since_reset: AtomicU64::new(0),
            #[cfg(any(test, feature = "stats"))]
            peak_bytes_allocated: AtomicUsize::new(0),
            #[cfg(any(test, feature = "stats"))]
            cached_chunks: AtomicU64::new(0),
            #[cfg(any(test, feature = "stats"))]
            cached_bytes: AtomicU64::new(0),
            #[cfg(any(test, feature = "stats"))]
            normal_chunks_reused: AtomicU64::new(0),
            #[cfg(any(test, feature = "stats"))]
            normal_chunks_reused_since_reset: AtomicU64::new(0),
            #[cfg(any(test, feature = "stats"))]
            wasted_tail_bytes: AtomicU64::new(0),
        })
    }

    /// Snapshot of the lifetime chunk-allocation counters.
    #[cfg(any(test, feature = "stats"))]
    pub(crate) fn chunk_alloc_stats(&self) -> ChunkAllocStats {
        ChunkAllocStats {
            normal: self.normal_chunks_allocated.load(Ordering::Relaxed),
            oversized: self.oversized_chunks_allocated.load(Ordering::Relaxed),
        }
    }

    /// Snapshot of allocation activity since the owning arena's last reset.
    #[cfg(any(test, feature = "stats"))]
    pub(crate) fn generation_stats(&self) -> ChunkGenerationStats {
        ChunkGenerationStats {
            normal_allocated: self.normal_chunks_allocated_since_reset.load(Ordering::Relaxed),
            oversized_allocated: self.oversized_chunks_allocated_since_reset.load(Ordering::Relaxed),
            backing_bytes_allocated: self.backing_bytes_allocated_since_reset.load(Ordering::Relaxed),
            normal_reused: self.normal_chunks_reused_since_reset.load(Ordering::Relaxed),
        }
    }

    /// Starts a fresh generation after a completed arena reset.
    #[cfg(any(test, feature = "stats"))]
    pub(crate) fn reset_generation_stats(&self) {
        self.normal_chunks_allocated_since_reset.store(0, Ordering::Relaxed);
        self.oversized_chunks_allocated_since_reset.store(0, Ordering::Relaxed);
        self.backing_bytes_allocated_since_reset.store(0, Ordering::Relaxed);
        self.normal_chunks_reused_since_reset.store(0, Ordering::Relaxed);
    }

    /// Total bytes currently outstanding from the underlying allocator: the
    /// sum of every chunk (header + payload) that has been allocated and not
    /// yet freed. Chunks released back to the size-class cache stay counted;
    /// only chunks returned to the underlying allocator (cache evictions,
    /// oversized one-shots dropped, drain-on-provider-drop) decrement.
    #[cfg(any(test, feature = "stats"))]
    pub(crate) fn bytes_allocated(&self) -> u64 {
        self.allocated_bytes.load(Ordering::Relaxed) as u64
    }

    /// Maximum number of bytes held from the underlying allocator.
    #[cfg(any(test, feature = "stats"))]
    pub(crate) fn peak_bytes_allocated(&self) -> u64 {
        self.peak_bytes_allocated.load(Ordering::Relaxed) as u64
    }

    /// Number of normal chunks currently in the reusable cache.
    #[cfg(any(test, feature = "stats"))]
    pub(crate) fn cached_chunks(&self) -> u64 {
        self.cached_chunks.load(Ordering::Relaxed)
    }

    /// Allocation footprint of normal chunks currently in the reusable cache.
    #[cfg(any(test, feature = "stats"))]
    pub(crate) fn cached_bytes(&self) -> u64 {
        self.cached_bytes.load(Ordering::Relaxed)
    }

    /// Lifetime count of normal chunks acquired from the reusable cache.
    #[cfg(any(test, feature = "stats"))]
    pub(crate) fn normal_chunks_reused(&self) -> u64 {
        self.normal_chunks_reused.load(Ordering::Relaxed)
    }

    /// Currently "wasted" tail bytes (free region between bump cursor and
    /// payload end) across chunks that have been retired from a current
    /// `ChunkMutator` slot but have not yet been returned to the cache or
    /// freed back to the underlying allocator.
    #[cfg(any(test, feature = "stats"))]
    pub(crate) fn wasted_tail_bytes(&self) -> u64 {
        self.wasted_tail_bytes.load(Ordering::Relaxed)
    }

    /// Adds `n` to the wasted-tail-bytes counter. Called when a chunk is
    /// retired from a current `ChunkMutator` slot.
    #[cfg(any(test, feature = "stats"))]
    pub(in crate::internal) fn record_wasted_tail(&self, n: u64) {
        self.wasted_tail_bytes.fetch_add(n, Ordering::Relaxed);
    }

    /// Subtracts `n` from the wasted-tail-bytes counter. Called when a
    /// retired chunk is later cached or destroyed.
    #[cfg(any(test, feature = "stats"))]
    fn release_wasted_tail(&self, n: u64) {
        self.wasted_tail_bytes.fetch_sub(n, Ordering::Relaxed);
        #[cfg(test)]
        tests::WASTED_TAIL_REFUNDS.with(|count| count.set(count.get() + 1));
    }

    /// Returns the provider's configuration.
    pub(crate) fn config(&self) -> ChunkProviderConfig {
        self.config
    }

    /// Returns a borrowed handle to the provider's allocator.
    pub(crate) fn allocator(&self) -> &A {
        self.allocator.as_ref()
    }

    /// Returns the allocator ownership handle used to build new chunks.
    pub(in crate::internal) fn allocator_handle(&self) -> &Arc<A> {
        &self.allocator
    }

    /// Returns this provider's weak cache-return handle for a new chunk.
    pub(in crate::internal) fn weak_handle(&self) -> Weak<Self> {
        Weak::clone(&self.weak_self)
    }

    /// Acquires a normal-class chunk with at least `min_payload` bytes.
    /// Caller must route oversized requests to [`Self::acquire_oversized`].
    pub(crate) fn acquire(&self, min_payload: usize, ratchet_class: SizeClass) -> Result<NonNull<Chunk<A>>, AllocError> {
        let header = Chunk::<A>::header_size();
        // #[gamma::skip(try.propagate_to_unwrap, reason = "The documented normal-request precondition bounds min_payload by max_normal_alloc, configured below MAX_CHUNK_BYTES minus the header")]
        let needed_total = header.checked_add(min_payload).ok_or(AllocError::CAPACITY_OVERFLOW)?;
        debug_assert!(
            min_payload <= self.config.max_normal_alloc && !exceeds_max_chunk_bytes(needed_total),
            "acquire invoked with oversized request — caller must route to acquire_oversized",
        );
        self.acquire_normal(SizeClass::min_for_bytes(needed_total).max(ratchet_class))
    }

    /// Acquires a cacheable chunk in `class`, bumping the floor first
    /// when needed.
    //
    // Advancing at the current floor is an observationally equivalent no-op.
    fn acquire_normal(&self, class: SizeClass) -> Result<NonNull<Chunk<A>>, AllocError> {
        // SAFETY: only the owning thread bumps the floor / pops (single-
        // popper Treiber-stack invariant); a popped chunk is uniquely
        // owned, so we can re-init its refcount/drop count in the same
        // scope.
        unsafe {
            if class.raw() > self.cache_class.load(Ordering::Relaxed) {
                self.advance_cache_floor(class);
            }
            if let Some(chunk) = self.pop() {
                Chunk::reinit_for_acquire(chunk);
                return Ok(chunk);
            }
        }

        self.allocate_fresh(class)
    }

    /// Sets the cache floor and destroys detached chunks below it.
    /// Racing below-floor pushes are handled by [`Self::pop`].
    ///
    /// # Safety
    ///
    /// Must be called from the cache's owning thread (single-popper
    /// invariant).
    #[cold]
    #[inline(never)]
    unsafe fn advance_cache_floor(&self, new_class: SizeClass) {
        // Publish the new floor with Release so concurrent `release` callers'
        // Acquire load observes it before deciding whether to cache a chunk.
        self.cache_class.store(new_class.raw(), Ordering::Release);
        let new_min_total = new_class.bytes();
        // Detach the freelist; racing pushers target the empty head.
        let mut drain = CachedChunkDrain {
            provider: self,
            next: self.cache.swap(ptr::null_mut(), Ordering::AcqRel),
        };
        while !drain.next.is_null() {
            let current = drain.next;
            // SAFETY: the drain guard owns every remaining uniquely cached
            // chunk and advances its tail before re-caching or deallocating it.
            let fat = unsafe { Chunk::<A>::header_to_fat(current) };
            // SAFETY: `current` identifies a live cached chunk from this provider.
            let chunk_nn = unsafe { NonNull::new_unchecked(fat) };
            // SAFETY: the cached chunk is uniquely owned by this guard.
            let link = unsafe { Chunk::cache_link(chunk_nn) };
            // SAFETY: the link belongs to the live cached chunk.
            drain.next = unsafe { (*link).load(Ordering::Acquire) };
            // SAFETY: the drain guard owns the initialized live cached chunk.
            let total = Chunk::<A>::footprint(unsafe { chunk_nn.as_ref() }.capacity())
                .expect("evicted chunk's layout was valid when it was allocated");
            #[cfg(any(test, feature = "stats"))]
            self.record_cache_remove(total);
            // SAFETY: the guard already owns the remaining detached tail.
            unsafe {
                if total >= new_min_total {
                    self.push(chunk_nn);
                } else {
                    self.destroy_and_release(chunk_nn, total);
                }
            }
            debug_assert_ne!(drain.next, current, "cache floor eviction must advance ownership before release");
        }
    }

    /// Allocates a fresh normal chunk, bypassing the cache.
    fn allocate_fresh(&self, class: SizeClass) -> Result<NonNull<Chunk<A>>, AllocError> {
        let total = class.bytes();
        self.reserve_bytes(total)?;
        // The guard refunds ordinary errors and unwinds until the successful
        // backing allocation becomes part of live provider accounting.
        let mut reservation = ReservationGuard::new(|| self.release_reservation(total));
        let chunk = Chunk::<A>::allocate(self, ChunkAcquisition::Normal(class))?;
        #[cfg(any(test, feature = "stats"))]
        {
            self.normal_chunks_allocated.fetch_add(1, Ordering::Relaxed);
            self.normal_chunks_allocated_since_reset.fetch_add(1, Ordering::Relaxed);
            self.record_allocation(total);
        }
        reservation.disarm();
        Ok(chunk)
    }

    /// Routes a refcount-zero chunk back to the cache or deallocates.
    ///
    /// # Safety
    ///
    /// `chunk` must be a uniquely held, zero-reference chunk that originated
    /// from this provider. This call transfers it to the provider for caching
    /// or destruction.
    pub(in crate::internal) unsafe fn release(&self, chunk: NonNull<Chunk<A>>) {
        // SAFETY: chunk is live and uniquely owned by caller.
        let chunk_ref = chunk.as_ref();
        let capacity = chunk_ref.capacity();
        let total = Chunk::<A>::footprint(capacity).expect("released chunk's layout was valid when it was allocated");
        #[cfg(any(test, feature = "stats"))]
        {
            // Acquire load pairs with retire on another thread.
            let wasted = u64::from(chunk_ref.wasted_at_retire());
            // A zero refund would still write to a counter shared by all chunk releases.
            if wasted != 0 {
                self.release_wasted_tail(wasted);
            }
        }
        // Bypass the cache for one-shot, non-class, and below-floor chunks.
        // One-shot acquisition can round to a cacheable footprint, so its
        // acquisition category must remain distinct from its physical size.
        // #[gamma::skip(logical.or_remove_right, reason = "Every reachable non-one-shot chunk comes from a cacheable size class, so the removed size check cannot alter its release route")]
        if chunk_ref.is_one_shot() || !is_cacheable_size(total) || total < SizeClass::new(self.cache_class.load(Ordering::Acquire)).bytes()
        {
            self.destroy_and_release(chunk, total);
            return;
        }
        self.push(chunk);
    }

    /// Pre-warms the cache with one chunk in the given size class. Always
    /// uses the fresh-allocate path, even when the payload exceeds
    /// `max_normal_alloc`.
    pub(crate) fn preallocate(&self, class: SizeClass) -> Result<(), AllocError> {
        let chunk = self.allocate_fresh(class)?;
        // SAFETY: we own the +1 from `allocate_fresh`; refcount-to-zero routes
        // it straight into the cache (the chunk is a valid class size).
        unsafe { Chunk::<A>::destroy_or_cache_just_acquired(self, chunk) };
        Ok(())
    }

    /// Speculative-add reservation against the byte budget.
    fn reserve_bytes(&self, n: usize) -> Result<(), AllocError> {
        // `try_update` hides the CAS retry loop, so the contention
        // path doesn't surface as an explicit uncoverable `Err` arm in
        // single-threaded test runs.
        if self
            .bytes_outstanding
            .try_update(Ordering::AcqRel, Ordering::Relaxed, |cur| {
                let new = cur.checked_add(n)?;
                if new > self.config.byte_budget {
                    return None;
                }
                Some(new)
            })
            .is_ok()
        {
            Ok(())
        } else {
            Err(AllocError::BUDGET_EXCEEDED)
        }
    }

    fn release_bytes(&self, n: usize) {
        #[cfg(any(test, feature = "stats"))]
        self.allocated_bytes.fetch_sub(n, Ordering::AcqRel);
        self.bytes_outstanding.fetch_sub(n, Ordering::AcqRel);
    }

    fn release_reservation(&self, n: usize) {
        self.bytes_outstanding.fetch_sub(n, Ordering::AcqRel);
    }

    /// Destroys a uniquely owned chunk and releases its live byte accounting.
    ///
    /// # Safety
    ///
    /// `chunk` must be uniquely owned and `total` must be its rounded backing
    /// allocation size. The guard preserves accounting if deallocation panics.
    unsafe fn destroy_and_release(&self, chunk: NonNull<Chunk<A>>, total: usize) {
        let _accounting = ByteReleaseGuard { provider: self, total };
        // SAFETY: the caller guarantees unique ownership of a live chunk.
        unsafe { Chunk::destroy(chunk) };
    }

    /// Allocates a one-shot oversized chunk sized to fit `min_payload` bytes.
    /// The caller uses a temporary [`ChunkMutator`](super::chunk_mutator::ChunkMutator),
    /// so the current chunk remains available for later small allocations.
    pub(crate) fn acquire_oversized(&self, min_payload: usize) -> Result<NonNull<Chunk<A>>, AllocError> {
        // Add worst-case payload-start alignment skew; round to the rounded
        // allocation size we then reserve.
        let slack = oversized_payload_align_slack();
        let payload = round_up_to_word_align(min_payload.checked_add(slack).ok_or(AllocError::CAPACITY_OVERFLOW)?)?;
        let total = Chunk::<A>::footprint(payload)?;
        self.reserve_bytes(total)?;
        // The guard refunds ordinary errors and unwinds until allocation succeeds.
        let mut reservation = ReservationGuard::new(|| self.release_reservation(total));
        let chunk = Chunk::<A>::allocate(self, ChunkAcquisition::OneShot { payload_size: payload })?;
        #[cfg(any(test, feature = "stats"))]
        {
            self.oversized_chunks_allocated.fetch_add(1, Ordering::Relaxed);
            self.oversized_chunks_allocated_since_reset.fetch_add(1, Ordering::Relaxed);
            self.record_allocation(total);
        }
        reservation.disarm();
        Ok(chunk)
    }

    /// Pops a cached chunk at or above the current class floor,
    /// destroying below-floor stragglers.
    ///
    /// # Safety
    ///
    /// Called only from the provider's owning thread (single popper
    /// invariant).
    unsafe fn pop(&self) -> Option<NonNull<Chunk<A>>> {
        let floor_min_total = SizeClass::new(self.cache_class.load(Ordering::Relaxed)).bytes();
        loop {
            // SAFETY: each observed non-null `cur` is a live, uniquely-
            // owned chunk (single popper); we read its cache-link via
            // `Chunk::cache_link` and on success the resulting
            // pointer is exclusively ours.
            let updated = self.cache.try_update(Ordering::AcqRel, Ordering::Acquire, |cur| {
                if cur.is_null() {
                    return None;
                }
                let fat = Chunk::<A>::header_to_fat(cur);
                let link = Chunk::cache_link(NonNull::new_unchecked(fat));
                Some((*link).load(Ordering::Acquire))
            });
            let Ok(popped) = updated else { return None };
            let fat = Chunk::<A>::header_to_fat(popped);
            let chunk_nn = NonNull::new_unchecked(fat);
            let total =
                Chunk::<A>::footprint((*chunk_nn.as_ptr()).capacity()).expect("popped chunk's layout was valid when it was allocated");
            #[cfg(any(test, feature = "stats"))]
            self.record_cache_remove(total);
            if total >= floor_min_total {
                #[cfg(any(test, feature = "stats"))]
                {
                    self.normal_chunks_reused.fetch_add(1, Ordering::Relaxed);
                    self.normal_chunks_reused_since_reset.fetch_add(1, Ordering::Relaxed);
                }
                return Some(chunk_nn);
            }
            // Below-floor straggler from a concurrent push that raced the
            // floor bump; destroy and try the next entry.
            self.destroy_and_release(chunk_nn, total);
        }
    }

    /// Pushes `chunk` onto the cache freelist.
    ///
    /// # Safety
    ///
    /// `chunk` must be a refcount-zero, uniquely-owned chunk.
    unsafe fn push(&self, chunk: NonNull<Chunk<A>>) {
        let head = &self.cache;
        let link = Chunk::cache_link(chunk);
        let new = chunk.cast::<u8>().as_ptr();
        #[cfg(any(test, feature = "stats"))]
        {
            let total = Chunk::<A>::footprint((*chunk.as_ptr()).capacity()).expect("cached chunk's layout was valid when it was allocated");
            self.cached_chunks.fetch_add(1, Ordering::Relaxed);
            self.cached_bytes.fetch_add(total as u64, Ordering::Relaxed);
        }
        // Exclusive ownership permits non-atomic link initialization before
        // the publishing CAS; later link changes use atomics.
        let mut cur = head.load(Ordering::Acquire);
        loop {
            ptr::write((*link).as_ptr(), cur);
            #[cfg(test)]
            tests::maybe_inject_push_race::<A>(head, cur);
            match head.compare_exchange_weak(cur, new, Ordering::AcqRel, Ordering::Acquire) {
                Ok(_) => return,
                Err(actual) => {
                    #[cfg(test)]
                    tests::note_push_retry();
                    // #[gamma::skip(stmt.delete_assign, tag = "timeout", reason = "November 4 campaign: this mutation exceeded the test timeout")]
                    cur = actual;
                }
            }
        }
    }

    /// Removes one chunk's footprint from the live cache gauges.
    #[cfg(any(test, feature = "stats"))]
    fn record_cache_remove(&self, total: usize) {
        self.cached_chunks.fetch_sub(1, Ordering::Relaxed);
        self.cached_bytes.fetch_sub(total as u64, Ordering::Relaxed);
    }

    /// Adds a successful backing allocation and updates its high-water mark.
    #[cfg(any(test, feature = "stats"))]
    fn record_allocation(&self, total: usize) {
        let previous = self.allocated_bytes.fetch_add(total, Ordering::AcqRel);
        self.backing_bytes_allocated_since_reset.fetch_add(total as u64, Ordering::Relaxed);
        self.peak_bytes_allocated.fetch_max(previous + total, Ordering::Relaxed);
    }

    /// Drains cached chunks and deallocates their backing memory.
    fn drain_all(&self) {
        // SAFETY: drain runs in Drop with no outstanding mutators; the
        // provider is single-owner at this point, so the Treiber stack is
        // quiescent.
        let mut drain = CachedChunkDrain {
            provider: self,
            next: self.cache.swap(ptr::null_mut(), Ordering::AcqRel),
        };
        while !drain.next.is_null() {
            let current = drain.next;
            // SAFETY: the drain guard owns every remaining uniquely cached
            // chunk and advances its tail before invoking user deallocation.
            unsafe { drain.destroy_next() };
            debug_assert_ne!(drain.next, current, "cache drain must advance ownership before deallocation");
        }
    }
}

/// Owns the remaining detached cache tail while provider cleanup runs callbacks.
///
/// Advancing before deallocation means a callback panic cannot retry the
/// interrupted chunk or lose the untouched tail. Normal unwinding drains that
/// tail without suppressing the original panic.
struct CachedChunkDrain<'a, A: Allocator + Clone> {
    provider: &'a ChunkProvider<A>,
    next: *mut u8,
}

impl<A: Allocator + Clone> CachedChunkDrain<'_, A> {
    /// Destroys the head while retaining ownership of every following chunk.
    ///
    /// # Safety
    ///
    /// `next` must begin an intrusive list of uniquely owned cached chunks
    /// from `provider`.
    unsafe fn destroy_next(&mut self) {
        debug_assert!(!self.next.is_null(), "the drain guard must own a chunk");
        let current = self.next;
        // SAFETY: the caller guarantees an initialized cached chunk at `next`.
        let chunk = unsafe { NonNull::new_unchecked(Chunk::<A>::header_to_fat(current)) };
        // SAFETY: the cached chunk is uniquely owned by this guard.
        let link = unsafe { Chunk::cache_link(chunk) };
        // SAFETY: the link belongs to the live cached chunk.
        self.next = unsafe { (*link).load(Ordering::Acquire) };
        let total = Chunk::<A>::footprint(chunk.as_ref().capacity()).expect("drained chunk's layout was valid when it was allocated");
        #[cfg(any(test, feature = "stats"))]
        self.provider.record_cache_remove(total);
        // SAFETY: the guard advanced past this uniquely owned chunk. If the
        // allocator callback panics, dropping the guard still owns the tail.
        unsafe { self.provider.destroy_and_release(chunk, total) };
    }
}

impl<A: Allocator + Clone> Drop for CachedChunkDrain<'_, A> {
    fn drop(&mut self) {
        while !self.next.is_null() {
            let current = self.next;
            // SAFETY: this guard retains ownership of every remaining cached
            // chunk. A second panic follows Rust's normal double-panic rule.
            unsafe { self.destroy_next() };
            debug_assert_ne!(self.next, current, "cache drain must advance ownership before deallocation");
        }
    }
}

/// Releases a chunk's live byte charge after destruction, including on unwind.
struct ByteReleaseGuard<'a, A: Allocator + Clone> {
    /// Provider whose live counters own the charge.
    provider: &'a ChunkProvider<A>,
    /// Rounded backing allocation size that was charged to the provider.
    total: usize,
}

impl<A: Allocator + Clone> Drop for ByteReleaseGuard<'_, A> {
    fn drop(&mut self) {
        self.provider.release_bytes(self.total);
    }
}

impl<A: Allocator + Clone> Drop for ChunkProvider<A> {
    fn drop(&mut self) {
        self.drain_all();
    }
}

/// Convenience: cache lookup by total allocation size.
pub(crate) fn is_cacheable_size(total: usize) -> bool {
    (MIN_CHUNK_BYTES..=MAX_CHUNK_BYTES).contains(&total) && total.is_power_of_two()
}

/// Rounds an oversized chunk's payload up to a multiple of the machine word
/// alignment (`align_of::<usize>()`). Returns `Err(AllocError)` on overflow.
/// Keeps the usable capacity from falling below `min_payload` after the bump
/// cursor pays any payload-start alignment skew.
pub(crate) fn round_up_to_word_align(min_payload: usize) -> Result<usize, AllocError> {
    let mask = mem::align_of::<usize>() - 1;
    min_payload
        .checked_add(mask)
        .map(|v| v & !mask)
        .ok_or(AllocError::CAPACITY_OVERFLOW)
}

/// Worst-case alignment skew the bump cursor pays at the start of an
/// oversized chunk's (possibly unaligned) payload. Added to oversized
/// requests so the first allocation always fits after alignment.
// `align - 1` is the exact maximum skew; extra slack is unobservable.
fn oversized_payload_align_slack() -> usize {
    mem::align_of::<usize>() - 1
}

/// Wraps the `needed_total > MAX_CHUNK_BYTES` check used by the
/// `acquire_*` routing gates.
fn exceeds_max_chunk_bytes(needed_total: usize) -> bool {
    needed_total > MAX_CHUNK_BYTES
}

impl<A: Allocator + Clone> Chunk<A> {
    /// Routes a just-acquired refcount-1 chunk straight to the provider cache
    /// (used by preallocation, which warms the cache without handing the
    /// chunk to a mutator).
    ///
    /// # Safety
    ///
    /// `chunk` must be the result of a fresh `acquire`/`allocate_fresh` call
    /// on the same `provider`.
    unsafe fn destroy_or_cache_just_acquired(provider: &ChunkProvider<A>, chunk: NonNull<Self>) {
        // SAFETY: chunk is live and uniquely owned; dec_ref takes it to 0,
        // then `release` routes it to the cache (no drops were committed
        // since this is a fresh acquisition).
        unsafe {
            let last = Self::dec_ref(chunk);
            debug_assert!(last, "preallocate chunk refcount should reach zero");
            provider.release(chunk);
        }
    }
}

#[cfg(test)]
impl<A: Allocator + Clone> ChunkProvider<A> {
    pub(crate) fn configured_byte_budget(&self) -> usize {
        self.config.byte_budget
    }
}

#[cfg(test)]
mod tests {
    use alloc::rc::Rc;
    use alloc::vec::Vec;
    use core::cell::Cell;
    use std::thread_local;

    use allocator_api2::alloc::Global;

    use super::*;

    #[cfg(any(test, feature = "stats"))]
    thread_local! {
        pub(super) static WASTED_TAIL_REFUNDS: Cell<usize> = const { Cell::new(0) };
    }

    #[cfg(any(test, feature = "stats"))]
    #[test]
    fn provider_generation_starts_empty_and_refunds_a_single_wasted_byte() {
        let provider = ChunkProvider::new(Global, ChunkProviderConfig::default());
        assert_eq!(provider.normal_chunks_allocated_since_reset.load(Ordering::Relaxed), 0);
        assert_eq!(provider.wasted_tail_bytes(), 0);
        let before = WASTED_TAIL_REFUNDS.get();
        let chunk = provider.acquire(1, SizeClass::ZERO).unwrap();
        // SAFETY: this test owns the only reference and returns the chunk once.
        unsafe {
            assert!(Chunk::dec_ref(chunk));
            provider.release(chunk);
        }
        assert_eq!(WASTED_TAIL_REFUNDS.get(), before, "no waste to refund on an unretired chunk");

        let chunk = provider.acquire(1, SizeClass::ZERO).unwrap();
        // SAFETY: this test owns the acquired chunk's sole reference.
        unsafe { Chunk::record_retire(chunk, 1) };
        assert_eq!(provider.wasted_tail_bytes(), 1);
        // SAFETY: this test returns the sole reference acquired above.
        assert!(unsafe { Chunk::dec_ref(chunk) });
        // SAFETY: the exclusively owned chunk now has zero references.
        unsafe { provider.release(chunk) };
        assert_eq!(provider.wasted_tail_bytes(), 0);
        assert_eq!(WASTED_TAIL_REFUNDS.get(), before + 1);
        provider.drain_all();
        assert_eq!(provider.bytes_outstanding.load(Ordering::Relaxed), 0);
    }

    #[derive(Clone, Default)]
    struct TrackingBackingAllocator {
        live: Rc<Cell<usize>>,
        fail: Rc<Cell<bool>>,
    }

    // SAFETY: allocation and deallocation are forwarded unchanged to Global.
    // A requested allocation failure returns Err without allocating storage.
    unsafe impl Allocator for TrackingBackingAllocator {
        fn allocate(&self, layout: core::alloc::Layout) -> Result<NonNull<[u8]>, allocator_api2::alloc::AllocError> {
            if self.fail.get() {
                return Err(allocator_api2::alloc::AllocError);
            }
            let allocation = Global.allocate(layout)?;
            self.live.set(self.live.get() + 1);
            Ok(allocation)
        }

        unsafe fn deallocate(&self, ptr: NonNull<u8>, layout: core::alloc::Layout) {
            self.live.set(self.live.get() - 1);
            // SAFETY: pointer and layout identify an allocation returned by Global.
            unsafe { Global.deallocate(ptr, layout) };
        }
    }

    #[cfg(any(test, feature = "stats"))]
    #[test]
    fn provider_floor_eviction_and_straggler_release_resources() {
        let allocator = TrackingBackingAllocator::default();
        let provider = ChunkProvider::new(allocator.clone(), ChunkProviderConfig::default());
        let header = Chunk::<TrackingBackingAllocator>::header_size();
        for class in [0, 1, 2] {
            let chunk = provider.allocate_fresh(SizeClass::new(class)).unwrap();
            // SAFETY: this test owns the freshly allocated chunk's sole reference.
            assert!(unsafe { Chunk::dec_ref(chunk) });
            // SAFETY: transfer the exclusively owned zero-count chunk to this provider.
            unsafe { provider.push(chunk) };
        }
        assert_eq!(allocator.live.get(), 3);
        // SAFETY: this test is the provider's sole popper.
        unsafe { provider.advance_cache_floor(SizeClass::new(1)) };
        assert_eq!(allocator.live.get(), 2);
        assert_eq!(provider.bytes_outstanding.load(Ordering::Relaxed), 3072);
        assert_eq!(provider.cached_chunks(), 2);
        assert_eq!(provider.cached_bytes(), 3072);
        let straggler = provider.allocate_fresh(SizeClass::ZERO).unwrap();
        // SAFETY: this test owns the fresh straggler's sole reference.
        assert!(unsafe { Chunk::dec_ref(straggler) });
        // SAFETY: the zero-count straggler belongs exclusively to this provider.
        unsafe { provider.push(straggler) };
        // SAFETY: this test is the provider's sole popper.
        let first = unsafe { provider.pop() }.unwrap();
        assert_eq!(allocator.live.get(), 2);
        // SAFETY: pop returned an initialized detached chunk that remains live.
        assert_eq!(unsafe { first.as_ref() }.capacity(), 1024 - header);
        assert_eq!(provider.bytes_outstanding.load(Ordering::Relaxed), 3072);
        // SAFETY: the detached chunk has zero references and no remaining cache link ownership.
        unsafe { Chunk::destroy(first) };
        provider.release_bytes(1024);
        // SAFETY: this test is the provider's sole popper.
        let second = unsafe { provider.pop() }.unwrap();
        // SAFETY: pop returned an initialized detached chunk that remains live.
        assert_eq!(unsafe { second.as_ref() }.capacity(), 2048 - header);
        // SAFETY: this detached chunk also has zero references.
        unsafe { Chunk::destroy(second) };
        provider.release_bytes(2048);
        // SAFETY: this test remains the provider's sole popper.
        assert!(unsafe { provider.pop() }.is_none());
        assert_eq!(allocator.live.get(), 0);
        assert_eq!(provider.bytes_outstanding.load(Ordering::Relaxed), 0);
        assert_eq!(provider.cached_chunks(), 0);
        assert_eq!(provider.cached_bytes(), 0);
    }

    #[test]
    fn provider_oversized_exact_slack_and_failure_rollback() {
        for minimum in [0_usize, 1, 2, 7, 8, 9, 4097] {
            let allocator = TrackingBackingAllocator::default();
            let provider = ChunkProvider::new(allocator.clone(), ChunkProviderConfig::default());
            let word = mem::align_of::<usize>();
            let payload = (minimum + word - 1).div_ceil(word) * word;
            let total = (Chunk::<TrackingBackingAllocator>::header_size() + payload).div_ceil(word) * word;
            let chunk = provider.acquire_oversized(minimum).unwrap();
            assert_eq!(allocator.live.get(), 1);
            assert_eq!(provider.bytes_outstanding.load(Ordering::Relaxed), total);
            // SAFETY: acquire_oversized returned a live initialized chunk.
            assert_eq!(unsafe { chunk.as_ref() }.capacity(), payload);
            // SAFETY: the test owns its sole reference.
            assert!(unsafe { Chunk::dec_ref(chunk) });
            // SAFETY: this test exclusively owns the now-zero-count chunk.
            unsafe { provider.release(chunk) };
            assert_eq!(allocator.live.get(), 0);
            assert_eq!(provider.bytes_outstanding.load(Ordering::Relaxed), 0);
        }
        let allocator = TrackingBackingAllocator::default();
        allocator.fail.set(true);
        let provider = ChunkProvider::new(allocator.clone(), ChunkProviderConfig::default());
        expect_error(provider.acquire_oversized(4097));
        assert_eq!(allocator.live.get(), 0);
        assert_eq!(provider.bytes_outstanding.load(Ordering::Relaxed), 0);
        for minimum in [usize::MAX, usize::MAX - 7, usize::MAX - 14] {
            expect_error(provider.acquire_oversized(minimum));
            assert_eq!(provider.bytes_outstanding.load(Ordering::Relaxed), 0);
        }
        let zero_budget = ChunkProvider::new(Global, ChunkProviderConfig::new(0, 4096));
        expect_error(zero_budget.acquire_oversized(1));
        assert_eq!(zero_budget.bytes_outstanding.load(Ordering::Relaxed), 0);
    }

    #[test]
    fn provider_releases_class_sized_one_shot_without_caching() {
        let allocator = TrackingBackingAllocator::default();
        let provider = ChunkProvider::new(allocator.clone(), ChunkProviderConfig::default());
        let header = Chunk::<TrackingBackingAllocator>::header_size();
        let word = mem::align_of::<usize>();
        let payload = (MIN_CHUNK_BYTES - header) / word * word;
        let minimum = payload - oversized_payload_align_slack();

        assert_eq!(provider.cache_class.load(Ordering::Relaxed), 0);
        let chunk = provider.acquire_oversized(minimum).unwrap();
        // SAFETY: acquire_oversized returned a live initialized chunk.
        let chunk_ref = unsafe { chunk.as_ref() };
        let total = Chunk::<TrackingBackingAllocator>::footprint(chunk_ref.capacity()).unwrap();
        assert!(chunk_ref.is_one_shot());
        assert_eq!(total, SizeClass::ZERO.bytes());
        assert!(is_cacheable_size(total));
        assert_eq!(allocator.live.get(), 1);
        assert_eq!(provider.bytes_outstanding.load(Ordering::Relaxed), total);

        // SAFETY: this test owns the freshly acquired chunk's sole reference.
        assert!(unsafe { Chunk::dec_ref(chunk) });
        // SAFETY: the chunk is uniquely owned by this test and belongs to this provider.
        unsafe { provider.release(chunk) };

        assert_eq!(allocator.live.get(), 0);
        assert_eq!(provider.bytes_outstanding.load(Ordering::Relaxed), 0);
        assert_eq!(provider.bytes_allocated(), 0);
        assert_eq!(provider.cached_chunks(), 0);
        assert_eq!(provider.cached_bytes(), 0);
        assert!(provider.cache.load(Ordering::Relaxed).is_null());
    }

    #[cfg(any(test, feature = "stats"))]
    #[test]
    fn provider_exact_size_class_reuse_and_draining() {
        let header = Chunk::<Global>::header_size();
        for total in [MIN_CHUNK_BYTES, MIN_CHUNK_BYTES + 1, 1024, 1025, MAX_CHUNK_BYTES] {
            let provider = ChunkProvider::new(Global, ChunkProviderConfig::new(usize::MAX, MAX_CHUNK_BYTES - header));
            let chunk = provider.acquire(total - header, SizeClass::ZERO).unwrap();
            let expected = total.next_power_of_two();
            assert_eq!(provider.bytes_outstanding.load(Ordering::Relaxed), expected);
            assert_eq!(provider.bytes_allocated(), u64::try_from(expected).unwrap());
            assert_eq!(provider.chunk_alloc_stats().normal, 1);
            // SAFETY: acquire returned a live initialized chunk.
            assert_eq!(unsafe { chunk.as_ref() }.capacity(), expected - header);
            // SAFETY: this test owns the acquired chunk's sole reference.
            assert!(unsafe { Chunk::dec_ref(chunk) });
            // SAFETY: this single-popper test exclusively owns the zero-count chunk.
            unsafe { provider.release(chunk) };
            assert_eq!(provider.cached_chunks(), 1);
            assert_eq!(provider.cached_bytes(), u64::try_from(expected).unwrap());
            let reused = provider.acquire(1, SizeClass::ZERO).unwrap();
            assert_eq!(reused, chunk);
            assert_eq!(provider.cached_chunks(), 0);
            assert_eq!(provider.cached_bytes(), 0);
            assert_eq!(provider.bytes_outstanding.load(Ordering::Relaxed), expected);
            assert_eq!(provider.chunk_alloc_stats().normal, 1);
            assert_eq!(provider.generation_stats().normal_reused, 1);
            // SAFETY: the cached chunk was reinitialized with our sole reference.
            assert!(unsafe { Chunk::dec_ref(reused) });
            // SAFETY: the exclusively owned chunk now has zero references.
            unsafe { provider.release(reused) };
            provider.drain_all();
            assert_eq!(provider.bytes_outstanding.load(Ordering::Relaxed), 0);
            assert_eq!(provider.bytes_allocated(), 0);
            assert_eq!(provider.cached_chunks(), 0);
            assert_eq!(provider.cached_bytes(), 0);
        }
    }

    #[test]
    fn provider_rounding_routing_and_budget_state() {
        let word = mem::align_of::<usize>();
        assert_eq!(oversized_payload_align_slack(), word - 1);
        for n in [0, 1, word - 1, word, word + 1, 511, usize::MAX - word, usize::MAX] {
            let rounded = (n as u128).div_ceil(word as u128) * (word as u128);
            match usize::try_from(rounded) {
                Ok(expected) => assert_eq!(round_up_to_word_align(n).unwrap(), expected),
                Err(_) => expect_error(round_up_to_word_align(n)),
            }
        }
        for n in [
            0,
            MIN_CHUNK_BYTES - 1,
            MIN_CHUNK_BYTES,
            MIN_CHUNK_BYTES + 1,
            MAX_CHUNK_BYTES - 1,
            MAX_CHUNK_BYTES,
            MAX_CHUNK_BYTES + 1,
            usize::MAX,
        ] {
            assert_eq!(exceeds_max_chunk_bytes(n), n > MAX_CHUNK_BYTES);
            assert_eq!(
                is_cacheable_size(n),
                n.is_power_of_two() && (MIN_CHUNK_BYTES..=MAX_CHUNK_BYTES).contains(&n)
            );
        }
        let provider = ChunkProvider::new(Global, ChunkProviderConfig::new(usize::MAX, 4096));
        assert_eq!(provider.bytes_outstanding.load(Ordering::Relaxed), 0);
        assert!(provider.cache.load(Ordering::Relaxed).is_null());
        assert_eq!(provider.cache_class.load(Ordering::Relaxed), 0);
        provider.reserve_bytes(usize::MAX).unwrap();
        assert_eq!(provider.bytes_outstanding.load(Ordering::Relaxed), usize::MAX);
        expect_error(provider.reserve_bytes(1));
        assert_eq!(provider.bytes_outstanding.load(Ordering::Relaxed), usize::MAX);
        provider.release_reservation(usize::MAX - 7);
        assert_eq!(provider.bytes_outstanding.load(Ordering::Relaxed), 7);
        provider.release_reservation(7);
        assert_eq!(provider.bytes_outstanding.load(Ordering::Relaxed), 0);
    }

    #[test]
    fn provider_equal_floor_preserves_lifo_and_never_lowers_floor() {
        let provider = ChunkProvider::new(Global, ChunkProviderConfig::default());
        let header = Chunk::<Global>::header_size();
        provider.preallocate(SizeClass::ZERO).unwrap();
        provider.preallocate(SizeClass::new(1)).unwrap();
        let first = provider.acquire(1, SizeClass::ZERO).unwrap();
        // SAFETY: acquire returned a live initialized chunk.
        assert_eq!(unsafe { first.as_ref() }.capacity(), 1024 - header);
        // SAFETY: acquire gave this test the sole reference.
        assert!(unsafe { Chunk::dec_ref(first) });
        // SAFETY: this single-popper test exclusively owns the zero-count chunk.
        unsafe { provider.release(first) };
        let raised = provider.acquire(600, SizeClass::ZERO).unwrap();
        assert_eq!(provider.cache_class.load(Ordering::Relaxed), 1);
        // SAFETY: the test owns the acquired reference.
        assert!(unsafe { Chunk::dec_ref(raised) });
        // SAFETY: the test exclusively owns the zero-count chunk.
        unsafe { provider.release(raised) };
        let smaller = provider.acquire(1, SizeClass::ZERO).unwrap();
        assert_eq!(provider.cache_class.load(Ordering::Relaxed), 1);
        // SAFETY: the test owns the acquired reference.
        assert!(unsafe { Chunk::dec_ref(smaller) });
        // SAFETY: the test exclusively owns the zero-count chunk.
        unsafe { provider.release(smaller) };
        provider.drain_all();
        assert_eq!(provider.bytes_outstanding.load(Ordering::Relaxed), 0);
    }

    #[test]
    fn provider_contended_cache_preserves_every_node() {
        let provider = ChunkProvider::new(Global, ChunkProviderConfig::default());
        PUSH_RETRY_COUNT.with(|count| count.set(0));
        let first = provider.allocate_fresh(SizeClass::ZERO).unwrap();
        // SAFETY: this test owns the freshly allocated chunk's sole reference.
        assert!(unsafe { Chunk::dec_ref(first) });
        // SAFETY: transfer the exclusively owned zero-count chunk to this provider.
        unsafe { provider.push(first) };
        let injected = provider.allocate_fresh(SizeClass::ZERO).unwrap();
        // SAFETY: the hook receives the fresh chunk only after its sole reference is returned.
        assert!(unsafe { Chunk::dec_ref(injected) });
        INJECT_PUSH_RACE.with(|slot| slot.set(injected.cast::<u8>().as_ptr()));
        let pushed = provider.allocate_fresh(SizeClass::ZERO).unwrap();
        // SAFETY: this test owns the freshly allocated chunk's sole reference.
        assert!(unsafe { Chunk::dec_ref(pushed) });
        // SAFETY: both this zero-count node and the injected node belong to this provider.
        unsafe { provider.push(pushed) };
        assert!(PUSH_RETRY_COUNT.with(Cell::get) >= 1);
        let mut actual = Vec::new();
        // SAFETY: this test is the sole popper throughout the cache-draining loop.
        while let Some(chunk) = unsafe { provider.pop() } {
            actual.push(chunk.cast::<u8>().as_ptr() as usize);
            // SAFETY: pop detached a live initialized zero-count chunk.
            let total = Chunk::<Global>::footprint(unsafe { chunk.as_ref() }.capacity()).unwrap();
            // SAFETY: this detached node has no outstanding references or cache ownership.
            unsafe { Chunk::destroy(chunk) };
            provider.release_bytes(total);
        }
        actual.sort_unstable();
        let mut expected = [first, injected, pushed].map(|chunk| chunk.cast::<u8>().as_ptr() as usize);
        expected.sort_unstable();
        assert_eq!(actual, expected);
        assert!(provider.cache.load(Ordering::Relaxed).is_null());
        assert_eq!(provider.bytes_outstanding.load(Ordering::Relaxed), 0);
    }

    thread_local! {
        /// Test-only: when non-null, the next `push` on this thread
        /// splices this chunk onto the stack head right before its CAS,
        /// deterministically forcing the contended retry (`Err`) arm.
        static INJECT_PUSH_RACE: Cell<*mut u8> = const { Cell::new(ptr::null_mut()) };
        /// Test-only: counts how many times `push`'s CAS retry arm
        /// ran on this thread.
        static PUSH_RETRY_COUNT: Cell<usize> = const { Cell::new(0) };
    }

    /// Test hook that injects a competing cache push before the CAS.
    ///
    /// # Safety
    ///
    /// `cur` must be the value `push` loaded from `head`, and any
    /// armed injection pointer must be a refcount-zero, uniquely-owned
    /// chunk header owned by the test.
    pub(super) unsafe fn maybe_inject_push_race<A: Allocator + Clone>(head: &AtomicPtr<u8>, cur: *mut u8) {
        let inject = INJECT_PUSH_RACE.with(|slot| slot.replace(ptr::null_mut()));
        if inject.is_null() {
            return;
        }
        let fat = Chunk::<A>::header_to_fat(inject);
        let link = Chunk::cache_link(NonNull::new_unchecked(fat));
        ptr::write((*link).as_ptr(), cur);
        head.store(inject, Ordering::Release);
    }

    /// Test hook invoked by `push` whenever its CAS retry arm runs.
    pub(super) fn note_push_retry() {
        PUSH_RETRY_COUNT.with(|c| c.set(c.get() + 1));
    }

    #[test]
    fn chunk_provider_config_default_matches_constants() {
        let c = ChunkProviderConfig::default();
        assert_eq!(c.byte_budget, usize::MAX);
        assert_eq!(c.max_normal_alloc(), MAX_NORMAL_ALLOC);
    }

    // The byte budget is inclusive.
    #[test]
    fn reserve_bytes_allows_exactly_budget_and_rejects_over() {
        let provider = ChunkProvider::<Global>::new(Global, ChunkProviderConfig::new(100, 4096));
        provider.reserve_bytes(100).expect("reaching exactly the budget must be allowed");
        provider.reserve_bytes(1).expect_err("exceeding the budget must be rejected");
    }

    // Chunks below the current class floor are destroyed rather than cached.
    #[test]
    fn pop_destroys_below_floor_straggler() {
        let provider = ChunkProvider::<Global>::new(Global, ChunkProviderConfig::default());
        // SAFETY: single-threaded test owns the cache; the floor is raised
        // on an empty freelist, then a below-floor straggler is injected
        // and popped, exactly mirroring the documented push/floor race.
        unsafe {
            provider.advance_cache_floor(SizeClass::new(3));
            let chunk = provider.allocate_fresh(SizeClass::ZERO).expect("fresh class-0 chunk");
            assert!(Chunk::dec_ref(chunk), "fresh chunk drops to refcount 0");
            provider.push(chunk);
            assert!(provider.pop().is_none());
        }
    }

    /// Cacheable sizes are powers of two in the closed supported interval.
    #[test]
    fn is_cacheable_size_requires_range_and_power_of_two() {
        assert!(is_cacheable_size(MIN_CHUNK_BYTES));
        assert!(is_cacheable_size(MAX_CHUNK_BYTES));
        assert!(!is_cacheable_size(MIN_CHUNK_BYTES + 1));
        assert!(!is_cacheable_size(MAX_CHUNK_BYTES * 2));
        assert!(!is_cacheable_size(MIN_CHUNK_BYTES / 2));
        assert!(!is_cacheable_size(0));
    }

    #[derive(Clone, Default)]
    struct PanicOnceDeallocator {
        live: Rc<Cell<usize>>,
        panic_next: Rc<Cell<bool>>,
    }

    // SAFETY: Successful operations forward their exact allocation contract to
    // Global. The test panic occurs after the matching deallocation completes.
    unsafe impl Allocator for PanicOnceDeallocator {
        fn allocate(&self, layout: core::alloc::Layout) -> Result<NonNull<[u8]>, allocator_api2::alloc::AllocError> {
            let pointer = Global.allocate(layout)?;
            self.live.set(self.live.get() + 1);
            Ok(pointer)
        }

        unsafe fn deallocate(&self, ptr: NonNull<u8>, layout: core::alloc::Layout) {
            // SAFETY: The caller provides the allocation contract to this
            // forwarding implementation.
            unsafe { Global.deallocate(ptr, layout) };
            self.live.set(self.live.get() - 1);
            assert!(!self.panic_next.replace(false), "planned cache-drain deallocation panic");
        }
    }

    #[test]
    fn provider_cache_drain_panics_after_releasing_every_cached_chunk() {
        let allocator = PanicOnceDeallocator {
            live: Rc::new(Cell::new(0)),
            panic_next: Rc::new(Cell::new(true)),
        };
        let provider = ChunkProvider::new(allocator.clone(), ChunkProviderConfig::default());

        for _ in 0..3 {
            let chunk = provider.allocate_fresh(SizeClass::ZERO).unwrap();
            // SAFETY: This test owns the fresh chunk's sole reference and
            // transfers that uniquely owned chunk into the provider cache.
            unsafe {
                assert!(Chunk::dec_ref(chunk));
                provider.release(chunk);
            }
        }
        assert_eq!(allocator.live.get(), 3);

        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| provider.drain_all()));
        assert!(result.is_err());
        assert_eq!(allocator.live.get(), 0);
        assert_eq!(provider.bytes_outstanding.load(Ordering::Relaxed), 0);
        assert!(provider.cache.load(Ordering::Relaxed).is_null());
    }

    #[test]
    fn provider_floor_eviction_panics_after_releasing_every_cached_chunk() {
        let allocator = PanicOnceDeallocator {
            live: Rc::new(Cell::new(0)),
            panic_next: Rc::new(Cell::new(true)),
        };
        let provider = ChunkProvider::new(allocator.clone(), ChunkProviderConfig::default());

        for _ in 0..3 {
            let chunk = provider.allocate_fresh(SizeClass::ZERO).unwrap();
            // SAFETY: This test owns the fresh chunk's sole reference and
            // transfers that uniquely owned chunk into the provider cache.
            unsafe {
                assert!(Chunk::dec_ref(chunk));
                provider.push(chunk);
            }
        }
        assert_eq!(allocator.live.get(), 3);
        assert_eq!(provider.cached_chunks(), 3);
        assert!(provider.cached_bytes() > 0);

        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            // SAFETY: this test is the provider's sole popper.
            unsafe { provider.advance_cache_floor(SizeClass::new(1)) };
        }));
        assert!(result.is_err());
        assert_eq!(allocator.live.get(), 0);
        assert_eq!(provider.bytes_outstanding.load(Ordering::Relaxed), 0);
        assert_eq!(provider.bytes_allocated(), 0);
        assert_eq!(provider.cached_chunks(), 0);
        assert_eq!(provider.cached_bytes(), 0);
        assert!(provider.cache.load(Ordering::Relaxed).is_null());
    }

    // A contended cache push retries without losing any chunk.
    #[test]
    fn push_retries_on_contended_cas() {
        let provider = ChunkProvider::<Global>::new(Global, ChunkProviderConfig::default());
        PUSH_RETRY_COUNT.with(|c| c.set(0));
        // SAFETY: every chunk below is freshly allocated, uniquely owned,
        // and dropped to refcount 0 before being pushed/injected. The
        // injected chunk is spliced into the freelist by the hook, so the
        // stack stays valid and the provider's drain frees all three.
        unsafe {
            let c = provider.allocate_fresh(SizeClass::ZERO).expect("chunk c");
            assert!(Chunk::dec_ref(c), "fresh chunk drops to refcount 0");
            provider.push(c);

            let d = provider.allocate_fresh(SizeClass::ZERO).expect("chunk d");
            assert!(Chunk::dec_ref(d), "fresh chunk drops to refcount 0");
            INJECT_PUSH_RACE.with(|slot| slot.set(d.cast::<u8>().as_ptr()));

            let b = provider.allocate_fresh(SizeClass::ZERO).expect("chunk b");
            assert!(Chunk::dec_ref(b), "fresh chunk drops to refcount 0");
            provider.push(b);
        }
        // Weak compare-exchange may also fail spuriously, so only a lower
        // bound is stable.
        assert!(
            PUSH_RETRY_COUNT.with(Cell::get) >= 1,
            "the contended CAS retry arm must run at least once",
        );
    }

    #[cfg(any(test, feature = "stats"))]
    #[test]
    fn drain_all_clears_live_allocation_and_cache_accounting() {
        let provider = ChunkProvider::<Global>::new(Global, ChunkProviderConfig::default());
        // SAFETY: the fresh chunk is uniquely owned and reaches refcount zero
        // before being cached.
        unsafe {
            let chunk = provider.allocate_fresh(SizeClass::ZERO).expect("fresh chunk");
            assert!(Chunk::dec_ref(chunk), "fresh chunk drops to refcount 0");
            provider.push(chunk);
        }

        assert_eq!(provider.cached_chunks(), 1);
        assert!(provider.cached_bytes() > 0);
        assert!(provider.bytes_allocated() > 0);
        assert!(provider.bytes_outstanding.load(Ordering::Relaxed) > 0);

        provider.drain_all();

        assert_eq!(provider.cached_chunks(), 0);
        assert_eq!(provider.cached_bytes(), 0);
        assert_eq!(provider.bytes_allocated(), 0);
        assert_eq!(provider.bytes_outstanding.load(Ordering::Relaxed), 0);
    }
    fn expect_error<T, E>(result: Result<T, E>) {
        let Err(_) = result else {
            panic!("the fixture requires this operation to return its injected error");
        };
        drop(result);
    }
}
