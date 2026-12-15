// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Non-atomic chunk cache for [`LocalArena`](crate::LocalArena).

#![allow(
    clippy::undocumented_unsafe_blocks,
    reason = "cache-link accesses run under the provider's single-thread ownership invariant"
)]

use alloc::rc::{Rc, Weak};
use core::cell::Cell;
use core::mem;
use core::ptr::{self, NonNull};

use allocator_api2::alloc::Allocator;

use super::chunk_provider::ChunkProviderConfig;
use super::constants::{MAX_CHUNK_BYTES, MIN_CHUNK_BYTES, SizeClass};
use super::local_chunk::LocalChunk;
use crate::AllocError;

/// Rolls back a charged byte reservation if chunk allocation does not return.
struct ReservationGuard<'a, A: Allocator + Clone> {
    provider: &'a LocalChunkProvider<A>,
    bytes: usize,
    armed: bool,
}

impl<'a, A: Allocator + Clone> ReservationGuard<'a, A> {
    /// Charges the provider while retaining rollback ownership for unwind.
    fn new(provider: &'a LocalChunkProvider<A>, bytes: usize) -> Result<Self, AllocError> {
        provider.reserve_bytes(bytes)?;
        Ok(Self {
            provider,
            bytes,
            armed: true,
        })
    }

    /// Keeps the reservation after the backing allocation succeeds.
    fn disarm(mut self) {
        self.armed = false;
    }
}

impl<A: Allocator + Clone> Drop for ReservationGuard<'_, A> {
    fn drop(&mut self) {
        if self.armed {
            self.provider.release_reservation(self.bytes);
        }
    }
}

/// Allocates, budgets, and caches chunks for one local arena.
pub(crate) struct LocalChunkProvider<A: Allocator + Clone> {
    allocator: Rc<A>,
    config: ChunkProviderConfig,
    weak_self: Weak<Self>,
    bytes_outstanding: Cell<usize>,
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

    #[inline]
    pub(crate) fn allocator(&self) -> &A {
        self.allocator.as_ref()
    }

    #[inline]
    pub(crate) fn config(&self) -> ChunkProviderConfig {
        self.config
    }

    /// Acquires a normal chunk satisfying `min_payload`.
    pub(crate) fn acquire(&self, min_payload: usize, ratchet_class: SizeClass) -> Result<NonNull<LocalChunk<A>>, AllocError> {
        let needed = LocalChunk::<A>::header_size()
            .checked_add(min_payload)
            .ok_or(AllocError::CAPACITY_OVERFLOW)?;
        debug_assert!(
            min_payload <= self.config.max_normal_alloc() && needed <= MAX_CHUNK_BYTES,
            "normal local acquire request must fit a cache class"
        );
        let class = SizeClass::min_for_bytes(needed).max(ratchet_class);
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
        let mask = mem::align_of::<usize>() - 1;
        let payload = min_payload
            .checked_add(mask)
            .map(|value| value & !mask)
            .ok_or(AllocError::CAPACITY_OVERFLOW)?;
        let footprint = LocalChunk::<A>::footprint(payload)?;
        let reservation = ReservationGuard::new(self, footprint)?;
        let chunk = LocalChunk::allocate(Rc::clone(&self.allocator), Weak::clone(&self.weak_self), payload, false)?;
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
    /// `chunk` must be uniquely owned at refcount zero.
    pub(crate) unsafe fn release(&self, chunk: NonNull<LocalChunk<A>>) {
        let total = LocalChunk::<A>::footprint(unsafe { chunk.as_ref() }.capacity())
            .expect("a released local chunk retains its valid allocation layout");
        #[cfg(any(test, feature = "stats"))]
        {
            let wasted = u64::from(unsafe { chunk.as_ref() }.wasted_at_retire());
            if wasted != 0 {
                self.wasted_tail_bytes.set(self.wasted_tail_bytes.get() - wasted);
            }
        }
        if !unsafe { chunk.as_ref() }.is_cacheable() || !cacheable(total) || total < SizeClass::new(self.cache_class.get()).bytes() {
            // SAFETY: the chunk is uniquely owned at zero references.
            unsafe { LocalChunk::destroy(chunk) };
            self.release_bytes(total);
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
        let payload = total - LocalChunk::<A>::header_size();
        let reservation = ReservationGuard::new(self, total)?;
        let chunk = LocalChunk::allocate(Rc::clone(&self.allocator), Weak::clone(&self.weak_self), payload, true)?;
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
        loop {
            let mut destroyed = false;
            let mut current = self.cache.replace(ptr::null_mut());
            let mut survivors = ptr::null_mut();
            while !current.is_null() {
                // SAFETY: the detached list exclusively owns every linked chunk.
                let chunk = unsafe {
                    let fat = LocalChunk::<A>::header_to_fat(current);
                    NonNull::new_unchecked(fat)
                };
                // SAFETY: the chunk link is exclusively owned during the walk.
                let next = unsafe { LocalChunk::next(chunk) };
                let total = LocalChunk::<A>::footprint(unsafe { chunk.as_ref() }.capacity())
                    .expect("cached local chunk retains a valid allocation layout");
                #[cfg(any(test, feature = "stats"))]
                self.record_cache_remove(total);
                self.cache.set(next);
                let minimum = SizeClass::new(self.cache_class.get()).bytes();
                if total >= minimum {
                    // The private survivor list keeps accepted entries from
                    // being revisited while the public head is exposed to
                    // reentrant allocator callbacks.
                    unsafe { LocalChunk::set_next(chunk, survivors) };
                    survivors = current;
                    current = next;
                } else {
                    // SAFETY: the evicted zero-reference chunk is uniquely owned.
                    unsafe { LocalChunk::destroy(chunk) };
                    self.release_bytes(total);
                    destroyed = true;
                    // Destruction calls the backing allocator and can re-enter
                    // this provider. Resume from the cache head rather than a
                    // link saved across that callback.
                    current = self.cache.get();
                }
            }

            while !survivors.is_null() {
                // SAFETY: the private survivor list exclusively owns each entry.
                let chunk = unsafe {
                    let fat = LocalChunk::<A>::header_to_fat(survivors);
                    NonNull::new_unchecked(fat)
                };
                let next = unsafe { LocalChunk::next(chunk) };
                let total = LocalChunk::<A>::footprint(unsafe { chunk.as_ref() }.capacity())
                    .expect("cached local chunk retains a valid allocation layout");
                // SAFETY: `chunk` remains exclusively owned until `push`.
                unsafe { self.push(chunk, total) };
                survivors = next;
            }

            if !destroyed {
                break;
            }
        }
    }

    fn pop(&self, class: SizeClass) -> Option<NonNull<LocalChunk<A>>> {
        let requested_minimum = class.bytes();
        let mut head = self.cache.get();
        loop {
            if head.is_null() {
                return None;
            }
            // SAFETY: the cache owns every linked zero-reference chunk.
            let chunk = unsafe {
                let fat = LocalChunk::<A>::header_to_fat(head);
                NonNull::new_unchecked(fat)
            };
            // SAFETY: the cache is single-threaded and exclusively owns the
            // link during this pop.
            let next = unsafe { LocalChunk::next(chunk) };
            self.cache.set(next);
            let total = LocalChunk::<A>::footprint(unsafe { chunk.as_ref() }.capacity())
                .expect("cached local chunk retains a valid allocation layout");
            #[cfg(any(test, feature = "stats"))]
            self.record_cache_remove(total);
            let minimum = requested_minimum.max(SizeClass::new(self.cache_class.get()).bytes());
            if total >= minimum {
                return Some(chunk);
            }
            // SAFETY: the below-floor entry is exclusively owned after pop.
            unsafe { LocalChunk::destroy(chunk) };
            self.release_bytes(total);
            // Destruction can re-enter and mutate the intrusive cache.
            head = self.cache.get();
        }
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
            return Err(AllocError::ALLOCATOR_FAILED);
        };
        if next > self.config.byte_budget() {
            return Err(AllocError::ALLOCATOR_FAILED);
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
        let mut current = self.cache.replace(ptr::null_mut());
        while !current.is_null() {
            // SAFETY: provider drop owns every linked zero-reference chunk.
            let chunk = unsafe {
                let fat = LocalChunk::<A>::header_to_fat(current);
                NonNull::new_unchecked(fat)
            };
            // SAFETY: provider drop has exclusive ownership of the list.
            current = unsafe { LocalChunk::next(chunk) };
            let total = LocalChunk::<A>::footprint(unsafe { chunk.as_ref() }.capacity())
                .expect("cached local chunk retains a valid allocation layout");
            #[cfg(any(test, feature = "stats"))]
            self.record_cache_remove(total);
            // SAFETY: provider drop exclusively owns the zero-reference chunk.
            unsafe { LocalChunk::destroy(chunk) };
            self.release_bytes(total);
        }
    }
}

impl<A: Allocator + Clone> Drop for LocalChunkProvider<A> {
    fn drop(&mut self) {
        self.drain_all();
    }
}

#[inline]
fn cacheable(total: usize) -> bool {
    (MIN_CHUNK_BYTES..=MAX_CHUNK_BYTES).contains(&total) && total.is_power_of_two()
}

#[cfg(test)]
mod tests {
    use core::alloc::Layout;
    use core::cell::RefCell;

    use allocator_api2::alloc::{AllocError, Global};

    use super::*;

    #[derive(Clone)]
    struct ReentrantAllocator {
        state: Rc<RefCell<ReentrantState>>,
    }

    struct ReentrantState {
        provider: *const LocalChunkProvider<ReentrantAllocator>,
        armed: bool,
        acquired: Option<NonNull<LocalChunk<ReentrantAllocator>>>,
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
                .acquire(1, SizeClass::ZERO)
                .expect("the remaining cached chunk satisfies the request");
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
}
