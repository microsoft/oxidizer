// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

// Test-only helper crate: production tests exercise these utilities as needed,
// so this crate does not have a meaningful independent line-coverage gate.
#![cfg_attr(coverage_nightly, feature(coverage_attribute))]
#![cfg_attr(coverage_nightly, coverage(off))]

//! Shared test helpers for the `multitude` crate.

use core::alloc::Layout;
use core::cell::Cell;
use core::hash::{Hash, Hasher};
use core::ptr::NonNull;
use core::sync::atomic::{AtomicIsize, AtomicUsize, Ordering};
use std::collections::hash_map::DefaultHasher;
use std::rc::Rc;
use std::sync::Arc;

use allocator_api2::alloc::{AllocError, Allocator, Global};

/// Calculates the standard-library hash of a value.
#[must_use]
pub fn hash_of<T: Hash>(value: &T) -> u64 {
    let mut hasher = DefaultHasher::new();
    value.hash(&mut hasher);
    hasher.finish()
}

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
}

// SAFETY: Successful calls forward to `Global`. Budget changes do not alter the
// allocation or deallocation contract.
unsafe impl Allocator for FailingAllocator {
    fn allocate(&self, layout: Layout) -> Result<NonNull<[u8]>, AllocError> {
        let remaining = self.remaining.get();
        if remaining == 0 {
            return Err(AllocError);
        }
        self.remaining.set(remaining - 1);

        match Global.allocate(layout) {
            Ok(pointer) => Ok(pointer),
            Err(error) => {
                // A failed global allocation did not consume the promised budget.
                self.remaining.set(remaining);
                Err(error)
            }
        }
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

/// Fails allocations after a shared number of successful allocations.
///
/// Clones share one atomic budget. The allocator is `Send + Sync`, so tests can
/// use it with `Arc` and cross-thread allocation paths.
#[derive(Clone, Debug)]
pub struct SendFailingAllocator {
    remaining: Arc<AtomicUsize>,
}

impl SendFailingAllocator {
    /// Creates an allocator that permits `allow_n_allocs` successful allocations.
    #[must_use]
    #[inline]
    pub fn new(allow_n_allocs: usize) -> Self {
        Self {
            remaining: Arc::new(AtomicUsize::new(allow_n_allocs)),
        }
    }
}

// SAFETY: Successful calls forward to `Global`. The atomic counter only manages
// the number of calls that the test is permitted to allocate successfully.
unsafe impl Allocator for SendFailingAllocator {
    fn allocate(&self, layout: Layout) -> Result<NonNull<[u8]>, AllocError> {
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

        match Global.allocate(layout) {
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

    unsafe fn deallocate(&self, ptr: NonNull<u8>, layout: Layout) {
        // SAFETY: The caller provides the pointer and layout required by the
        // allocator contract, so forwarding preserves that contract.
        unsafe { Global.deallocate(ptr, layout) };
    }
}

/// Records a label in the current thread's drop log when dropped.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Droppy(
    /// The label to record when this value is dropped.
    pub &'static str,
);

std::thread_local! {
    static DROPPY_LOG: Cell<Option<Vec<&'static str>>> = const { Cell::new(None) };
}

impl Drop for Droppy {
    fn drop(&mut self) {
        DROPPY_LOG.with(|cell| {
            let mut log = cell.take().unwrap_or_default();
            log.push(self.0);
            cell.set(Some(log));
        });
    }
}

impl Droppy {
    /// Removes and returns labels dropped on the current thread.
    #[must_use]
    pub fn take_log() -> Vec<&'static str> {
        DROPPY_LOG.with(|cell| cell.take().unwrap_or_default())
    }
}

/// Counts each drop of this value and its clones.
#[derive(Clone, Debug, Default)]
pub struct DropCounter(
    /// The counter shared by all clones.
    pub Arc<AtomicUsize>,
);

impl DropCounter {
    /// Creates a drop counter whose initial count is zero.
    #[must_use]
    #[inline]
    pub fn new() -> Self {
        Self::default()
    }

    /// Returns the number of values dropped so far.
    #[must_use]
    #[inline]
    pub fn count(&self) -> usize {
        // Relaxed ordering is sufficient because this counter is observational
        // test state and is not used to synchronize access to other data.
        self.0.load(Ordering::Relaxed)
    }
}

impl Drop for DropCounter {
    fn drop(&mut self) {
        // Relaxed ordering is sufficient because each drop only updates an
        // independent observational count.
        self.0.fetch_add(1, Ordering::Relaxed);
    }
}
