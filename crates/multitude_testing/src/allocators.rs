// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Allocator fixtures that inject failures and track backing allocations.

use core::alloc::Layout;
use core::cell::Cell;
use core::ptr::NonNull;
use core::sync::atomic::{AtomicBool, AtomicIsize, AtomicUsize, Ordering};
use std::rc::Rc;
use std::sync::Arc;

use allocator_api2::alloc::{AllocError, Allocator, Global};

/// Fails allocations after a fixed number of successful global allocations.
///
/// Clones share one allocation budget. This allocator is for single-threaded
/// tests; use [`SendFailingAllocator`] in code that needs `Send` and `Sync`.
#[derive(Clone, Debug)]
pub struct FailingAllocator {
    remaining: Rc<Cell<usize>>,
}

impl FailingAllocator {
    /// Creates an allocator that permits `allow_n_allocs` successful allocations.
    #[must_use]
    #[inline]
    pub fn new(allow_n_allocs: usize) -> Self {
        Self {
            remaining: Rc::new(Cell::new(allow_n_allocs)),
        }
    }

    /// Runs an allocation against the shared budget using `allocate_backing`.
    fn allocate_with(
        &self,
        layout: Layout,
        allocate_backing: impl FnOnce(Layout) -> Result<NonNull<[u8]>, AllocError>,
    ) -> Result<NonNull<[u8]>, AllocError> {
        let remaining = self.remaining.get();
        if remaining == 0 {
            return Err(AllocError);
        }
        self.remaining.set(remaining - 1);

        match allocate_backing(layout) {
            Ok(pointer) => Ok(pointer),
            Err(error) => {
                // A failed backing allocation did not consume the promised budget.
                self.remaining.set(remaining);
                Err(error)
            }
        }
    }
}

// SAFETY: Successful calls forward to `Global`. Budget changes do not alter the
// allocation or deallocation contract.
unsafe impl Allocator for FailingAllocator {
    fn allocate(&self, layout: Layout) -> Result<NonNull<[u8]>, AllocError> {
        self.allocate_with(layout, |layout| Global.allocate(layout))
    }

    unsafe fn deallocate(&self, ptr: NonNull<u8>, layout: Layout) {
        // SAFETY: The caller provides the pointer and layout required by the
        // allocator contract, so forwarding preserves that contract.
        unsafe { Global.deallocate(ptr, layout) };
    }
}

/// Fails its first allocation and forwards every later allocation.
///
/// Clones share the one-time failure state. This allocator is for
/// single-threaded tests.
#[derive(Clone, Debug)]
pub struct FailOnceAllocator {
    fail_next: Rc<Cell<bool>>,
}

impl FailOnceAllocator {
    /// Creates an allocator that fails its next allocation.
    #[must_use]
    #[inline]
    pub fn new() -> Self {
        Self {
            fail_next: Rc::new(Cell::new(true)),
        }
    }
}

impl Default for FailOnceAllocator {
    #[inline]
    fn default() -> Self {
        Self::new()
    }
}

// SAFETY: Each successful allocation and deallocation is forwarded to `Global`.
unsafe impl Allocator for FailOnceAllocator {
    fn allocate(&self, layout: Layout) -> Result<NonNull<[u8]>, AllocError> {
        if self.fail_next.replace(false) {
            Err(AllocError)
        } else {
            Global.allocate(layout)
        }
    }

    unsafe fn deallocate(&self, ptr: NonNull<u8>, layout: Layout) {
        // SAFETY: The caller provides the pointer and layout required by the
        // allocator contract, so forwarding preserves that contract.
        unsafe { Global.deallocate(ptr, layout) };
    }
}

/// Panics on one selected allocation attempt and forwards every other request
/// to `Global`.
///
/// Clones share the countdown state. This allocator is `Send + Sync`.
#[derive(Clone, Debug)]
pub struct PanicOnceAllocator {
    remaining_before_panic: Arc<AtomicUsize>,
}

impl PanicOnceAllocator {
    /// Creates an allocator that forwards `allocations_before_panic` requests
    /// before panicking once on the next allocation attempt.
    #[must_use]
    #[inline]
    pub fn new(allocations_before_panic: usize) -> Self {
        Self {
            remaining_before_panic: Arc::new(AtomicUsize::new(allocations_before_panic)),
        }
    }
}

// SAFETY: Successful requests forward unchanged to `Global`; the selected
// request panics before obtaining or retaining any backing allocation.
unsafe impl Allocator for PanicOnceAllocator {
    fn allocate(&self, layout: Layout) -> Result<NonNull<[u8]>, AllocError> {
        let remaining = self
            .remaining_before_panic
            .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |value| {
                Some(if value == 0 { usize::MAX } else { value - 1 })
            })
            .unwrap_or_else(|remaining| remaining);
        assert!(remaining != 0, "planned backing-allocation panic");
        Global.allocate(layout)
    }

    unsafe fn deallocate(&self, ptr: NonNull<u8>, layout: Layout) {
        // SAFETY: Successful allocations forward to `Global`, so the matching
        // pointer and layout satisfy `Global`'s deallocation contract.
        unsafe { Global.deallocate(ptr, layout) };
    }
}

/// Panics once after forwarding a deallocation and tracks live allocations.
///
/// Clones share the one-time panic state and allocation count. This allocator
/// is `Send + Sync`, so tests can exercise deallocation across threads.
/// `grow`, `grow_zeroed`, and `shrink` always return `Err(AllocError)`, leaving
/// the original allocation unchanged and owned by the caller. The rejected
/// resize also leaves the one-shot panic armed for explicit `deallocate`.
#[derive(Clone, Debug)]
pub struct PanicOnceDeallocator {
    /// Signals whether a deallocation should still trigger the planned panic.
    panic_next: Arc<AtomicBool>,
    /// Records the number of allocations that this allocator has not released.
    live_allocations: Arc<AtomicIsize>,
}

impl PanicOnceDeallocator {
    /// Creates an allocator with no live allocations and an armed panic.
    #[must_use]
    #[inline]
    pub fn new() -> Self {
        Self {
            panic_next: Arc::new(AtomicBool::new(true)),
            live_allocations: Arc::new(AtomicIsize::new(0)),
        }
    }

    /// Returns the observed number of live allocations.
    #[must_use]
    #[inline]
    pub fn live_allocations(&self) -> isize {
        // Relaxed ordering is sufficient because this counter observes test
        // state and does not synchronize access to other data.
        self.live_allocations.load(Ordering::Relaxed)
    }
}

impl Default for PanicOnceDeallocator {
    #[inline]
    fn default() -> Self {
        Self::new()
    }
}

// SAFETY: Successful allocations and deallocations use `Global` unchanged.
// Resize operations reject without taking ownership of or modifying the old
// allocation. The counters and panic flag affect only test behavior.
unsafe impl Allocator for PanicOnceDeallocator {
    fn allocate(&self, layout: Layout) -> Result<NonNull<[u8]>, AllocError> {
        let pointer = Global.allocate(layout)?;
        // Relaxed ordering is sufficient because this counter is independent
        // observational state and does not protect allocated memory.
        self.live_allocations.fetch_add(1, Ordering::Relaxed);
        Ok(pointer)
    }

    unsafe fn deallocate(&self, ptr: NonNull<u8>, layout: Layout) {
        // SAFETY: The caller provides a pointer and layout allocated through
        // this allocator, which forwards successful allocations to `Global`.
        unsafe { Global.deallocate(ptr, layout) };
        // Relaxed ordering is sufficient because neither atomic synchronizes
        // access to other state; the swap's modification order selects panic.
        self.live_allocations.fetch_sub(1, Ordering::Relaxed);
        assert!(!self.panic_next.swap(false, Ordering::Relaxed), "planned deallocation panic");
    }

    unsafe fn grow(&self, _ptr: NonNull<u8>, _old_layout: Layout, _new_layout: Layout) -> Result<NonNull<[u8]>, AllocError> {
        // Default resize implementations can call `deallocate`; rejecting the
        // resize keeps the planned panic at the explicit deallocation boundary.
        Err(AllocError)
    }

    unsafe fn grow_zeroed(&self, _ptr: NonNull<u8>, _old_layout: Layout, _new_layout: Layout) -> Result<NonNull<[u8]>, AllocError> {
        Err(AllocError)
    }

    unsafe fn shrink(&self, _ptr: NonNull<u8>, _old_layout: Layout, _new_layout: Layout) -> Result<NonNull<[u8]>, AllocError> {
        Err(AllocError)
    }
}

/// Tracks live allocation counts and bytes for single-threaded tests.
///
/// Clones share the same counters.
#[derive(Clone, Debug, Default)]
pub struct TrackingAllocator {
    live_chunks: Rc<Cell<isize>>,
    live_bytes: Rc<Cell<isize>>,
}

impl TrackingAllocator {
    /// Creates an allocator with empty counters.
    #[must_use]
    #[inline]
    pub fn new() -> Self {
        Self::default()
    }

    /// Returns the current number of live allocations.
    #[must_use]
    #[inline]
    pub fn live_chunks(&self) -> isize {
        self.live_chunks.get()
    }

    /// Returns the current number of live allocated bytes.
    #[must_use]
    #[inline]
    pub fn live_bytes(&self) -> isize {
        self.live_bytes.get()
    }
}

// SAFETY: Allocation and deallocation are forwarded to `Global`; the counters
// only observe successful operations.
unsafe impl Allocator for TrackingAllocator {
    #[expect(clippy::cast_possible_wrap, reason = "test allocator chunk sizes fit in isize")]
    fn allocate(&self, layout: Layout) -> Result<NonNull<[u8]>, AllocError> {
        let pointer = Global.allocate(layout)?;
        self.live_chunks.set(self.live_chunks.get() + 1);
        self.live_bytes.set(self.live_bytes.get() + layout.size() as isize);
        Ok(pointer)
    }

    #[expect(clippy::cast_possible_wrap, reason = "test allocator chunk sizes fit in isize")]
    unsafe fn deallocate(&self, ptr: NonNull<u8>, layout: Layout) {
        // SAFETY: The caller provides the pointer and layout required by the
        // allocator contract, so forwarding preserves that contract.
        unsafe { Global.deallocate(ptr, layout) };
        self.live_chunks.set(self.live_chunks.get() - 1);
        self.live_bytes.set(self.live_bytes.get() - layout.size() as isize);
    }
}

/// Tracks live allocation counts and bytes in thread-safe tests.
///
/// Clones share the same counters.
#[derive(Clone, Debug, Default)]
pub struct SendTrackingAllocator {
    live_chunks: Arc<AtomicIsize>,
    live_bytes: Arc<AtomicIsize>,
}

impl SendTrackingAllocator {
    /// Creates an allocator with empty counters.
    #[must_use]
    #[inline]
    pub fn new() -> Self {
        Self::default()
    }

    /// Returns the current number of live allocations.
    #[must_use]
    #[inline]
    pub fn live_chunks(&self) -> isize {
        // Relaxed ordering is sufficient because this counter is observational
        // test state and is not used to synchronize access to other data.
        self.live_chunks.load(Ordering::Relaxed)
    }

    /// Returns the current number of live allocated bytes.
    #[must_use]
    #[inline]
    pub fn live_bytes(&self) -> isize {
        // Relaxed ordering is sufficient because this counter is observational
        // test state and is not used to synchronize access to other data.
        self.live_bytes.load(Ordering::Relaxed)
    }
}

// SAFETY: Allocation and deallocation are forwarded to `Global`; the atomic
// counters only observe successful operations.
unsafe impl Allocator for SendTrackingAllocator {
    #[expect(clippy::cast_possible_wrap, reason = "test allocator chunk sizes fit in isize")]
    fn allocate(&self, layout: Layout) -> Result<NonNull<[u8]>, AllocError> {
        let pointer = Global.allocate(layout)?;
        // Relaxed ordering is sufficient because the counters are independent
        // observations, not synchronization for other state.
        self.live_chunks.fetch_add(1, Ordering::Relaxed);
        self.live_bytes.fetch_add(layout.size() as isize, Ordering::Relaxed);
        Ok(pointer)
    }

    #[expect(clippy::cast_possible_wrap, reason = "test allocator chunk sizes fit in isize")]
    unsafe fn deallocate(&self, ptr: NonNull<u8>, layout: Layout) {
        // SAFETY: The caller provides the pointer and layout required by the
        // allocator contract, so forwarding preserves that contract.
        unsafe { Global.deallocate(ptr, layout) };
        // Relaxed ordering is sufficient because the counters are independent
        // observations, not synchronization for other state.
        self.live_chunks.fetch_sub(1, Ordering::Relaxed);
        self.live_bytes.fetch_sub(layout.size() as isize, Ordering::Relaxed);
    }
}

/// Caps successful allocations with a shared budget.
///
/// Clones share one atomic budget. An in-flight allocation reserves a slot
/// before forwarding to `Global`. Concurrent callers fail immediately with
/// [`AllocError`] while no slots are available. If the forwarded allocation
/// fails, the call refunds its reserved slot. The allocator is `Send + Sync`,
/// so tests can use it with `Arc` and cross-thread allocation paths.
#[derive(Clone, Debug)]
pub struct SendFailingAllocator {
    remaining: Arc<AtomicUsize>,
}

impl SendFailingAllocator {
    /// Creates an allocator whose clones share a cap on successful allocations.
    ///
    /// Each in-flight call reserves one of `allow_n_allocs` slots before it
    /// forwards to `Global`. Calls that find no available slot return
    /// [`AllocError`] immediately. A failed forwarded allocation refunds its
    /// slot, so it does not consume the successful-allocation budget.
    #[must_use]
    #[inline]
    pub fn new(allow_n_allocs: usize) -> Self {
        Self {
            remaining: Arc::new(AtomicUsize::new(allow_n_allocs)),
        }
    }

    /// Runs an allocation against the shared budget using `allocate_backing`.
    fn allocate_with(
        &self,
        layout: Layout,
        allocate_backing: impl FnOnce(Layout) -> Result<NonNull<[u8]>, AllocError>,
    ) -> Result<NonNull<[u8]>, AllocError> {
        let mut remaining = self.remaining.load(Ordering::Relaxed);
        loop {
            if remaining == 0 {
                return Err(AllocError);
            }

            // Relaxed ordering is sufficient because the counter is the only
            // state synchronized by this allocator.
            match self
                .remaining
                .compare_exchange_weak(remaining, remaining - 1, Ordering::Relaxed, Ordering::Relaxed)
            {
                Ok(_) => break,
                Err(actual) => remaining = actual,
            }
        }

        match allocate_backing(layout) {
            Ok(pointer) => Ok(pointer),
            Err(error) => {
                // A failed global allocation did not consume the promised
                // budget. Relaxed ordering suffices because only this count
                // is being restored.
                self.remaining.fetch_add(1, Ordering::Relaxed);
                Err(error)
            }
        }
    }
}

// SAFETY: Successful calls forward to `Global`. The atomic counter only manages
// the number of calls that the test is permitted to allocate successfully.
unsafe impl Allocator for SendFailingAllocator {
    fn allocate(&self, layout: Layout) -> Result<NonNull<[u8]>, AllocError> {
        self.allocate_with(layout, |layout| Global.allocate(layout))
    }

    unsafe fn deallocate(&self, ptr: NonNull<u8>, layout: Layout) {
        // SAFETY: The caller provides the pointer and layout required by the
        // allocator contract, so forwarding preserves that contract.
        unsafe { Global.deallocate(ptr, layout) };
    }
}

#[cfg(test)]
mod tests {
    use core::alloc::Layout;

    use allocator_api2::alloc::{AllocError, Allocator};

    use super::{FailingAllocator, SendFailingAllocator};

    #[test]
    fn failing_allocator_refunds_rejected_backing_allocation() {
        let allocator = FailingAllocator::new(1);
        let clone = allocator.clone();
        let layout = Layout::new::<u64>();

        allocator.allocate_with(layout, |_| Err(AllocError)).unwrap_err();
        let pointer = clone.allocate(layout).unwrap();
        // SAFETY: `pointer` came from `clone` with `layout` and is not used
        // after this deallocation.
        unsafe { clone.deallocate(pointer.cast(), layout) };
        allocator.allocate(layout).unwrap_err();
    }

    #[test]
    fn send_failing_allocator_refunds_rejected_backing_allocation() {
        let allocator = SendFailingAllocator::new(1);
        let clone = allocator.clone();
        let layout = Layout::new::<u64>();

        allocator.allocate_with(layout, |_| Err(AllocError)).unwrap_err();
        let pointer = clone.allocate(layout).unwrap();
        // SAFETY: `pointer` came from `clone` with `layout` and is not used
        // after this deallocation.
        unsafe { clone.deallocate(pointer.cast(), layout) };
        allocator.allocate(layout).unwrap_err();
    }
}
