// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Allocator fixtures that inject failures and track backing allocations.

use core::alloc::Layout;
use core::cell::Cell;
use core::ptr::NonNull;

use allocator_api2::alloc::{AllocError, Allocator, Global};

/// Allocator that fails its `allocate` calls after the first `n`
/// successes. Used to drive the `try_alloc*` / `panic_alloc` Err
/// branches that aren't reachable with the global allocator under
/// normal test conditions.
///
/// Cloned references share the same underlying counter (interior
/// mutability via `Rc<Cell<usize>>` on the test side; here we wrap
/// the count in a heap pointer for `Clone` to copy).
#[derive(Clone)]
pub struct FailingAllocator {
    remaining: std::rc::Rc<Cell<usize>>,
}

impl FailingAllocator {
    pub fn new(allow_n_allocs: usize) -> Self {
        Self {
            remaining: std::rc::Rc::new(Cell::new(allow_n_allocs)),
        }
    }
}

// SAFETY: forwards to Global on success; fails atomically on exhaustion.
unsafe impl Allocator for FailingAllocator {
    fn allocate(&self, layout: Layout) -> Result<NonNull<[u8]>, AllocError> {
        let r = self.remaining.get();
        if r == 0 {
            return Err(AllocError);
        }
        self.remaining.set(r - 1);
        // Only a *successful* `Global.allocate` counts against the budget; if
        // the global allocator itself fails, give the claimed slot back so the
        // "fails after the first `n` successes" contract stays accurate.
        match Global.allocate(layout) {
            Ok(p) => Ok(p),
            Err(e) => {
                self.remaining.set(r);
                Err(e)
            }
        }
    }

    unsafe fn deallocate(&self, ptr: NonNull<u8>, layout: Layout) {
        // SAFETY: forwarded — caller's contract.
        unsafe { Global.deallocate(ptr, layout) };
    }
}

/// Allocator that fails its first allocation and forwards every later request.
#[derive(Clone)]
pub struct FailOnceAllocator {
    fail_next: std::rc::Rc<Cell<bool>>,
}

impl FailOnceAllocator {
    pub fn new() -> Self {
        Self {
            fail_next: std::rc::Rc::new(Cell::new(true)),
        }
    }
}

// SAFETY: forwards to Global after the first deterministic failure.
unsafe impl Allocator for FailOnceAllocator {
    fn allocate(&self, layout: Layout) -> Result<NonNull<[u8]>, AllocError> {
        if self.fail_next.replace(false) {
            Err(AllocError)
        } else {
            Global.allocate(layout)
        }
    }

    unsafe fn deallocate(&self, ptr: NonNull<u8>, layout: Layout) {
        // SAFETY: forwarded — caller's contract.
        unsafe { Global.deallocate(ptr, layout) };
    }
}

/// Allocator that panics on one selected successful reservation and forwards
/// every other request to `Global`.
#[derive(Clone)]
pub struct PanicOnceAllocator {
    remaining_before_panic: std::sync::Arc<core::sync::atomic::AtomicUsize>,
}

impl PanicOnceAllocator {
    pub fn new(allocations_before_panic: usize) -> Self {
        Self {
            remaining_before_panic: std::sync::Arc::new(core::sync::atomic::AtomicUsize::new(allocations_before_panic)),
        }
    }
}

// SAFETY: successful requests forward unchanged to Global; the selected
// request panics before obtaining or retaining any backing allocation.
unsafe impl Allocator for PanicOnceAllocator {
    fn allocate(&self, layout: Layout) -> Result<NonNull<[u8]>, AllocError> {
        use core::sync::atomic::Ordering;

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
        // SAFETY: successful allocations forward to Global, so the matching
        // pointer and layout satisfy Global's deallocation contract.
        unsafe { Global.deallocate(ptr, layout) };
    }
}

/// Allocator that tracks live allocations and panics after completing its
/// first deallocation.
#[derive(Clone)]
pub struct PanicOnceDeallocator {
    panic_next: std::sync::Arc<core::sync::atomic::AtomicBool>,
    live_allocations: std::sync::Arc<core::sync::atomic::AtomicIsize>,
}

impl PanicOnceDeallocator {
    pub fn new() -> Self {
        Self {
            panic_next: std::sync::Arc::new(core::sync::atomic::AtomicBool::new(true)),
            live_allocations: std::sync::Arc::new(core::sync::atomic::AtomicIsize::new(0)),
        }
    }

    pub fn live_allocations(&self) -> isize {
        self.live_allocations.load(core::sync::atomic::Ordering::Relaxed)
    }
}

// SAFETY: forwards every allocation and deallocation to Global exactly once;
// the deliberate panic occurs only after Global has completed the deallocation.
unsafe impl Allocator for PanicOnceDeallocator {
    fn allocate(&self, layout: Layout) -> Result<NonNull<[u8]>, AllocError> {
        let ptr = Global.allocate(layout)?;
        self.live_allocations.fetch_add(1, core::sync::atomic::Ordering::Relaxed);
        Ok(ptr)
    }

    unsafe fn deallocate(&self, ptr: NonNull<u8>, layout: Layout) {
        // SAFETY: forwarded — caller's contract.
        unsafe { Global.deallocate(ptr, layout) };
        self.live_allocations.fetch_sub(1, core::sync::atomic::Ordering::Relaxed);
        // The relaxed swap only consumes the one-shot flag. It publishes no
        // state that another thread must observe before accessing other data.
        assert!(
            !self.panic_next.swap(false, core::sync::atomic::Ordering::Relaxed),
            "planned deallocation panic"
        );
    }
}

/// Allocator that tracks live allocations (count and bytes) so tests
/// can detect leaks across an `Arena`'s lifetime. Tracks `allocate`
/// vs. `deallocate` and `grow`/`shrink` deltas.
#[derive(Clone)]
pub struct TrackingAllocator {
    live_chunks: std::rc::Rc<Cell<isize>>,
    live_bytes: std::rc::Rc<Cell<isize>>,
}

impl TrackingAllocator {
    pub fn new() -> Self {
        Self {
            live_chunks: std::rc::Rc::new(Cell::new(0)),
            live_bytes: std::rc::Rc::new(Cell::new(0)),
        }
    }

    pub fn live_chunks(&self) -> isize {
        self.live_chunks.get()
    }

    pub fn live_bytes(&self) -> isize {
        self.live_bytes.get()
    }
}

// SAFETY: forwards to Global; counters are interior-mutable bookkeeping only.
unsafe impl Allocator for TrackingAllocator {
    #[expect(clippy::cast_possible_wrap, reason = "test allocator: chunk sizes fit in isize")]
    fn allocate(&self, layout: Layout) -> Result<NonNull<[u8]>, AllocError> {
        let p = Global.allocate(layout)?;
        self.live_chunks.set(self.live_chunks.get() + 1);
        self.live_bytes.set(self.live_bytes.get() + layout.size() as isize);
        Ok(p)
    }

    #[expect(clippy::cast_possible_wrap, reason = "test allocator: chunk sizes fit in isize")]
    unsafe fn deallocate(&self, ptr: NonNull<u8>, layout: Layout) {
        // SAFETY: forwarded — caller's contract.
        unsafe { Global.deallocate(ptr, layout) };
        self.live_chunks.set(self.live_chunks.get() - 1);
        self.live_bytes.set(self.live_bytes.get() - layout.size() as isize);
    }
}
/// Send + Sync variant of [`TrackingAllocator`] for tests that need
/// to allocate `Arc` (whose constructor requires `A: Send + Sync`).
#[derive(Clone)]
pub struct SendTrackingAllocator {
    live_chunks: std::sync::Arc<core::sync::atomic::AtomicIsize>,
    live_bytes: std::sync::Arc<core::sync::atomic::AtomicIsize>,
}

impl SendTrackingAllocator {
    pub fn new() -> Self {
        Self {
            live_chunks: std::sync::Arc::new(core::sync::atomic::AtomicIsize::new(0)),
            live_bytes: std::sync::Arc::new(core::sync::atomic::AtomicIsize::new(0)),
        }
    }

    pub fn live_chunks(&self) -> isize {
        self.live_chunks.load(core::sync::atomic::Ordering::Relaxed)
    }

    pub fn live_bytes(&self) -> isize {
        self.live_bytes.load(core::sync::atomic::Ordering::Relaxed)
    }
}

// SAFETY: forwards to Global; counters are atomic bookkeeping only.
unsafe impl Allocator for SendTrackingAllocator {
    #[expect(clippy::cast_possible_wrap, reason = "test allocator: chunk sizes fit in isize")]
    fn allocate(&self, layout: Layout) -> Result<NonNull<[u8]>, AllocError> {
        let p = Global.allocate(layout)?;
        self.live_chunks.fetch_add(1, core::sync::atomic::Ordering::Relaxed);
        self.live_bytes
            .fetch_add(layout.size() as isize, core::sync::atomic::Ordering::Relaxed);
        Ok(p)
    }

    #[expect(clippy::cast_possible_wrap, reason = "test allocator: chunk sizes fit in isize")]
    unsafe fn deallocate(&self, ptr: NonNull<u8>, layout: Layout) {
        // SAFETY: forwarded — caller's contract.
        unsafe { Global.deallocate(ptr, layout) };
        self.live_chunks.fetch_sub(1, core::sync::atomic::Ordering::Relaxed);
        self.live_bytes
            .fetch_sub(layout.size() as isize, core::sync::atomic::Ordering::Relaxed);
    }
}

/// Fails after consuming a budget of forwarded allocation attempts.
///
/// The budget includes attempts that the global allocator rejects. Use
/// [`SyncFailingAllocator`] when the fixture must count only successful
/// forwarded allocations.
#[derive(Clone)]
pub struct SendFailingAllocator {
    remaining: std::sync::Arc<core::sync::atomic::AtomicUsize>,
}

impl SendFailingAllocator {
    pub fn new(allow_n_allocs: usize) -> Self {
        Self {
            remaining: std::sync::Arc::new(core::sync::atomic::AtomicUsize::new(allow_n_allocs)),
        }
    }
}

// SAFETY: forwards to Global on success; fails atomically on exhaustion.
unsafe impl Allocator for SendFailingAllocator {
    fn allocate(&self, layout: Layout) -> Result<NonNull<[u8]>, AllocError> {
        use core::sync::atomic::Ordering;
        loop {
            let r = self.remaining.load(Ordering::Relaxed);
            if r == 0 {
                return Err(AllocError);
            }
            if self
                .remaining
                .compare_exchange(r, r - 1, Ordering::Relaxed, Ordering::Relaxed)
                .is_ok()
            {
                return Global.allocate(layout);
            }
        }
    }

    unsafe fn deallocate(&self, ptr: NonNull<u8>, layout: Layout) {
        // SAFETY: forwarded — caller's contract.
        unsafe { Global.deallocate(ptr, layout) };
    }
}

/// Thread-safe allocator that consumes its budget only for successful allocations.
///
/// Unlike [`SendFailingAllocator`], this fixture restores a budget entry when
/// the global allocator rejects a forwarded request. Its atomic counter makes
/// the fixture suitable for `Arc` and cross-thread tests.
#[derive(Clone)]
pub struct SyncFailingAllocator {
    remaining: std::sync::Arc<core::sync::atomic::AtomicUsize>,
}

impl SyncFailingAllocator {
    pub fn new(allow_n_allocs: usize) -> Self {
        Self {
            remaining: std::sync::Arc::new(core::sync::atomic::AtomicUsize::new(allow_n_allocs)),
        }
    }
}

// SAFETY: forwards to Global on success; fails atomically on exhaustion.
unsafe impl Allocator for SyncFailingAllocator {
    fn allocate(&self, layout: Layout) -> Result<NonNull<[u8]>, AllocError> {
        use core::sync::atomic::Ordering;
        let mut cur = self.remaining.load(Ordering::Relaxed);
        loop {
            if cur == 0 {
                return Err(AllocError);
            }
            match self
                .remaining
                .compare_exchange_weak(cur, cur - 1, Ordering::Relaxed, Ordering::Relaxed)
            {
                Ok(_) => break,
                Err(actual) => cur = actual,
            }
        }
        // Only a *successful* `Global.allocate` counts against the budget; if
        // the global allocator itself fails, give the claimed slot back so the
        // "fails after the first `n` successes" contract stays accurate.
        match Global.allocate(layout) {
            Ok(p) => Ok(p),
            Err(e) => {
                self.remaining.fetch_add(1, Ordering::Relaxed);
                Err(e)
            }
        }
    }

    unsafe fn deallocate(&self, ptr: NonNull<u8>, layout: Layout) {
        // SAFETY: forwarded per Allocator contract.
        unsafe { Global.deallocate(ptr, layout) };
    }
}
