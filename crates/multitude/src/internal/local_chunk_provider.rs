// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Non-atomic chunk cache for [`LocalArena`](crate::LocalArena).

#![allow(
    clippy::undocumented_unsafe_blocks,
    reason = "each cache-link access has a release, pop, or detached-cache contract requiring live zero-reference chunks and exclusive link ownership"
)]

use alloc::rc::{Rc, Weak};
use core::cell::Cell;
use core::ptr::{self, NonNull};

use allocator_api2::alloc::Allocator;

use crate::AllocError;
use crate::internal::chunk::ChunkAcquisition;
use crate::internal::chunk_alloc::ReservationGuard;
use crate::internal::chunk_provider::{ChunkProviderConfig, is_cacheable_size, round_up_to_word_align};
use crate::internal::constants::{MAX_CHUNK_BYTES, SizeClass};
use crate::internal::local_chunk::LocalChunk;

/// Allocates, budgets, and caches chunks for one local arena.
pub(crate) struct LocalChunkProvider<A: Allocator + Clone> {
    allocator: Rc<A>,
    config: ChunkProviderConfig,
    weak_self: Weak<Self>,
    /// Budget charge, including pending reservations and cached chunks.
    bytes_outstanding: Cell<usize>,
    /// Backing bytes successfully allocated and not yet returned.
    #[cfg(any(test, feature = "stats"))]
    allocated_bytes: Cell<usize>,
    cache: Cell<*mut u8>,
    cache_class: Cell<u8>,
    #[cfg(any(test, feature = "stats"))]
    normal_chunks_allocated: Cell<u64>,
    #[cfg(any(test, feature = "stats"))]
    normal_chunks_allocated_since_reset: Cell<u64>,
    #[cfg(any(test, feature = "stats"))]
    oversized_chunks_allocated: Cell<u64>,
    #[cfg(any(test, feature = "stats"))]
    oversized_chunks_allocated_since_reset: Cell<u64>,
    #[cfg(any(test, feature = "stats"))]
    backing_bytes_allocated_since_reset: Cell<u64>,
    #[cfg(any(test, feature = "stats"))]
    peak_bytes_allocated: Cell<usize>,
    #[cfg(any(test, feature = "stats"))]
    cached_chunks: Cell<u64>,
    #[cfg(any(test, feature = "stats"))]
    cached_bytes: Cell<u64>,
    #[cfg(any(test, feature = "stats"))]
    normal_chunks_reused: Cell<u64>,
    #[cfg(any(test, feature = "stats"))]
    normal_chunks_reused_since_reset: Cell<u64>,
    #[cfg(any(test, feature = "stats"))]
    wasted_tail_bytes: Cell<u64>,
}

impl<A: Allocator + Clone> LocalChunkProvider<A> {
    /// Creates a provider and a weak self-handle used by detached chunks.
    pub(crate) fn new(allocator: A, config: ChunkProviderConfig) -> Rc<Self> {
        let allocator = Rc::new(allocator);
        Rc::new_cyclic(move |weak| Self {
            allocator,
            config,
            weak_self: Weak::clone(weak),
            bytes_outstanding: Cell::new(0),
            #[cfg(any(test, feature = "stats"))]
            allocated_bytes: Cell::new(0),
            cache: Cell::new(ptr::null_mut()),
            cache_class: Cell::new(0),
            #[cfg(any(test, feature = "stats"))]
            normal_chunks_allocated: Cell::new(0),
            #[cfg(any(test, feature = "stats"))]
            normal_chunks_allocated_since_reset: Cell::new(0),
            #[cfg(any(test, feature = "stats"))]
            oversized_chunks_allocated: Cell::new(0),
            #[cfg(any(test, feature = "stats"))]
            oversized_chunks_allocated_since_reset: Cell::new(0),
            #[cfg(any(test, feature = "stats"))]
            backing_bytes_allocated_since_reset: Cell::new(0),
            #[cfg(any(test, feature = "stats"))]
            peak_bytes_allocated: Cell::new(0),
            #[cfg(any(test, feature = "stats"))]
            cached_chunks: Cell::new(0),
            #[cfg(any(test, feature = "stats"))]
            cached_bytes: Cell::new(0),
            #[cfg(any(test, feature = "stats"))]
            normal_chunks_reused: Cell::new(0),
            #[cfg(any(test, feature = "stats"))]
            normal_chunks_reused_since_reset: Cell::new(0),
            #[cfg(any(test, feature = "stats"))]
            wasted_tail_bytes: Cell::new(0),
        })
    }

    pub(crate) fn allocator(&self) -> &A {
        self.allocator.as_ref()
    }

    pub(crate) fn config(&self) -> ChunkProviderConfig {
        self.config
    }

    /// Returns the strong allocator handle used by newly allocated chunks.
    pub(in crate::internal) fn allocator_handle(&self) -> &Rc<A> {
        &self.allocator
    }

    /// Returns the weak provider handle used to return a detached chunk.
    pub(in crate::internal) fn weak_handle(&self) -> Weak<Self> {
        Weak::clone(&self.weak_self)
    }

    /// Acquires a normal chunk satisfying `min_payload`.
    pub(crate) fn acquire(&self, min_payload: usize, ratchet_class: SizeClass) -> Result<NonNull<LocalChunk<A>>, AllocError> {
        // #[gamma::skip(try.propagate_to_unwrap, reason = "Normal requests are bounded by max_normal_alloc below MAX_CHUNK_BYTES minus the header, so this checked addition cannot fail.")]
        let needed = LocalChunk::<A>::header_size()
            .checked_add(min_payload)
            .ok_or(AllocError::CAPACITY_OVERFLOW)?;
        debug_assert!(
            min_payload <= self.config.max_normal_alloc() && needed <= MAX_CHUNK_BYTES,
            "normal local acquire request must fit a cache class"
        );
        let class = SizeClass::min_for_bytes(needed).max(ratchet_class);
        // Advancing at the current floor is an observationally equivalent no-op.
        // #[gamma::skip(cond.always_true, relational.gt_to_ge, reason = "Only owner-thread cache state changes, and advancing again at the same floor leaves its contents unchanged.")]
        if class.raw() > self.cache_class.get() {
            self.advance_cache_floor(class);
        }
        if let Some(chunk) = self.pop(class) {
            // SAFETY: `pop` returns a uniquely owned cached chunk at refcount zero.
            unsafe { LocalChunk::reinit_for_acquire(chunk) };
            #[cfg(any(test, feature = "stats"))]
            {
                self.normal_chunks_reused.set(self.normal_chunks_reused.get() + 1);
                self.normal_chunks_reused_since_reset
                    .set(self.normal_chunks_reused_since_reset.get() + 1);
            }
            return Ok(chunk);
        }
        self.allocate_fresh(class)
    }

    /// Acquires an oversized chunk without using the cache.
    pub(crate) fn acquire_oversized(&self, min_payload: usize) -> Result<NonNull<LocalChunk<A>>, AllocError> {
        let payload = round_up_to_word_align(min_payload)?;
        // Valid slice-shaped requests cannot make this bounded rounded footprint overflow.
        // #[gamma::skip(try.propagate_to_unwrap, reason = "All reachable oversized requests fit in a valid allocation layout after the explicit rounding overflow check.")]
        let footprint = LocalChunk::<A>::footprint(payload)?;
        self.reserve_bytes(footprint)?;
        let mut reservation = ReservationGuard::new(|| self.release_reservation(footprint));
        let chunk = LocalChunk::allocate(self, ChunkAcquisition::OneShot { payload_size: payload })?;
        reservation.disarm();
        #[cfg(any(test, feature = "stats"))]
        {
            self.oversized_chunks_allocated.set(self.oversized_chunks_allocated.get() + 1);
            self.oversized_chunks_allocated_since_reset
                .set(self.oversized_chunks_allocated_since_reset.get() + 1);
            self.record_allocation(footprint);
        }
        Ok(chunk)
    }

    /// Warms the cache with one normal chunk.
    pub(crate) fn preallocate(&self, class: SizeClass) -> Result<(), AllocError> {
        let chunk = self.allocate_fresh(class)?;
        // SAFETY: the fresh chunk has exactly its acquired reference.
        unsafe {
            let is_zero = LocalChunk::dec_ref(chunk);
            debug_assert!(is_zero);
            self.release(chunk);
        }
        Ok(())
    }

    /// Returns a zero-reference chunk to the cache or backing allocator.
    ///
    /// # Safety
    ///
    /// `chunk` must be uniquely owned at refcount zero and must originate from
    /// this provider. The call transfers it to this provider's cache or
    /// backing allocator.
    pub(crate) unsafe fn release(&self, chunk: NonNull<LocalChunk<A>>) {
        let total = LocalChunk::<A>::footprint(unsafe { chunk.as_ref() }.capacity())
            .expect("a released local chunk retains its valid allocation layout");
        #[cfg(any(test, feature = "stats"))]
        {
            let wasted = u64::from(unsafe { chunk.as_ref() }.wasted_at_retire());
            // Subtracting zero leaves the live gauge unchanged, so this branch
            // need not distinguish zero waste.
            // #[gamma::skip(cond.always_true, reason = "Subtracting zero leaves wasted_tail_bytes unchanged, so executing the assignment for zero waste is observationally equivalent.")]
            if wasted != 0 {
                self.wasted_tail_bytes.set(self.wasted_tail_bytes.get() - wasted);
            }
        }
        // #[gamma::skip(logical.or_remove_right, reason = "Every reachable non-one-shot chunk comes from a cacheable size class, so the physical-size check cannot change its release route.")]
        if unsafe { chunk.as_ref() }.is_one_shot() || !is_cacheable_size(total) || total < SizeClass::new(self.cache_class.get()).bytes() {
            let refund = ReservationGuard::new(|| self.release_bytes(total));
            // SAFETY: the chunk is uniquely owned at zero references.
            unsafe { LocalChunk::destroy(chunk) };
            drop(refund);
            return;
        }
        // SAFETY: the chunk is uniquely owned and ready for an intrusive link.
        unsafe { self.push(chunk, total) };
    }

    /// Starts a new reset-generation statistics interval.
    #[cfg(any(test, feature = "stats"))]
    pub(crate) fn reset_generation_stats(&self) {
        self.normal_chunks_allocated_since_reset.set(0);
        self.oversized_chunks_allocated_since_reset.set(0);
        self.backing_bytes_allocated_since_reset.set(0);
        self.normal_chunks_reused_since_reset.set(0);
    }

    #[cfg(any(test, feature = "stats"))]
    pub(crate) fn bytes_allocated(&self) -> u64 {
        self.allocated_bytes.get() as u64
    }

    #[cfg(any(test, feature = "stats"))]
    pub(crate) fn peak_bytes_allocated(&self) -> u64 {
        self.peak_bytes_allocated.get() as u64
    }

    #[cfg(any(test, feature = "stats"))]
    pub(crate) fn cached_chunks(&self) -> u64 {
        self.cached_chunks.get()
    }

    #[cfg(any(test, feature = "stats"))]
    pub(crate) fn cached_bytes(&self) -> u64 {
        self.cached_bytes.get()
    }

    #[cfg(any(test, feature = "stats"))]
    pub(crate) fn normal_chunks_reused(&self) -> u64 {
        self.normal_chunks_reused.get()
    }

    #[cfg(any(test, feature = "stats"))]
    pub(crate) fn normal_chunks_allocated(&self) -> u64 {
        self.normal_chunks_allocated.get()
    }

    #[cfg(any(test, feature = "stats"))]
    pub(crate) fn oversized_chunks_allocated(&self) -> u64 {
        self.oversized_chunks_allocated.get()
    }

    #[cfg(any(test, feature = "stats"))]
    pub(crate) fn normal_chunks_allocated_since_reset(&self) -> u64 {
        self.normal_chunks_allocated_since_reset.get()
    }

    #[cfg(any(test, feature = "stats"))]
    pub(crate) fn oversized_chunks_allocated_since_reset(&self) -> u64 {
        self.oversized_chunks_allocated_since_reset.get()
    }

    #[cfg(any(test, feature = "stats"))]
    pub(crate) fn backing_bytes_allocated_since_reset(&self) -> u64 {
        self.backing_bytes_allocated_since_reset.get()
    }

    #[cfg(any(test, feature = "stats"))]
    pub(crate) fn normal_chunks_reused_since_reset(&self) -> u64 {
        self.normal_chunks_reused_since_reset.get()
    }

    #[cfg(any(test, feature = "stats"))]
    pub(crate) fn wasted_tail_bytes(&self) -> u64 {
        self.wasted_tail_bytes.get()
    }

    #[cfg(any(test, feature = "stats"))]
    pub(crate) fn record_wasted_tail(&self, wasted: u64) {
        self.wasted_tail_bytes.set(self.wasted_tail_bytes.get() + wasted);
    }

    fn allocate_fresh(&self, class: SizeClass) -> Result<NonNull<LocalChunk<A>>, AllocError> {
        let total = class.bytes();
        self.reserve_bytes(total)?;
        let mut reservation = ReservationGuard::new(|| self.release_reservation(total));
        let chunk = LocalChunk::allocate(self, ChunkAcquisition::Normal(class))?;
        reservation.disarm();
        #[cfg(any(test, feature = "stats"))]
        {
            self.normal_chunks_allocated.set(self.normal_chunks_allocated.get() + 1);
            self.normal_chunks_allocated_since_reset
                .set(self.normal_chunks_allocated_since_reset.get() + 1);
            self.record_allocation(total);
        }
        Ok(chunk)
    }

    fn advance_cache_floor(&self, class: SizeClass) {
        self.cache_class.set(class.raw());
        #[cfg(debug_assertions)]
        // #[gamma::skip(literal.int_increment, reason = "Debug-only loop-progress counter read solely by debug_assert! to detect non-terminating passes")]
        let mut repeat_passes = 0_usize;
        loop {
            #[cfg(debug_assertions)]
            {
                // #[gamma::skip(assign.add_to_sub, stmt.delete_assign, literal.int_decrement, literal.int_increment, reason = "Debug-only loop-progress counter read solely by debug_assert! to detect non-terminating passes")]
                repeat_passes += 1;
                // Bound repeat passes at the top of the loop so any
                // non-terminating path (including `continue`) fails
                // deterministically rather than hanging. The cap exceeds the
                // total number of distinct chunk size classes.
                debug_assert!(
                    repeat_passes <= 32,
                    "cache-floor advancement exceeded maximum repeat passes without converging"
                );
            }
            let mut evicted = false;
            let mut survivors = LocalSurvivorGuard {
                provider: self,
                next: ptr::null_mut(),
            };
            while let Some((chunk, total)) = self.take_cache_head() {
                let minimum = SizeClass::new(self.cache_class.get()).bytes();
                if total >= minimum {
                    // The private survivor list keeps accepted entries from
                    // being revisited while the public head is exposed to
                    // reentrant allocator callbacks.
                    unsafe { LocalChunk::set_next(chunk, survivors.next) };
                    survivors.next = chunk.cast::<u8>().as_ptr();
                } else {
                    let refund = ReservationGuard::new(|| self.release_bytes(total));
                    // SAFETY: the evicted zero-reference chunk is uniquely owned.
                    unsafe { LocalChunk::destroy(chunk) };
                    let outstanding_before = self.bytes_outstanding.get();
                    drop(refund);
                    debug_assert_eq!(
                        self.bytes_outstanding.get(),
                        outstanding_before - total,
                        "evicted local chunk must refund its complete backing footprint"
                    );
                    evicted = true;
                }
            }

            drop(survivors);

            // A deallocation callback can raise the floor while survivors are
            // detached. Restoring them does not recheck that new floor.
            if !evicted {
                break;
            }
        }
    }

    fn pop(&self, class: SizeClass) -> Option<NonNull<LocalChunk<A>>> {
        let requested_minimum = class.bytes();
        loop {
            let (chunk, total) = self.take_cache_head()?;
            let minimum = requested_minimum.max(SizeClass::new(self.cache_class.get()).bytes());
            if total >= minimum {
                return Some(chunk);
            }
            let refund = ReservationGuard::new(|| self.release_bytes(total));
            // SAFETY: the below-floor entry is exclusively owned after pop.
            unsafe { LocalChunk::destroy(chunk) };
            let outstanding_before = self.bytes_outstanding.get();
            drop(refund);
            debug_assert_eq!(
                self.bytes_outstanding.get(),
                outstanding_before - total,
                "below-floor local chunk must refund its complete backing footprint"
            );
        }
    }

    /// Transfers exclusive ownership of the public cache head to the caller.
    ///
    /// No callback runs here. The public head advances before the caller can
    /// perform destruction, so reentrant cache mutations cannot revisit this
    /// node.
    fn take_cache_head(&self) -> Option<(NonNull<LocalChunk<A>>, usize)> {
        let head = self.cache.get();
        if head.is_null() {
            return None;
        }
        // SAFETY: the public cache owns every linked zero-reference chunk.
        let chunk = unsafe {
            let fat = LocalChunk::<A>::header_to_fat(head);
            NonNull::new_unchecked(fat)
        };
        // SAFETY: this provider has exclusive single-thread access to the link.
        let next = unsafe { LocalChunk::next(chunk) };
        self.cache.set(next);
        let total =
            LocalChunk::<A>::footprint(unsafe { chunk.as_ref() }.capacity()).expect("cached local chunk retains a valid allocation layout");
        #[cfg(any(test, feature = "stats"))]
        self.record_cache_remove(total);
        Some((chunk, total))
    }

    /// Pushes a zero-reference chunk onto the local LIFO cache.
    ///
    /// # Safety
    ///
    /// The caller must exclusively own `chunk` at refcount zero.
    unsafe fn push(&self, chunk: NonNull<LocalChunk<A>>, total: usize) {
        #[cfg(not(any(test, feature = "stats")))]
        let _ = total;
        // SAFETY: exclusive ownership permits a direct intrusive-link update.
        unsafe { LocalChunk::set_next(chunk, self.cache.get()) };
        self.cache.set(chunk.cast::<u8>().as_ptr());
        #[cfg(any(test, feature = "stats"))]
        {
            self.cached_chunks.set(self.cached_chunks.get() + 1);
            self.cached_bytes.set(self.cached_bytes.get() + total as u64);
        }
    }

    fn reserve_bytes(&self, bytes: usize) -> Result<(), AllocError> {
        let Some(next) = self.bytes_outstanding.get().checked_add(bytes) else {
            return Err(AllocError::BUDGET_EXCEEDED);
        };
        if next > self.config.byte_budget() {
            return Err(AllocError::BUDGET_EXCEEDED);
        }
        self.bytes_outstanding.set(next);
        Ok(())
    }

    fn release_reservation(&self, bytes: usize) {
        self.bytes_outstanding.set(self.bytes_outstanding.get() - bytes);
    }

    fn release_bytes(&self, bytes: usize) {
        #[cfg(any(test, feature = "stats"))]
        self.allocated_bytes.set(self.allocated_bytes.get() - bytes);
        self.release_reservation(bytes);
    }

    #[cfg(any(test, feature = "stats"))]
    fn record_allocation(&self, bytes: usize) {
        let previous = self.allocated_bytes.get();
        let next = previous + bytes;
        self.allocated_bytes.set(next);
        self.peak_bytes_allocated.set(self.peak_bytes_allocated.get().max(next));
        self.backing_bytes_allocated_since_reset
            .set(self.backing_bytes_allocated_since_reset.get() + bytes as u64);
    }

    #[cfg(any(test, feature = "stats"))]
    fn record_cache_remove(&self, bytes: usize) {
        self.cached_chunks.set(self.cached_chunks.get() - 1);
        self.cached_bytes.set(self.cached_bytes.get() - bytes as u64);
    }

    fn drain_all(&self) {
        let mut guard = LocalCacheDrainGuard {
            provider: self,
            next: self.cache.replace(ptr::null_mut()),
        };
        guard.drain();
        // `drain` advances past every owned node; this assignment is a redundant
        // guard reset for the drop path.
        // #[gamma::skip(stmt.delete_assign, reason = "Successful drain already leaves the owned tail null; the assignment only restates that invariant before the guard drops.")]
        guard.next = ptr::null_mut();
    }
}

/// Keeps the untouched local cache tail reachable while destruction unwinds.
struct LocalCacheDrainGuard<'a, A: Allocator + Clone> {
    provider: &'a LocalChunkProvider<A>,
    /// Next cached chunk that this guard still owns.
    next: *mut u8,
}

/// Returns detached cache survivors to their provider while a refill unwinds.
struct LocalSurvivorGuard<'a, A: Allocator + Clone> {
    provider: &'a LocalChunkProvider<A>,
    /// Next survivor that this guard still owns.
    next: *mut u8,
}

impl<A: Allocator + Clone> LocalSurvivorGuard<'_, A> {
    /// Restores every remaining survivor to the provider cache.
    fn restore(&mut self) {
        while !self.next.is_null() {
            let previous = self.next;
            // SAFETY: the detached survivor list exclusively owns this entry.
            let chunk = unsafe {
                let fat = LocalChunk::<A>::header_to_fat(self.next);
                NonNull::new_unchecked(fat)
            };
            self.next = unsafe { LocalChunk::next(chunk) };
            let total = LocalChunk::<A>::footprint(unsafe { chunk.as_ref() }.capacity())
                .expect("cached local chunk retains a valid allocation layout");
            // SAFETY: the guard transfers exclusive ownership to the cache.
            unsafe { self.provider.push(chunk, total) };
            debug_assert_ne!(
                self.next, previous,
                "a local cache survivor traversal must advance to the next node"
            );
        }
    }
}

impl<A: Allocator + Clone> Drop for LocalSurvivorGuard<'_, A> {
    fn drop(&mut self) {
        self.restore();
    }
}

impl<A: Allocator + Clone> LocalCacheDrainGuard<'_, A> {
    /// Releases every remaining cache entry, without retrying an interrupted one.
    fn drain(&mut self) {
        while !self.next.is_null() {
            // SAFETY: the detached cache transfers exclusive ownership of each
            // linked zero-reference chunk to this guard.
            let chunk = unsafe {
                let fat = LocalChunk::<A>::header_to_fat(self.next);
                NonNull::new_unchecked(fat)
            };
            // Advance before the callback: the current deallocation must not
            // be retried if it unwinds, while the untouched tail remains owned.
            self.next = unsafe { LocalChunk::next(chunk) };
            let total = LocalChunk::<A>::footprint(unsafe { chunk.as_ref() }.capacity())
                .expect("cached local chunk retains a valid allocation layout");
            #[cfg(any(test, feature = "stats"))]
            self.provider.record_cache_remove(total);
            let refund = ReservationGuard::new(|| self.provider.release_bytes(total));
            // SAFETY: the guard exclusively owns this zero-reference chunk.
            unsafe { LocalChunk::destroy(chunk) };
            drop(refund);
        }
    }
}

impl<A: Allocator + Clone> Drop for LocalCacheDrainGuard<'_, A> {
    fn drop(&mut self) {
        // #[gamma::skip(cond.always_true, reason = "Draining an empty guard tail is a no-op, so taking the branch after the last successful node is observationally unchanged.")]
        if !self.next.is_null() {
            self.drain();
        }
    }
}

impl<A: Allocator + Clone> Drop for LocalChunkProvider<A> {
    fn drop(&mut self) {
        self.drain_all();
    }
}

#[cfg(test)]
mod tests {
    use core::alloc::Layout;
    use core::cell::RefCell;
    use core::mem;
    use std::panic::{AssertUnwindSafe, catch_unwind};

    use allocator_api2::alloc::{AllocError, Global};

    use super::*;
    use crate::internal::constants::MIN_CHUNK_BYTES;

    #[test]
    fn reserve_bytes_rejects_checked_add_overflow() {
        let provider = LocalChunkProvider::new(Global, ChunkProviderConfig::default());
        provider.reserve_bytes(usize::MAX).unwrap();

        assert!(provider.reserve_bytes(1).is_err());
        provider.release_reservation(usize::MAX);
    }

    #[test]
    fn provider_reuses_exact_size_class_footprints() {
        let header = LocalChunk::<Global>::header_size();
        for total in [MIN_CHUNK_BYTES, MIN_CHUNK_BYTES + 1, 1024, 1025, MAX_CHUNK_BYTES] {
            let provider = LocalChunkProvider::new(Global, ChunkProviderConfig::new(usize::MAX, MAX_CHUNK_BYTES - header));
            let chunk = provider.acquire(total - header, SizeClass::ZERO).unwrap();
            let expected = total.next_power_of_two();

            assert_eq!(provider.bytes_allocated(), u64::try_from(expected).unwrap());
            assert_eq!(provider.normal_chunks_allocated(), 1);
            // SAFETY: the acquired chunk is live for the capacity read.
            assert_eq!(unsafe { chunk.as_ref() }.capacity(), expected - header);
            // SAFETY: the test owns the acquired chunk's only reference.
            assert!(unsafe { LocalChunk::dec_ref(chunk) });
            // SAFETY: the uniquely owned zero-reference chunk belongs to the provider.
            unsafe { provider.release(chunk) };
            assert_eq!(provider.cached_chunks(), 1);
            assert_eq!(provider.cached_bytes(), u64::try_from(expected).unwrap());

            let reused = provider.acquire(1, SizeClass::ZERO).unwrap();
            assert_eq!(reused, chunk);
            assert_eq!(provider.normal_chunks_allocated(), 1);
            assert_eq!(provider.normal_chunks_reused(), 1);
            assert_eq!(provider.normal_chunks_reused_since_reset(), 1);
            assert_eq!(provider.cached_chunks(), 0);
            assert_eq!(provider.cached_bytes(), 0);
            // SAFETY: the reused chunk carries the one reference acquired above.
            assert!(unsafe { LocalChunk::dec_ref(reused) });
            // SAFETY: the chunk is uniquely owned at refcount zero.
            unsafe { provider.release(reused) };
            provider.drain_all();
            assert_eq!(provider.bytes_allocated(), 0);
            assert_eq!(provider.cached_chunks(), 0);
            assert_eq!(provider.cached_bytes(), 0);
        }
    }

    #[test]
    fn oversized_provider_rolls_back_overflow_and_failed_allocation() {
        for minimum in [0_usize, 1, 7, 8, 9, 4097] {
            let provider = LocalChunkProvider::new(Global, ChunkProviderConfig::default());
            let chunk = provider.acquire_oversized(minimum).unwrap();
            let capacity = minimum.next_multiple_of(mem::align_of::<usize>());

            // SAFETY: the acquired chunk remains live for the capacity read.
            assert_eq!(unsafe { chunk.as_ref() }.capacity(), capacity);
            // SAFETY: this test owns the acquired reference.
            assert!(unsafe { LocalChunk::dec_ref(chunk) });
            // SAFETY: the chunk is uniquely owned at refcount zero.
            unsafe { provider.release(chunk) };
            assert_eq!(provider.bytes_allocated(), 0);
        }

        let provider = LocalChunkProvider::new(Global, ChunkProviderConfig::new(usize::MAX, 4096));
        _ = provider.acquire_oversized(usize::MAX).unwrap_err();
        assert_eq!(provider.bytes_allocated(), 0);
    }

    #[derive(Clone)]
    struct ReentrantAllocator {
        state: Rc<RefCell<ReentrantState>>,
    }

    struct ReentrantState {
        provider: *const LocalChunkProvider<ReentrantAllocator>,
        armed: bool,
        acquired: Option<NonNull<LocalChunk<ReentrantAllocator>>>,
    }

    #[derive(Clone)]
    struct PanicOnceDeallocator {
        panic_next: Rc<Cell<bool>>,
        live_allocations: Rc<Cell<usize>>,
    }

    // SAFETY: allocation and deallocation forward to Global with unchanged
    // layouts. The planned panic occurs only after deallocation completes.
    unsafe impl Allocator for PanicOnceDeallocator {
        fn allocate(&self, layout: Layout) -> Result<NonNull<[u8]>, allocator_api2::alloc::AllocError> {
            let allocation = Global.allocate(layout)?;
            self.live_allocations.set(self.live_allocations.get() + 1);
            Ok(allocation)
        }

        unsafe fn deallocate(&self, ptr: NonNull<u8>, layout: Layout) {
            // SAFETY: successful calls originate from Global with this layout.
            unsafe { Global.deallocate(ptr, layout) };
            self.live_allocations.set(self.live_allocations.get() - 1);
            assert!(!self.panic_next.replace(false), "planned deallocation panic");
        }
    }

    // SAFETY: allocations and deallocations use `Global`. The callback only
    // re-enters the provider through the live pointer installed by the test.
    unsafe impl Allocator for ReentrantAllocator {
        fn allocate(&self, layout: Layout) -> Result<NonNull<[u8]>, AllocError> {
            Global.allocate(layout)
        }

        unsafe fn deallocate(&self, ptr: NonNull<u8>, layout: Layout) {
            // SAFETY: the pointer and layout originated from `Global`.
            unsafe { Global.deallocate(ptr, layout) };
            let provider = {
                let mut state = self.state.borrow_mut();
                if !state.armed {
                    return;
                }
                state.armed = false;
                state.provider
            };
            // SAFETY: the test retains the provider pointer until after the
            // reentrant operation completes.
            let provider = unsafe { &*provider };
            let acquired = provider
                .acquire(1, SizeClass::new(2))
                .expect("a fresh chunk satisfies the cache-miss request");
            self.state.borrow_mut().acquired = Some(acquired);
        }
    }

    fn make_cached_provider() -> Rc<LocalChunkProvider<ReentrantAllocator>> {
        let allocator = ReentrantAllocator {
            state: Rc::new(RefCell::new(ReentrantState {
                provider: ptr::null(),
                armed: false,
                acquired: None,
            })),
        };
        let state = Rc::clone(&allocator.state);
        let provider = LocalChunkProvider::new(allocator, ChunkProviderConfig::default());
        state.borrow_mut().provider = Rc::as_ptr(&provider);

        let larger = provider.allocate_fresh(SizeClass::new(1)).unwrap();
        unsafe {
            assert!(LocalChunk::dec_ref(larger));
            provider.release(larger);
        }
        let smaller = provider.allocate_fresh(SizeClass::ZERO).unwrap();
        unsafe {
            assert!(LocalChunk::dec_ref(smaller));
            provider.release(smaller);
        }
        state.borrow_mut().armed = true;
        provider
    }

    fn assert_reentrant_acquire_survives(operation: fn(&LocalChunkProvider<ReentrantAllocator>)) {
        let provider = make_cached_provider();
        operation(&provider);
        let acquired = provider
            .allocator
            .state
            .borrow_mut()
            .acquired
            .take()
            .expect("deallocator callback acquired the second chunk");
        // SAFETY: the callback transferred the acquired +1 reference to this
        // test and no cache traversal destroyed or resumed it afterward.
        unsafe {
            assert!(LocalChunk::dec_ref(acquired));
            provider.release(acquired);
        }
    }

    #[test]
    fn exact_cache_boundary_one_shot_is_freed_before_reacquisition() {
        let provider = LocalChunkProvider::new(Global, ChunkProviderConfig::new(8192, 4096));
        let raw_payload = 8192 - LocalChunk::<Global>::header_size();
        let min_payload = raw_payload - (mem::align_of::<usize>() - 1);
        let rounded_payload = min_payload.next_multiple_of(mem::align_of::<usize>());
        assert_eq!(LocalChunk::<Global>::footprint(rounded_payload).unwrap(), 8192);

        let first = provider.acquire_oversized(min_payload).unwrap();
        assert_eq!(provider.bytes_allocated(), 8192);
        // SAFETY: the test owns the freshly acquired reference.
        unsafe {
            assert!(LocalChunk::dec_ref(first));
            provider.release(first);
        }
        assert_eq!(provider.bytes_allocated(), 0);

        let second = provider.acquire_oversized(min_payload).unwrap();
        assert_eq!(provider.bytes_allocated(), 8192);
        // SAFETY: the test owns the freshly acquired reference.
        unsafe {
            assert!(LocalChunk::dec_ref(second));
            provider.release(second);
        }
        assert_eq!(provider.bytes_allocated(), 0);
    }

    #[test]
    fn one_shot_deallocation_panic_refunds_budget() {
        let panic_next = Rc::new(Cell::new(true));
        let live_allocations = Rc::new(Cell::new(0));
        let allocator = PanicOnceDeallocator {
            panic_next,
            live_allocations: Rc::clone(&live_allocations),
        };
        let payload = 8192;
        let worst_case = payload + mem::align_of::<[u8; 8192]>();
        let rounded_payload = worst_case.next_multiple_of(mem::align_of::<usize>());
        let budget = LocalChunk::<PanicOnceDeallocator>::footprint(rounded_payload).unwrap();
        let arena = crate::LocalArena::builder_in(allocator)
            .max_normal_alloc(4096)
            .byte_budget(budget)
            .build();
        let owner = arena.try_alloc_box([0_u8; 8192]).unwrap();
        assert_eq!(arena.stats().total_bytes_allocated, budget as u64);

        let result = catch_unwind(AssertUnwindSafe(|| drop(owner)));
        assert!(result.is_err());
        assert_eq!(live_allocations.get(), 0);
        assert_eq!(arena.stats().total_bytes_allocated, 0);

        let replacement = arena.try_alloc_box([0_u8; 8192]).unwrap();
        assert_eq!(arena.stats().total_bytes_allocated, budget as u64);
        drop(replacement);
    }

    #[test]
    fn provider_drop_releases_untouched_cache_tail_after_panic() {
        let panic_next = Rc::new(Cell::new(true));
        let live_allocations = Rc::new(Cell::new(0));
        let allocator = PanicOnceDeallocator {
            panic_next,
            live_allocations: Rc::clone(&live_allocations),
        };
        let provider = LocalChunkProvider::new(allocator, ChunkProviderConfig::default());
        for _ in 0..3 {
            let chunk = provider.allocate_fresh(SizeClass::ZERO).unwrap();
            // SAFETY: the test owns each fresh reference and returns it to the
            // provider cache before triggering provider cleanup.
            unsafe {
                assert!(LocalChunk::dec_ref(chunk));
                provider.release(chunk);
            }
        }
        assert_eq!(live_allocations.get(), 3);

        let result = catch_unwind(AssertUnwindSafe(|| drop(provider)));
        assert!(result.is_err());
        assert_eq!(live_allocations.get(), 0);
    }

    #[test]
    fn cache_floor_deallocation_panic_restores_detached_survivors() {
        let panic_next = Rc::new(Cell::new(true));
        let live_allocations = Rc::new(Cell::new(0));
        let allocator = PanicOnceDeallocator {
            panic_next,
            live_allocations: Rc::clone(&live_allocations),
        };
        let provider = LocalChunkProvider::new(allocator, ChunkProviderConfig::default());

        let smaller = provider.allocate_fresh(SizeClass::ZERO).unwrap();
        // SAFETY: the test owns the freshly acquired reference and transfers
        // the resulting zero-reference chunk to the provider cache.
        unsafe {
            assert!(LocalChunk::dec_ref(smaller));
            provider.release(smaller);
        }
        let larger = provider.allocate_fresh(SizeClass::new(1)).unwrap();
        // SAFETY: the test owns the freshly acquired reference and transfers
        // the resulting zero-reference chunk to the provider cache.
        unsafe {
            assert!(LocalChunk::dec_ref(larger));
            provider.release(larger);
        }
        assert_eq!(live_allocations.get(), 2);

        let result = catch_unwind(AssertUnwindSafe(|| {
            provider.advance_cache_floor(SizeClass::new(1));
        }));
        assert!(result.is_err());
        assert_eq!(live_allocations.get(), 1);
        assert_eq!(provider.cached_chunks(), 1);
        assert_eq!(provider.bytes_allocated(), SizeClass::new(1).bytes() as u64);

        drop(provider);
        assert_eq!(live_allocations.get(), 0);
    }

    #[test]
    fn pop_reloads_cache_after_reentrant_deallocation() {
        assert_reentrant_acquire_survives(|provider| {
            assert!(provider.pop(SizeClass::new(1)).is_none());
        });
    }

    #[test]
    fn cache_floor_reloads_cache_after_reentrant_deallocation() {
        assert_reentrant_acquire_survives(|provider| {
            provider.advance_cache_floor(SizeClass::new(1));
        });
    }

    #[test]
    fn cache_floor_evicts_detached_survivor_after_reentrant_floor_raise() {
        let allocator = ReentrantAllocator {
            state: Rc::new(RefCell::new(ReentrantState {
                provider: ptr::null(),
                armed: false,
                acquired: None,
            })),
        };
        let state = Rc::clone(&allocator.state);
        let provider = LocalChunkProvider::new(allocator, ChunkProviderConfig::default());
        state.borrow_mut().provider = Rc::as_ptr(&provider);

        // Push the smaller chunk first and the larger chunk second so the
        // larger chunk is detached into `survivors` before the smaller chunk's
        // deallocation callback raises the cache floor to SizeClass(2).
        let smaller = provider.allocate_fresh(SizeClass::ZERO).unwrap();
        // SAFETY: the test owns the freshly acquired chunk reference.
        unsafe {
            assert!(LocalChunk::dec_ref(smaller));
            provider.release(smaller);
        }
        let larger = provider.allocate_fresh(SizeClass::new(1)).unwrap();
        // SAFETY: the test owns the freshly acquired chunk reference.
        unsafe {
            assert!(LocalChunk::dec_ref(larger));
            provider.release(larger);
        }
        state.borrow_mut().armed = true;

        provider.advance_cache_floor(SizeClass::new(1));
        assert_eq!(provider.cached_chunks(), 0);

        let acquired = provider
            .allocator
            .state
            .borrow_mut()
            .acquired
            .take()
            .expect("deallocator callback acquired the second chunk");
        // SAFETY: the callback transferred the acquired +1 reference to this test.
        unsafe {
            assert!(LocalChunk::dec_ref(acquired));
            provider.release(acquired);
        }
    }
}
