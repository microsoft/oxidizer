// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Contract tests for the single-threaded pool API.

use std::alloc::Layout;
use std::cell::{Cell, RefCell};
use std::marker::PhantomPinned;
use std::ops::DerefMut;
use std::panic::catch_unwind;
use std::pin::Pin;
use std::ptr::NonNull;
use std::rc::{Rc as StdRc, Weak as StdWeak};

use allocator_api2::alloc::{AllocError, Allocator, Global};
use plurality::{LocalAlloc, LocalBox, LocalMultiPool, LocalMultiPoolBuilder, LocalPool, LocalPoolBuilder, LocalRc, coerce};
use static_assertions::{assert_impl_all, assert_not_impl_any};

assert_not_impl_any!(LocalPool<u32>: Send, Sync);
assert_not_impl_any!(LocalMultiPool: Send, Sync);
assert_not_impl_any!(LocalPoolBuilder<u32>: Send, Sync);
assert_not_impl_any!(LocalMultiPoolBuilder: Send, Sync);
assert_not_impl_any!(LocalBox<u32>: Send, Sync);
assert_not_impl_any!(LocalRc<u32>: Send, Sync);
assert_not_impl_any!(LocalAlloc<'static, u32>: Send, Sync);
assert_impl_all!(LocalBox<PhantomPinned>: Unpin);
assert_impl_all!(LocalRc<PhantomPinned>: Unpin);
assert_impl_all!(LocalAlloc<'static, PhantomPinned>: Unpin);
assert_not_impl_any!(LocalBox<PhantomPinned>: DerefMut);

#[derive(Clone, Default)]
struct LocalAllocator {
    allocations: StdRc<Cell<usize>>,
    deallocations: StdRc<RefCell<Vec<Layout>>>,
}

// SAFETY: both methods preserve the layout and allocation provenance supplied by Global.
unsafe impl Allocator for LocalAllocator {
    fn allocate(&self, layout: Layout) -> Result<NonNull<[u8]>, AllocError> {
        let allocation = Global.allocate(layout)?;
        self.allocations.set(self.allocations.get() + 1);
        Ok(allocation)
    }

    unsafe fn deallocate(&self, ptr: NonNull<u8>, layout: Layout) {
        self.deallocations.borrow_mut().push(layout);
        // SAFETY: `ptr` and `layout` came from Global.allocate above.
        unsafe { Global.deallocate(ptr, layout) };
    }
}

#[test]
fn detached_handles_outlive_the_pool() {
    let pool = LocalPool::<u32>::builder().chunk_size(2).build();
    let unique = pool.alloc_box(11);
    let shared = pool.alloc_rc(13);
    drop(pool);
    assert_eq!(*unique, 11);
    assert_eq!(*shared, 13);
    drop((unique, shared));
}

#[test]
fn local_box_pinning_preserves_the_address_and_allows_pinned_initialization() {
    let pool = LocalPool::<PinnedValue>::new();
    let pinned = pool.alloc_box(PinnedValue {
        value: 11,
        _pin: PhantomPinned,
    });
    let address = LocalBox::as_ptr(&pinned).addr();
    let pinned = LocalBox::into_pin(pinned);
    assert_eq!(std::ptr::from_ref(pinned.as_ref().get_ref()).addr(), address);
    assert_eq!(pinned.value, 11);

    let pool = LocalPool::<u32>::new();
    let mut uninit = pool.alloc_uninit_box();
    uninit.write(17);
    // SAFETY: `uninit` was initialized immediately above.
    let initialized = unsafe { LocalBox::assume_init_pin(Pin::from(uninit)) };
    assert_eq!(*initialized, 17);
}

#[derive(Debug)]
struct PinnedValue {
    value: u32,
    _pin: PhantomPinned,
}

trait NumberValue {
    fn value(&self) -> u32;
}

impl NumberValue for u32 {
    fn value(&self) -> u32 {
        *self
    }
}

#[repr(align(256))]
struct Aligned(u64);

#[test]
fn unsize_raw_round_trip_and_rc_operations_work() {
    let pool = LocalPool::<u32>::new();
    let erased = LocalBox::unsize(pool.alloc_box(7), coerce!(dyn NumberValue));
    assert_eq!(erased.value(), 7);
    let raw = LocalBox::into_raw(erased);
    // SAFETY: `raw` came from the immediately preceding `into_raw` call.
    let erased: LocalBox<dyn NumberValue> = unsafe { LocalBox::from_raw(raw) };
    assert_eq!(erased.value(), 7);

    let mut shared = pool.alloc_rc(19);
    let clone = shared.clone();
    assert!(LocalRc::ptr_eq(&shared, &clone));
    assert!(LocalRc::get_mut(&mut shared).is_none());
    drop(clone);
    *LocalRc::get_mut(&mut shared).unwrap() = 23;
    assert_eq!(*shared, 23);
}

#[test]
fn pinned_unsize_preserves_an_ordinary_local_rc_clone() {
    let pool = LocalPool::<u32>::new();
    let shared = pool.alloc_rc(17);
    let ordinary = shared.clone();
    let pinned = Pin::new(shared);
    let erased: Pin<LocalRc<dyn NumberValue>> = LocalRc::unsize_pin(pinned, coerce!(dyn NumberValue));

    assert_eq!(*ordinary, 17);
    assert_eq!(erased.value(), 17);
}

#[test]
fn pinned_local_rc_unsizing_preserves_the_payload_address() {
    let pool = LocalPool::<PinnedValue>::new();
    let pinned = pool.alloc_rc_pin(PinnedValue {
        value: 29,
        _pin: PhantomPinned,
    });
    let address = std::ptr::from_ref(pinned.as_ref().get_ref()).addr();
    assert_eq!(pinned.value, 29);

    let erased: Pin<LocalRc<dyn core::fmt::Debug>> = LocalRc::unsize_pin(pinned, coerce!(dyn core::fmt::Debug));
    assert_eq!(std::ptr::from_ref(erased.as_ref().get_ref()).addr(), address);
}

#[test]
fn borrowed_handles_are_excluded_from_occupancy() {
    let pool = LocalPool::<u32>::builder().chunk_size(2).max_chunks(1).build();
    assert!(pool.is_empty());
    let borrowed = pool.alloc(1);
    assert_eq!(pool.len(), 0);
    assert_eq!(pool.available(), 2);
    let borrowed2 = pool.try_alloc(2).unwrap();
    pool.try_alloc_box(3).unwrap_err();
    drop((borrowed, borrowed2));
    drop(pool.try_alloc_box(3).unwrap());
}

#[test]
fn cloning_local_rc_does_not_create_an_allocation() {
    let pool = LocalPool::<u32>::new();
    let shared = pool.alloc_rc(1);
    assert_eq!(pool.len(), 1);

    let clone = shared.clone();
    assert_eq!(pool.len(), 1);
    assert_eq!(pool.available(), pool.capacity() - 1);
    drop((shared, clone));
    assert!(pool.is_empty());
}

#[test]
fn multi_pool_supports_every_local_handle_family() {
    let pool = LocalMultiPool::builder().chunk_size(2).max_layouts(2).build();
    let unique = pool.alloc_box(3_u32);
    let shared = pool.alloc_rc(5_u64);
    let borrowed = pool.alloc(7_u32);
    assert_eq!(pool.layouts(), 2);
    assert_eq!(pool.len(), 2);
    assert_eq!((*unique, *shared, *borrowed), (3, 5, 7));
    let error = pool.try_alloc_box([0_u8; 3]).unwrap_err();
    assert!(error.is_capacity_exhausted());
}

#[test]
fn local_multi_pool_reports_per_layout_capacity_contracts() {
    let pool = LocalMultiPool::builder().chunk_size(2).max_chunks(2).build();

    assert_eq!(pool.max_capacity_of::<u32>(), 4);
    assert_eq!(pool.available_of::<u32>(), 0);
    let borrowed = pool.alloc(1_u32);
    assert_eq!(pool.available_of::<u32>(), 2);
    let detached = pool.alloc_box(2_u32);
    assert_eq!(pool.available_of::<u32>(), 1);
    drop((borrowed, detached));
}

#[test]
fn non_send_allocator_and_alignment_work() {
    let allocator = LocalAllocator::default();
    let pool = LocalPool::<Aligned>::builder().allocator(allocator.clone()).build();
    let value = pool.alloc_box(Aligned(42));
    assert_eq!(value.0, 42);
    assert_eq!((std::ptr::from_ref::<Aligned>(&value).addr()) % 256, 0);
    drop(pool);
    assert_eq!(allocator.deallocations.borrow().len(), 0);
    drop(value);
    assert_eq!(allocator.deallocations.borrow().len(), 1);

    let multi = LocalMultiPool::builder().allocator(allocator).build();
    assert_eq!(*multi.alloc_box(9_u8), 9);
}

struct LocalReentryState {
    pool: RefCell<StdWeak<LocalPool<u64, LocalReentrantAllocator>>>,
    active: Cell<bool>,
    reentry: Cell<usize>,
    nested: RefCell<Option<LocalBox<u64, LocalReentrantAllocator>>>,
}

struct LocalReentrantAllocator(StdRc<LocalReentryState>);

// SAFETY: allocation and deallocation use Global with unchanged layouts and pointers.
unsafe impl Allocator for LocalReentrantAllocator {
    fn allocate(&self, layout: Layout) -> Result<NonNull<[u8]>, AllocError> {
        let allocation = Global.allocate(layout)?;
        if !self.0.active.replace(true) {
            self.0.reentry.set(self.0.reentry.get() + 1);
            if let Some(pool) = self.0.pool.borrow().upgrade() {
                *self.0.nested.borrow_mut() = Some(pool.alloc_box(u64::MAX));
            }
            self.0.active.set(false);
        }
        Ok(allocation)
    }

    unsafe fn deallocate(&self, ptr: NonNull<u8>, layout: Layout) {
        // SAFETY: the pointer and layout came from Global.allocate.
        unsafe { Global.deallocate(ptr, layout) };
    }
}

#[test]
fn allocator_reentry_publishes_a_distinct_nested_chunk() {
    let state = StdRc::new(LocalReentryState {
        pool: RefCell::new(StdWeak::new()),
        active: Cell::new(false),
        reentry: Cell::new(0),
        nested: RefCell::new(None),
    });
    let pool = StdRc::new(
        LocalPool::<u64>::builder()
            .chunk_size(1)
            .allocator(LocalReentrantAllocator(StdRc::clone(&state)))
            .build(),
    );
    *state.pool.borrow_mut() = StdRc::downgrade(&pool);

    let outer = pool.alloc_box(1);
    let nested = state.nested.borrow_mut().take().unwrap();
    assert_eq!(state.reentry.get(), 1);
    assert_eq!(pool.chunks_allocated(), 2);
    assert_ne!(LocalBox::as_ptr(&outer), LocalBox::as_ptr(&nested));
    assert_eq!((*outer, *nested), (1, u64::MAX));
}

struct PanicValue;

impl Drop for PanicValue {
    #[expect(clippy::panic, reason = "this test type deliberately panics to verify slot reclamation")]
    fn drop(&mut self) {
        panic!("expected drop panic");
    }
}

#[test]
fn constructor_panics_reclaim_slots() {
    let pool = LocalPool::<u32>::builder().chunk_size(1).max_chunks(1).build();
    catch_unwind(|| pool.try_alloc_box_with(|| -> u32 { panic!("constructor") })).unwrap_err();
    assert_eq!(*pool.alloc_box(1), 1);
}

#[test]
fn destructor_panics_reclaim_slots() {
    let pool = LocalPool::<PanicValue>::builder().chunk_size(1).max_chunks(1).build();
    let panic_value = pool.alloc_box(PanicValue);
    catch_unwind(std::panic::AssertUnwindSafe(|| drop(panic_value))).unwrap_err();
    let panic_value = pool.try_alloc_box_with(|| PanicValue).unwrap();
    catch_unwind(std::panic::AssertUnwindSafe(|| drop(panic_value))).unwrap_err();
}

struct PanickingLocalAlloc {
    panic: StdRc<Cell<bool>>,
    drops: StdRc<Cell<usize>>,
}

impl Drop for PanickingLocalAlloc {
    fn drop(&mut self) {
        self.drops.set(self.drops.get() + 1);
        assert!(!self.panic.replace(false), "expected borrowed-handle drop panic");
    }
}

#[test]
fn panicking_local_alloc_reclaims_the_slot_without_changing_pool_refs() {
    let allocator = LocalAllocator::default();
    let panic = StdRc::new(Cell::new(true));
    let drops = StdRc::new(Cell::new(0));
    let pool = LocalPool::builder()
        .chunk_size(1)
        .max_chunks(1)
        .allocator(allocator.clone())
        .build();
    let borrowed = pool.alloc(PanickingLocalAlloc {
        panic: StdRc::clone(&panic),
        drops: StdRc::clone(&drops),
    });

    catch_unwind(std::panic::AssertUnwindSafe(|| drop(borrowed))).unwrap_err();
    assert_eq!(drops.get(), 1);
    assert_eq!(pool.len(), 0);
    assert_eq!(pool.available(), 1);
    assert!(allocator.deallocations.borrow().is_empty());

    drop(pool.alloc(PanickingLocalAlloc {
        panic,
        drops: StdRc::clone(&drops),
    }));
    assert_eq!(drops.get(), 2);
    assert_eq!(pool.len(), 0);
    drop(pool);
    assert_eq!(allocator.deallocations.borrow().len(), 1);
}

struct LocalDropReentryState {
    pool: RefCell<StdWeak<LocalPool<LocalDropReentry>>>,
    active: Cell<bool>,
    reentries: Cell<usize>,
}

struct LocalDropReentry(StdRc<LocalDropReentryState>);

impl Drop for LocalDropReentry {
    fn drop(&mut self) {
        if !self.0.active.replace(true) {
            self.0.reentries.set(self.0.reentries.get() + 1);
            if let Some(pool) = self.0.pool.borrow().upgrade() {
                drop(pool.alloc_box(Self(StdRc::clone(&self.0))));
            }
            self.0.active.set(false);
        }
    }
}

#[test]
fn local_value_drop_can_reenter_its_pool() {
    let state = StdRc::new(LocalDropReentryState {
        pool: RefCell::new(StdWeak::new()),
        active: Cell::new(false),
        reentries: Cell::new(0),
    });
    let pool = StdRc::new(LocalPool::builder().chunk_size(2).max_chunks(1).build());
    *state.pool.borrow_mut() = StdRc::downgrade(&pool);

    drop(pool.alloc_box(LocalDropReentry(StdRc::clone(&state))));
    assert_eq!(state.reentries.get(), 1);
    assert_eq!(pool.len(), 0);
}

struct DropCounted(StdRc<Cell<usize>>);

impl Drop for DropCounted {
    fn drop(&mut self) {
        self.0.set(self.0.get() + 1);
    }
}

#[test]
fn maybe_uninit_rc_and_alloc_assume_init() {
    let pool = LocalPool::<u32>::builder().chunk_size(4).build();
    let mut shared = pool.alloc_uninit_rc();
    LocalRc::get_mut(&mut shared).unwrap().write(5);
    // SAFETY: the only handle initialized the value above.
    let shared = unsafe { shared.assume_init() };
    assert_eq!(*shared, 5);

    let mut borrowed = pool.alloc_uninit();
    borrowed.write(7);
    // SAFETY: the borrowed handle initialized the value above.
    let borrowed = unsafe { borrowed.assume_init() };
    assert_eq!(*borrowed, 7);
}

#[test]
fn local_rc_assume_init_runs_the_value_destructor_once() {
    let drops = StdRc::new(Cell::new(0));
    let pool = LocalPool::builder().chunk_size(1).max_chunks(1).build();
    let mut uninit = pool.alloc_uninit_rc();
    LocalRc::get_mut(&mut uninit).unwrap().write(DropCounted(StdRc::clone(&drops)));

    // SAFETY: this is the only handle and the value was initialized above.
    let initialized = unsafe { uninit.assume_init() };
    drop(initialized);

    assert_eq!(drops.get(), 1);
    assert!(pool.is_empty());
}

#[derive(Clone, Copy)]
/// Selects whether allocator-clone reentry uses the outer request's layout or
/// a different layout that consumes the router's remaining allowance.
enum CloneReentryLayout {
    /// Reenters with `u8`, matching the outer allocation.
    Same,
    /// Reenters with `u64`, consuming the only additional allowed layout.
    Different,
}

struct MultiCloneReentryState {
    pool: RefCell<StdWeak<LocalMultiPool<MultiCloneReentryAllocator>>>,
    layout: CloneReentryLayout,
    active: Cell<bool>,
    reentries: Cell<usize>,
}

/// Drives reentry when the local multi-pool clones its configured allocator.
///
/// The active flag prevents the nested allocation's allocator clone from
/// recursively reentering the same scenario.
struct MultiCloneReentryAllocator(StdRc<MultiCloneReentryState>);

impl Clone for MultiCloneReentryAllocator {
    fn clone(&self) -> Self {
        if !self.0.active.replace(true) {
            self.0.reentries.set(self.0.reentries.get() + 1);
            let pool = self.0.pool.borrow().upgrade();
            if let Some(pool) = pool {
                match self.0.layout {
                    CloneReentryLayout::Same => drop(pool.alloc_box(17_u8)),
                    CloneReentryLayout::Different => drop(pool.alloc_box(17_u64)),
                }
            }
            self.0.active.set(false);
        }
        Self(StdRc::clone(&self.0))
    }
}

// SAFETY: allocation and deallocation delegate to Global with unchanged
// allocation pointers and layouts.
unsafe impl Allocator for MultiCloneReentryAllocator {
    fn allocate(&self, layout: Layout) -> Result<NonNull<[u8]>, AllocError> {
        Global.allocate(layout)
    }

    unsafe fn deallocate(&self, ptr: NonNull<u8>, layout: Layout) {
        // SAFETY: the caller supplies the pointer and layout from Global.
        unsafe { Global.deallocate(ptr, layout) };
    }
}

fn clone_reentry_pool(layout: CloneReentryLayout) -> (StdRc<LocalMultiPool<MultiCloneReentryAllocator>>, StdRc<MultiCloneReentryState>) {
    let state = StdRc::new(MultiCloneReentryState {
        pool: RefCell::new(StdWeak::new()),
        layout,
        active: Cell::new(false),
        reentries: Cell::new(0),
    });
    let pool = StdRc::new(
        LocalMultiPool::builder()
            .max_layouts(1)
            .allocator(MultiCloneReentryAllocator(StdRc::clone(&state)))
            .build(),
    );
    *state.pool.borrow_mut() = StdRc::downgrade(&pool);
    (pool, state)
}

#[test]
fn allocator_clone_can_reenter_the_same_local_multi_pool_layout() {
    let (pool, state) = clone_reentry_pool(CloneReentryLayout::Same);

    let outer = pool.alloc_box(23_u8);
    assert_eq!(*outer, 23);
    assert_eq!(state.reentries.get(), 1);
    assert_eq!(pool.layouts(), 1);
    assert_eq!(pool.len(), 1);
}

#[test]
fn allocator_clone_reentry_consumes_final_local_multi_pool_layout() {
    let (pool, state) = clone_reentry_pool(CloneReentryLayout::Different);

    let error = pool.try_alloc_box(23_u8).unwrap_err();
    assert!(error.is_capacity_exhausted());
    assert_eq!(state.reentries.get(), 1);
    assert_eq!(pool.layouts(), 1);
    assert_eq!(pool.len(), 0);
    assert_eq!(*pool.alloc_box(29_u64), 29);
}

#[test]
fn zst_and_budget_exhaustion_work() {
    let pool = LocalPool::<()>::builder().chunk_size(1).max_chunks(1).build();
    let held = pool.alloc_box(());
    let error = pool.try_alloc_box(()).unwrap_err();
    assert!(error.is_capacity_exhausted());
    drop(held);
    drop(pool.alloc_box(()));
}

#[cfg(feature = "stats")]
#[test]
fn local_stats_count_chunks_and_bytes_only() {
    let pool = LocalPool::<u32>::builder().chunk_size(2).build();
    let held = pool.alloc(1);
    assert_eq!(pool.len(), 0);
    assert_eq!(pool.available(), 2);
    assert_eq!(pool.stats().total_chunks_allocated, 1);
    assert!(pool.stats().total_bytes_allocated > 0);
    drop(held);
}
