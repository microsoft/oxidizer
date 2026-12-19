// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Contract tests for the single-threaded pool API.

use std::alloc::Layout;
use std::borrow::{Borrow as StdBorrow, BorrowMut as StdBorrowMut};
use std::cell::{Cell, RefCell};
use std::cmp::Ordering;
use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::marker::PhantomPinned;
use std::ops::DerefMut;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::pin::Pin;
use std::ptr::NonNull;
use std::rc::{Rc as StdRc, Weak as StdWeak};

use allocator_api2::alloc::{AllocError, Allocator, Global};
use plurality::{Coercion, LocalAlloc, LocalBox, LocalMultiPool, LocalMultiPoolBuilder, LocalPool, LocalPoolBuilder, LocalRc, coerce};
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

#[derive(Clone, Copy)]
struct RejectingAllocator;

// SAFETY: allocation always fails, so this allocator never hands out a pointer
// or receives a pointer for deallocation.
unsafe impl Allocator for RejectingAllocator {
    fn allocate(&self, _layout: Layout) -> Result<NonNull<[u8]>, AllocError> {
        Err(AllocError)
    }

    unsafe fn deallocate(&self, _ptr: NonNull<u8>, _layout: Layout) {
        unreachable!("RejectingAllocator never returns an allocation")
    }
}

// SAFETY: both methods preserve the layout and allocation provenance supplied by Global.
unsafe impl Allocator for LocalAllocator {
    fn allocate(&self, layout: Layout) -> Result<NonNull<[u8]>, AllocError> {
        let allocation = Global.allocate(layout)?;
        self.allocations.set(self.allocations.get() + 1);
        Ok(allocation)
    }

    unsafe fn deallocate(&self, ptr: NonNull<u8>, layout: Layout) {
        self.deallocations.as_ref().borrow_mut().push(layout);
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

impl NumberValue for () {
    fn value(&self) -> u32 {
        0
    }
}

#[repr(align(64))]
#[derive(Clone, Debug, PartialEq, Eq)]
struct OverAligned(u64);

impl NumberValue for OverAligned {
    fn value(&self) -> u32 {
        u32::try_from(self.0).expect("test value fits in u32")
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
fn local_rc_unsize_preserves_ownership_until_the_unsized_handle_drops() {
    let drops = StdRc::new(Cell::new(0));
    let pool = LocalPool::new();
    let shared = pool.alloc_rc(DropCounted(StdRc::clone(&drops)));
    let shared = LocalRc::unsize(shared, coerce!(dyn NumberValue));

    assert_eq!(drops.get(), 0);
    assert_eq!(pool.len(), 1);

    drop(shared);
    assert_eq!(drops.get(), 1);
    assert_eq!(pool.len(), 0);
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
fn local_unsizing_handles_zst_aligned_and_slice_shapes() {
    let pool = LocalPool::new();
    let boxed: LocalBox<dyn NumberValue> = LocalBox::unsize(pool.alloc_box(()), coerce!(dyn NumberValue));
    let shared: LocalRc<dyn NumberValue> = LocalRc::unsize(pool.alloc_rc(()), coerce!(dyn NumberValue));
    assert_eq!((boxed.value(), shared.value()), (0, 0));
    drop((boxed, shared));
    assert!(pool.is_empty());

    let pool = LocalPool::new();
    let boxed: LocalBox<dyn NumberValue> = LocalBox::unsize(pool.alloc_box(OverAligned(7)), coerce!(dyn NumberValue));
    let shared: LocalRc<dyn NumberValue> = LocalRc::unsize(pool.alloc_rc(OverAligned(11)), coerce!(dyn NumberValue));
    assert_eq!((boxed.value(), shared.value()), (7, 11));
    assert_eq!(core::ptr::from_ref::<dyn NumberValue>(&*boxed).addr() % 64, 0);
    assert_eq!(core::ptr::from_ref::<dyn NumberValue>(&*shared).addr() % 64, 0);
    drop((boxed, shared));
    assert!(pool.is_empty());

    let pool = LocalPool::new();
    let boxed: LocalBox<[u32]> = LocalBox::unsize(pool.alloc_box([1, 2, 3, 4]), Coercion::to_slice());
    assert_eq!(&*boxed, &[1, 2, 3, 4]);
    let boxed = LocalBox::into_raw(boxed);
    // SAFETY: `boxed` came from `LocalBox::into_raw` immediately above.
    let boxed: LocalBox<[u32]> = unsafe { LocalBox::from_raw(boxed) };
    assert_eq!(&*boxed, &[1, 2, 3, 4]);
    let shared: LocalRc<[u32]> = LocalRc::unsize(pool.alloc_rc([5, 6, 7, 8]), Coercion::to_slice());
    assert_eq!(&*shared, &[5, 6, 7, 8]);
    drop((boxed, shared));
    assert!(pool.is_empty());
}

#[test]
fn panicking_local_coercions_drop_values_and_reclaim_slots() {
    fn coercion() -> Coercion<DropCounted, dyn NumberValue, impl FnOnce(*const DropCounted) -> *const dyn NumberValue> {
        // SAFETY: this token deliberately panics before returning a pointer.
        unsafe { Coercion::new(|_| -> *const dyn NumberValue { panic!("local coercion panic") }) }
    }

    let box_drops = StdRc::new(Cell::new(0));
    let pool = LocalPool::builder().chunk_size(1).max_chunks(1).build();
    catch_unwind(AssertUnwindSafe(|| {
        _ = LocalBox::unsize(pool.alloc_box(DropCounted(StdRc::clone(&box_drops))), coercion());
    }))
    .unwrap_err();
    assert_eq!(box_drops.get(), 1);
    assert_eq!(pool.len(), 0);
    drop(pool.try_alloc_box(DropCounted(StdRc::clone(&box_drops))).unwrap());
    assert_eq!(box_drops.get(), 2);

    let rc_drops = StdRc::new(Cell::new(0));
    let pool = LocalPool::builder().chunk_size(1).max_chunks(1).build();
    catch_unwind(AssertUnwindSafe(|| {
        _ = LocalRc::unsize(pool.alloc_rc(DropCounted(StdRc::clone(&rc_drops))), coercion());
    }))
    .unwrap_err();
    assert_eq!(rc_drops.get(), 1);
    assert_eq!(pool.len(), 0);
    drop(pool.try_alloc_rc(DropCounted(StdRc::clone(&rc_drops))).unwrap());
    assert_eq!(rc_drops.get(), 2);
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
    assert!(pool.try_alloc_box([0_u8; 3]).unwrap_err().is_capacity_exhausted());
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
fn local_multi_pool_alloc_covers_layout_spread_and_reclaims_slots() {
    fn check<T: Clone + PartialEq + core::fmt::Debug>(pool: &LocalMultiPool, value: &T) {
        let borrowed = pool.alloc(value.clone());
        assert_eq!(&*borrowed, value);
        let pointer = core::ptr::from_ref(&*borrowed);
        assert!(pointer.is_aligned());
        drop(borrowed);

        let reclaimed = pool.alloc(value.clone());
        assert_eq!(&*reclaimed, value);
        assert_eq!(core::ptr::from_ref(&*reclaimed), pointer);
        drop(reclaimed);
        assert_eq!(pool.available_of::<T>(), pool.capacity_of::<T>());
        assert_eq!(pool.len_of::<T>(), 0);
    }

    let pool = LocalMultiPool::new();
    check(&pool, &1_u8);
    check(&pool, &[2_u8, 3, 5]);
    check(&pool, &7_u64);
    check(&pool, &OverAligned(11));
    check(&pool, &());
    assert!(pool.is_empty());
}

#[test]
fn borrowed_allocator_supports_local_non_pinning_allocations() {
    let allocator = Global;
    let pool = LocalPool::<u32>::builder().allocator(&allocator).build();
    assert_eq!(*pool.alloc_box(1), 1);
    assert_eq!(*pool.alloc_rc(2), 2);
    assert_eq!(*pool.alloc(3), 3);

    let pool = LocalMultiPool::builder().allocator(&allocator).build();
    assert_eq!(*pool.alloc_box(4_u32), 4);
    assert_eq!(*pool.alloc_rc(5_u32), 5);
    assert_eq!(*pool.alloc(6_u32), 6);
}

#[test]
fn non_send_allocator_and_alignment_work() {
    let allocator = LocalAllocator::default();
    let pool = LocalPool::<Aligned>::builder().allocator(allocator.clone()).build();
    let value = pool.alloc_box(Aligned(42));
    assert_eq!(value.0, 42);
    assert_eq!((std::ptr::from_ref::<Aligned>(&value).addr()) % 256, 0);
    drop(pool);
    assert_eq!(allocator.deallocations.as_ref().borrow().len(), 0);
    drop(value);
    assert_eq!(allocator.deallocations.as_ref().borrow().len(), 1);

    let multi = LocalMultiPool::builder().allocator(allocator).build();
    assert_eq!(*multi.alloc_box(9_u8), 9);
}

#[test]
fn rejecting_allocator_reports_allocator_failures_for_local_pools() {
    let pool = LocalPool::<u32>::builder().allocator(RejectingAllocator).build();
    let error = pool.try_alloc_box(1).unwrap_err();
    assert!(error.is_allocator_failure());
    assert!(!error.is_capacity_exhausted());

    let pool = LocalMultiPool::builder().allocator(RejectingAllocator).build();
    let error = pool.try_alloc_box(2_u32).unwrap_err();
    assert!(error.is_allocator_failure());
    assert!(!error.is_capacity_exhausted());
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
fn each_local_constructor_reclaims_its_slot_after_panicking() {
    let pool = LocalPool::<u32>::builder().chunk_size(1).max_chunks(1).build();
    catch_unwind(|| pool.try_alloc_with(|| -> u32 { panic!("local alloc constructor") })).unwrap_err();
    assert_eq!(*pool.try_alloc(1).unwrap(), 1);

    let pool = LocalPool::<u32>::builder().chunk_size(1).max_chunks(1).build();
    catch_unwind(|| pool.try_alloc_rc_with(|| -> u32 { panic!("local rc constructor") })).unwrap_err();
    assert_eq!(*pool.try_alloc_rc(2).unwrap(), 2);

    let pool = LocalMultiPool::builder().chunk_size(1).max_chunks(1).build();
    catch_unwind(|| pool.try_alloc_box_with(|| -> u32 { panic!("multi box constructor") })).unwrap_err();
    assert_eq!(*pool.try_alloc_box(3).unwrap(), 3);

    let pool = LocalMultiPool::builder().chunk_size(1).max_chunks(1).build();
    catch_unwind(|| pool.try_alloc_rc_with(|| -> u32 { panic!("multi rc constructor") })).unwrap_err();
    assert_eq!(*pool.try_alloc_rc(4).unwrap(), 4);

    let pool = LocalMultiPool::builder().chunk_size(1).max_chunks(1).build();
    catch_unwind(|| pool.try_alloc_with(|| -> u32 { panic!("multi alloc constructor") })).unwrap_err();
    assert_eq!(*pool.try_alloc(5).unwrap(), 5);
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
    assert!(allocator.deallocations.as_ref().borrow().is_empty());

    drop(pool.alloc(PanickingLocalAlloc {
        panic,
        drops: StdRc::clone(&drops),
    }));
    assert_eq!(drops.get(), 2);
    assert_eq!(pool.len(), 0);
    drop(pool);
    assert_eq!(allocator.deallocations.as_ref().borrow().len(), 1);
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

impl NumberValue for DropCounted {
    fn value(&self) -> u32 {
        0
    }
}

impl Drop for DropCounted {
    fn drop(&mut self) {
        self.0.set(self.0.get() + 1);
    }
}

/// Records whether code drops a value without owning the counter allocation.
struct BorrowedDropProbe<'a>(&'a Cell<usize>);

impl Drop for BorrowedDropProbe<'_> {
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
fn local_alloc_assume_init_keeps_its_slot_exclusive() {
    let pool = LocalPool::<u64>::new();
    let mut a = pool.alloc_uninit();
    a.write(42_u64);
    // SAFETY: `a` was initialized immediately above.
    let a = unsafe { a.assume_init() };

    let mut b = pool.alloc(99_u64);
    *b = 123_u64;

    assert_eq!(*a, 42_u64);
    assert_eq!(*b, 123_u64);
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

#[test]
fn local_handles_forward_standard_traits_and_mutable_access() {
    let pool = LocalPool::<u32>::builder().chunk_size(8).build();

    let mut unique = pool.alloc_box(11);
    assert_eq!(*unique, 11);
    *unique += 1;
    *AsMut::<u32>::as_mut(&mut unique) += 1;
    *StdBorrowMut::<u32>::borrow_mut(&mut unique) += 1;
    assert_eq!(AsRef::<u32>::as_ref(&unique), &14);
    assert_eq!(StdBorrow::<u32>::borrow(&unique), &14);
    assert_eq!(LocalBox::as_ptr(&unique).addr(), std::ptr::from_ref::<u32>(&unique).addr());
    assert_eq!(format!("{unique:p}"), format!("{:p}", LocalBox::as_ptr(&unique)));
    assert_eq!(format!("{unique}"), "14");
    assert_eq!(format!("{unique:?}"), "14");

    let mut second = pool.alloc_box(15);
    assert!(unique < second);
    assert_eq!(unique.partial_cmp(&second), Some(Ordering::Less));
    assert_eq!(unique.cmp(&second), Ordering::Less);
    assert_ne!(unique, second);
    let mut hasher = DefaultHasher::new();
    unique.hash(&mut hasher);
    assert_eq!(hasher.finish(), {
        let mut expected = DefaultHasher::new();
        14_u32.hash(&mut expected);
        expected.finish()
    });
    // SAFETY: `second` owns the slot and no other reference to its value is active.
    unsafe { *LocalBox::as_mut_ptr(&mut second) += 1 };
    assert_eq!(*second, 16);

    let mut borrowed = pool.alloc(21);
    *borrowed += 1;
    *AsMut::<u32>::as_mut(&mut borrowed) += 1;
    *StdBorrowMut::<u32>::borrow_mut(&mut borrowed) += 1;
    assert_eq!(*borrowed, 24);
    assert_eq!(AsRef::<u32>::as_ref(&borrowed), &24);
    assert_eq!(StdBorrow::<u32>::borrow(&borrowed), &24);
    assert_eq!(format!("{borrowed}"), "24");
    assert_eq!(format!("{borrowed:?}"), "24");
    assert_eq!(format!("{borrowed:p}"), format!("{:p}", core::ptr::from_ref(&*borrowed)));
    assert_eq!(LocalAlloc::as_ptr(&borrowed), std::ptr::from_ref::<u32>(&borrowed));
    // SAFETY: `borrowed` owns the slot and no other reference to its value is active.
    unsafe { *LocalAlloc::as_mut_ptr(&mut borrowed) += 1 };
    assert_eq!(*borrowed, 25);

    let shared = pool.alloc_rc(31);
    let shared_equal = pool.alloc_rc(31);
    assert_eq!(*shared, 31);
    assert_eq!(AsRef::<u32>::as_ref(&shared), &31);
    assert_eq!(StdBorrow::<u32>::borrow(&shared), &31);
    assert_eq!(format!("{shared}"), "31");
    assert_eq!(format!("{shared:?}"), "31");
    assert_eq!(format!("{shared:p}"), format!("{:p}", core::ptr::from_ref(&*shared)));
    assert_eq!(shared, shared_equal);
    assert_eq!(shared.partial_cmp(&shared_equal), Some(Ordering::Equal));
    assert_eq!(shared.cmp(&shared_equal), Ordering::Equal);
    let mut hasher = DefaultHasher::new();
    shared.hash(&mut hasher);
    assert_eq!(hasher.finish(), {
        let mut expected = DefaultHasher::new();
        31_u32.hash(&mut expected);
        expected.finish()
    });
}

#[test]
fn local_rc_exposes_identity_and_unique_access_without_extra_allocations() {
    let pool = LocalPool::<u32>::builder().chunk_size(2).build();
    let mut first = pool.alloc_rc(7);
    let equal = first.clone();
    let second = pool.alloc_rc(7);

    assert!(LocalRc::ptr_eq(&first, &equal));
    assert!(!LocalRc::ptr_eq(&first, &second));
    assert!(LocalRc::get_mut(&mut first).is_none());
    drop(equal);
    *LocalRc::get_mut(&mut first).unwrap() = 9;
    assert_eq!((*first, *second), (9, 7));
    assert_eq!(pool.len(), 2);
}

#[test]
fn local_box_from_pin_and_pinned_exclusive_access_preserve_the_slot() {
    let pool = LocalPool::<u32>::new();
    let original = pool.alloc_box(5);
    let address = LocalBox::as_ptr(&original).addr();
    let pinned: Pin<LocalBox<u32>> = Pin::from(original);
    let address_after = std::ptr::from_ref(&*pinned).addr();
    assert_eq!(address_after, address);
    let mut handle = Pin::into_inner(pinned);
    *LocalBox::as_pin_mut(&mut handle).get_mut() = 7;
    assert_eq!(*handle, 7);
}

#[test]
fn local_uninitialized_handles_transfer_ownership_and_drop_exactly_once() {
    let box_pool = LocalPool::<DropCounted>::builder().chunk_size(2).build();
    let box_drops = StdRc::new(Cell::new(0));
    let mut uninit = box_pool.alloc_uninit_box();
    uninit.write(DropCounted(StdRc::clone(&box_drops)));
    // SAFETY: `uninit` was initialized with `DropCounted` immediately above.
    let initialized = unsafe { uninit.assume_init() };
    assert_eq!(box_drops.get(), 0);
    drop(initialized);
    assert_eq!(box_drops.get(), 1);

    let alloc_drops = StdRc::new(Cell::new(0));
    let mut uninit = box_pool.alloc_uninit();
    uninit.write(DropCounted(StdRc::clone(&alloc_drops)));
    // SAFETY: `uninit` was initialized with `DropCounted` immediately above.
    let initialized = unsafe { uninit.assume_init() };
    assert_eq!(alloc_drops.get(), 0);
    drop(initialized);
    assert_eq!(alloc_drops.get(), 1);

    let unused_drops = Cell::new(0);
    let unused_pool = LocalPool::<BorrowedDropProbe<'_>>::new();
    let mut unused = unused_pool.alloc_uninit_box();
    unused.write(BorrowedDropProbe(&unused_drops));
    drop(unused);
    assert_eq!(unused_drops.get(), 0);
    assert!(unused_pool.is_empty());
    assert!(box_pool.is_empty());
}

#[test]
fn local_raw_box_and_uninitialized_rc_keep_slots_live_until_reclaimed() {
    let pool = LocalPool::<DropCounted>::builder().chunk_size(2).build();
    let drops = StdRc::new(Cell::new(0));
    let raw = LocalBox::into_raw(pool.alloc_box(DropCounted(StdRc::clone(&drops))));
    assert_eq!(drops.get(), 0);
    assert_eq!(pool.len(), 1);
    drop(pool);

    // SAFETY: `raw` came from `LocalBox::into_raw` and is reclaimed exactly once.
    let box_handle: LocalBox<DropCounted> = unsafe { LocalBox::from_raw(raw) };
    drop(box_handle);
    assert_eq!(drops.get(), 1);

    let rc_drops = Cell::new(0);
    let pool = LocalPool::<BorrowedDropProbe<'_>>::new();
    let mut uninit = pool.alloc_uninit_rc();
    LocalRc::get_mut(&mut uninit).unwrap().write(BorrowedDropProbe(&rc_drops));
    drop(uninit);
    assert_eq!(rc_drops.get(), 0);
    assert!(pool.is_empty());
}

#[test]
fn local_pool_construction_introspection_debug_and_growth_work() {
    let fresh = LocalPool::<u32>::new();
    assert_eq!(fresh.max_chunks(), None);
    assert_eq!(fresh.max_capacity(), None);
    assert!(fresh.is_empty());
    let default = LocalPool::<u32>::default();
    assert_eq!(
        format!("{default:?}"),
        format!(
            "{} {{ chunk_size: 32, max_chunks: None, chunks_allocated: 0, len: 0 }}",
            core::any::type_name_of_val(&default)
        )
    );

    let builder = LocalPool::<u32>::builder().chunk_size(3).max_chunks(3);
    assert_eq!(
        format!("{builder:?}"),
        format!(
            "{} {{ chunk_size: 3, max_chunks: Some(3), .. }}",
            core::any::type_name_of_val(&builder)
        )
    );
    let pool = builder.build();
    assert_eq!(pool.chunk_size(), 4);
    assert_eq!(pool.max_chunks(), Some(3));
    assert_eq!(pool.max_capacity(), Some(12));
    assert_eq!(pool.capacity(), 0);
    assert_eq!(pool.available(), 0);

    let held: Vec<_> = (0..9).map(|value| pool.alloc_box(value)).collect();
    assert_eq!(pool.chunks_allocated(), 3);
    assert_eq!(pool.capacity(), 12);
    assert_eq!(pool.len(), 9);
    assert!(!pool.is_empty());
    assert_eq!(pool.available(), 3);
    assert_eq!(held.iter().map(|value| **value).collect::<Vec<_>>(), (0..9).collect::<Vec<_>>());
}

#[test]
fn every_local_pool_allocation_entry_point_writes_and_reads_values() {
    let pool = LocalPool::<u32>::builder().chunk_size(32).build();

    assert_eq!(*pool.alloc_box(1), 1);
    assert_eq!(*pool.alloc_box_with(|| 2), 2);
    assert_eq!(*pool.try_alloc_box(3).unwrap(), 3);
    assert_eq!(*pool.try_alloc_box_with(|| 4).unwrap(), 4);
    assert_eq!(*pool.alloc(5), 5);
    assert_eq!(*pool.alloc_with(|| 6), 6);
    assert_eq!(*pool.try_alloc(7).unwrap(), 7);
    assert_eq!(*pool.try_alloc_with(|| 8).unwrap(), 8);
    assert_eq!(*pool.alloc_rc(9), 9);
    assert_eq!(*pool.alloc_rc_with(|| 10), 10);
    assert_eq!(*pool.try_alloc_rc(11).unwrap(), 11);
    assert_eq!(*pool.try_alloc_rc_with(|| 12).unwrap(), 12);
    assert_eq!(*pool.alloc_rc_pin(13), 13);
    assert_eq!(*pool.alloc_rc_pin_with(|| 14), 14);
    assert_eq!(*pool.try_alloc_rc_pin(15).unwrap(), 15);
    assert_eq!(*pool.try_alloc_rc_pin_with(|| 16).unwrap(), 16);

    let mut unique = pool.alloc_uninit_box();
    unique.write(17);
    // SAFETY: `unique` was initialized immediately above.
    assert_eq!(*unsafe { unique.assume_init() }, 17);
    let mut borrowed = pool.alloc_uninit();
    borrowed.write(18);
    // SAFETY: `borrowed` was initialized immediately above.
    assert_eq!(*unsafe { borrowed.assume_init() }, 18);
    let mut shared = pool.alloc_uninit_rc();
    LocalRc::get_mut(&mut shared).unwrap().write(19);
    // SAFETY: the only `LocalRc` initialized the value immediately above.
    assert_eq!(*unsafe { shared.assume_init() }, 19);
    let mut unique = pool.try_alloc_uninit_box().unwrap();
    unique.write(20);
    // SAFETY: `unique` was initialized immediately above.
    assert_eq!(*unsafe { unique.assume_init() }, 20);
    let mut borrowed = pool.try_alloc_uninit().unwrap();
    borrowed.write(21);
    // SAFETY: `borrowed` was initialized immediately above.
    assert_eq!(*unsafe { borrowed.assume_init() }, 21);
    let mut shared = pool.try_alloc_uninit_rc().unwrap();
    LocalRc::get_mut(&mut shared).unwrap().write(22);
    // SAFETY: the only `LocalRc` initialized the value immediately above.
    assert_eq!(*unsafe { shared.assume_init() }, 22);
}

#[test]
fn every_local_pool_fallible_entry_point_reports_exhaustion() {
    let pool = LocalPool::<u32>::builder().chunk_size(1).max_chunks(1).build();
    let held = pool.alloc_box(0);

    assert!(pool.try_alloc_box(1).unwrap_err().is_capacity_exhausted());
    assert!(
        pool.try_alloc_box_with(|| panic!("constructor must not run on capacity exhaustion"))
            .unwrap_err()
            .is_capacity_exhausted()
    );
    assert!(pool.try_alloc(3).unwrap_err().is_capacity_exhausted());
    assert!(
        pool.try_alloc_with(|| panic!("constructor must not run on capacity exhaustion"))
            .unwrap_err()
            .is_capacity_exhausted()
    );
    assert!(pool.try_alloc_rc(5).unwrap_err().is_capacity_exhausted());
    assert!(
        pool.try_alloc_rc_with(|| panic!("constructor must not run on capacity exhaustion"))
            .unwrap_err()
            .is_capacity_exhausted()
    );
    assert!(pool.try_alloc_rc_pin(7).unwrap_err().is_capacity_exhausted());
    assert!(
        pool.try_alloc_rc_pin_with(|| panic!("constructor must not run on capacity exhaustion"))
            .unwrap_err()
            .is_capacity_exhausted()
    );
    assert!(pool.try_alloc_uninit_box().unwrap_err().is_capacity_exhausted());
    assert!(pool.try_alloc_uninit().unwrap_err().is_capacity_exhausted());
    assert!(pool.try_alloc_uninit_rc().unwrap_err().is_capacity_exhausted());
    drop(held);
    assert_eq!(*pool.try_alloc_box(9).unwrap(), 9);
}

macro_rules! local_pool_full_panics {
    ($name:ident, $method:ident $(, $arg:expr)?) => {
        #[test]
        #[should_panic(expected = "the pool reached its maximum capacity")]
        fn $name() {
            let pool = LocalPool::<u32>::builder().chunk_size(1).max_chunks(1).build();
            let _held = pool.alloc_box(0);
            let _ = pool.$method($($arg)?);
        }
    };
}

local_pool_full_panics!(local_panic_alloc_box, alloc_box, 1);
local_pool_full_panics!(local_panic_alloc_box_with, alloc_box_with, || 1);
local_pool_full_panics!(local_panic_alloc, alloc, 1);
local_pool_full_panics!(local_panic_alloc_with, alloc_with, || 1);
local_pool_full_panics!(local_panic_alloc_rc, alloc_rc, 1);
local_pool_full_panics!(local_panic_alloc_rc_with, alloc_rc_with, || 1);
local_pool_full_panics!(local_panic_alloc_rc_pin, alloc_rc_pin, 1);
local_pool_full_panics!(local_panic_alloc_rc_pin_with, alloc_rc_pin_with, || 1);
local_pool_full_panics!(local_panic_alloc_uninit_box, alloc_uninit_box);
local_pool_full_panics!(local_panic_alloc_uninit, alloc_uninit);
local_pool_full_panics!(local_panic_alloc_uninit_rc, alloc_uninit_rc);

#[test]
#[should_panic(expected = "chunk_size must be >= 1")]
fn local_pool_builder_rejects_zero_chunk_size() {
    let _ = LocalPool::<u32>::builder().chunk_size(0).build();
}

#[test]
#[should_panic(expected = "chunk_size exceeds the largest slot count")]
fn local_pool_builder_rejects_oversized_chunk_request() {
    let _ = LocalPool::<u32>::builder().chunk_size((1 << 31) + 1).build();
}

#[test]
fn local_pool_builder_rejects_capacity_and_layout_overflow() {
    type LargePayload = [u8; 1_usize << (usize::BITS as usize / 2)];
    let max_chunks = u32::try_from(u64::from(u32::MAX) / 4 + 1).unwrap();
    let panic = catch_unwind(|| LocalPool::<u32>::builder().chunk_size(3).max_chunks(max_chunks).build()).unwrap_err();
    let panic = panic
        .downcast_ref::<String>()
        .map(String::as_str)
        .or_else(|| panic.downcast_ref::<&str>().copied())
        .unwrap();
    #[cfg(target_pointer_width = "64")]
    let slot_ceiling = u64::from(u32::MAX);
    #[cfg(not(target_pointer_width = "64"))]
    let slot_ceiling = usize::MAX as u64 - 1;
    assert_eq!(
        panic,
        format!(
            "chunk_size * max_chunks exceeds the addressable slot/refcount ceiling: requested chunk_size 3, rounded chunk_size 4, max_chunks {max_chunks}, effective product {}, slot ceiling {}",
            4_u64 * u64::from(max_chunks),
            slot_ceiling
        )
    );

    let panic = catch_unwind(|| LocalPool::<LargePayload>::builder().chunk_size(1 << 31).build()).unwrap_err();
    let panic = panic
        .downcast_ref::<String>()
        .map(String::as_str)
        .or_else(|| panic.downcast_ref::<&str>().copied())
        .unwrap();
    assert_eq!(
        panic,
        format!(
            "chunk layout overflow for payload type {}: effective slot stride {} bytes, effective chunk size 2147483648 slots",
            core::any::type_name::<LargePayload>(),
            std::mem::size_of::<LargePayload>() + 2 * std::mem::size_of::<u32>()
        )
    );
}

#[test]
fn local_pool_builder_custom_allocator_and_debug_omit_allocator_state() {
    #[derive(Clone)]
    struct NoopAllocator(u64);

    // SAFETY: the allocator never returns memory, so no pointer can be deallocated through it.
    unsafe impl Allocator for NoopAllocator {
        fn allocate(&self, _layout: Layout) -> Result<NonNull<[u8]>, AllocError> {
            _ = self.0;
            Err(AllocError)
        }

        unsafe fn deallocate(&self, _ptr: NonNull<u8>, _layout: Layout) {
            unreachable!("the allocator never returns memory")
        }
    }

    let builder = LocalPool::<u32>::builder()
        .chunk_size(2)
        .max_chunks(3)
        .allocator(NoopAllocator(123_456_789));
    assert_eq!(
        format!("{builder:?}"),
        format!(
            "{} {{ chunk_size: 2, max_chunks: Some(3), .. }}",
            core::any::type_name_of_val(&builder)
        )
    );
}

#[test]
fn local_multi_pool_construction_sizing_queries_debug_and_builder_work() {
    let fresh = LocalMultiPool::new();
    assert!(fresh.is_empty());
    assert_eq!(fresh.max_layouts(), None);
    let default = LocalMultiPool::default();
    assert_eq!(
        format!("{default:?}"),
        format!(
            "{} {{ layouts: 0, max_layouts: None, chunks_allocated: 0, len: 0, .. }}",
            core::any::type_name_of_val(&default)
        )
    );

    let builder = LocalMultiPool::builder()
        .chunk_bytes(8192)
        .chunk_size(3)
        .max_chunks(2)
        .max_layouts(4);
    assert_eq!(
        format!("{builder:?}"),
        format!(
            "{} {{ sizing: Slots(3), max_chunks: Some(2), max_layouts: Some(4), .. }}",
            core::any::type_name_of_val(&builder)
        )
    );
    let pool = builder.build();
    assert_eq!(pool.chunk_size_of::<u64>(), 4);
    assert_eq!(pool.max_chunks_of::<u64>(), 2);
    assert_eq!(pool.max_capacity_of::<u64>(), 8);
    assert_eq!(pool.max_layouts(), Some(4));

    let byte_pool = LocalMultiPool::builder().chunk_bytes(64).build();
    assert_eq!(byte_pool.chunk_size_of::<u64>(), 4);
    let byte_pool = LocalMultiPool::builder().chunk_bytes(63).build();
    assert_eq!(byte_pool.chunk_size_of::<u64>(), 2);
    let byte_pool = LocalMultiPool::builder().chunk_bytes(65).build();
    assert_eq!(byte_pool.chunk_size_of::<u64>(), 4);
}

#[test]
fn local_multi_pool_reports_aggregate_and_per_layout_contracts() {
    let pool = LocalMultiPool::builder().chunk_size(2).max_chunks(2).max_layouts(3).build();
    assert_eq!(pool.layouts(), 0);
    assert_eq!(pool.len(), 0);
    assert!(pool.is_empty());
    assert_eq!(pool.chunks_allocated(), 0);
    assert_eq!(pool.capacity(), 0);
    assert_eq!(pool.chunks_allocated_of::<u32>(), 0);
    assert_eq!(pool.len_of::<u32>(), 0);
    assert_eq!(pool.capacity_of::<u32>(), 0);
    assert_eq!(pool.available_of::<u32>(), 0);

    let first = pool.alloc_box(1_u32);
    let borrowed = pool.alloc(2_u32);
    let other = pool.alloc_box(3_u64);
    assert_eq!(pool.layouts(), 2);
    assert_eq!(pool.len(), 2);
    assert!(!pool.is_empty());
    assert_eq!(pool.len_of::<u32>(), 1);
    assert_eq!(pool.chunks_allocated_of::<u32>(), 1);
    assert_eq!(pool.capacity_of::<u32>(), 2);
    assert_eq!(pool.max_capacity_of::<u32>(), 4);
    assert_eq!(pool.available_of::<u32>(), 1);
    assert_eq!(pool.chunks_allocated(), 2);
    assert_eq!(pool.capacity(), 4);

    let third = pool.alloc_box(4_u32);
    let fourth = pool.alloc_box(5_u32);
    assert_eq!(pool.chunks_allocated_of::<u32>(), 2);
    assert_eq!(pool.len_of::<u32>(), 3);
    assert_eq!(pool.capacity_of::<u32>(), 4);
    assert_eq!(pool.available_of::<u32>(), 1);
    drop((first, borrowed, third, fourth, other));
    assert!(pool.is_empty());
    assert_eq!(pool.chunks_allocated(), 3);
}

#[test]
fn every_local_multi_pool_allocation_entry_point_writes_and_reads_values() {
    let pool = LocalMultiPool::builder().chunk_size(32).build();

    assert_eq!(*pool.alloc_box(1_u32), 1);
    assert_eq!(*pool.alloc_box_with(|| 2_u32), 2);
    assert_eq!(*pool.try_alloc_box(3_u32).unwrap(), 3);
    assert_eq!(*pool.try_alloc_box_with(|| 4_u32).unwrap(), 4);
    assert_eq!(*pool.alloc(5_u32), 5);
    assert_eq!(*pool.alloc_with(|| 6_u32), 6);
    assert_eq!(*pool.try_alloc(7_u32).unwrap(), 7);
    assert_eq!(*pool.try_alloc_with(|| 8_u32).unwrap(), 8);
    assert_eq!(*pool.alloc_rc(9_u32), 9);
    assert_eq!(*pool.alloc_rc_with(|| 10_u32), 10);
    assert_eq!(*pool.try_alloc_rc(11_u32).unwrap(), 11);
    assert_eq!(*pool.try_alloc_rc_with(|| 12_u32).unwrap(), 12);
    assert_eq!(*pool.alloc_rc_pin(13_u32), 13);
    assert_eq!(*pool.alloc_rc_pin_with(|| 14_u32), 14);
    assert_eq!(*pool.try_alloc_rc_pin(15_u32).unwrap(), 15);
    assert_eq!(*pool.try_alloc_rc_pin_with(|| 16_u32).unwrap(), 16);

    let mut unique = pool.alloc_uninit_box::<u32>();
    unique.write(17);
    // SAFETY: `unique` was initialized immediately above.
    assert_eq!(*unsafe { unique.assume_init() }, 17);
    let mut borrowed = pool.alloc_uninit::<u32>();
    borrowed.write(18);
    // SAFETY: `borrowed` was initialized immediately above.
    assert_eq!(*unsafe { borrowed.assume_init() }, 18);
    let mut shared = pool.alloc_uninit_rc::<u32>();
    LocalRc::get_mut(&mut shared).unwrap().write(19);
    // SAFETY: the only `LocalRc` initialized the value immediately above.
    assert_eq!(*unsafe { shared.assume_init() }, 19);
    let mut unique = pool.try_alloc_uninit_box::<u32>().unwrap();
    unique.write(20);
    // SAFETY: `unique` was initialized immediately above.
    assert_eq!(*unsafe { unique.assume_init() }, 20);
    let mut borrowed = pool.try_alloc_uninit::<u32>().unwrap();
    borrowed.write(21);
    // SAFETY: `borrowed` was initialized immediately above.
    assert_eq!(*unsafe { borrowed.assume_init() }, 21);
    let mut shared = pool.try_alloc_uninit_rc::<u32>().unwrap();
    LocalRc::get_mut(&mut shared).unwrap().write(22);
    // SAFETY: the only `LocalRc` initialized the value immediately above.
    assert_eq!(*unsafe { shared.assume_init() }, 22);
}

#[test]
fn every_local_multi_pool_fallible_entry_point_reports_capacity_exhaustion() {
    let pool = LocalMultiPool::builder().chunk_size(1).max_chunks(1).max_layouts(1).build();
    let held = pool.alloc_box(0_u32);

    assert!(pool.try_alloc_box(1_u32).unwrap_err().is_capacity_exhausted());
    assert!(
        pool.try_alloc_box_with(|| -> u32 { panic!("constructor must not run on capacity exhaustion") })
            .unwrap_err()
            .is_capacity_exhausted()
    );
    assert!(pool.try_alloc(3_u32).unwrap_err().is_capacity_exhausted());
    assert!(
        pool.try_alloc_with(|| -> u32 { panic!("constructor must not run on capacity exhaustion") })
            .unwrap_err()
            .is_capacity_exhausted()
    );
    assert!(pool.try_alloc_rc(5_u32).unwrap_err().is_capacity_exhausted());
    assert!(
        pool.try_alloc_rc_with(|| -> u32 { panic!("constructor must not run on capacity exhaustion") })
            .unwrap_err()
            .is_capacity_exhausted()
    );
    assert!(pool.try_alloc_rc_pin(7_u32).unwrap_err().is_capacity_exhausted());
    assert!(
        pool.try_alloc_rc_pin_with(|| -> u32 { panic!("constructor must not run on capacity exhaustion") })
            .unwrap_err()
            .is_capacity_exhausted()
    );
    assert!(pool.try_alloc_uninit_box::<u32>().unwrap_err().is_capacity_exhausted());
    assert!(pool.try_alloc_uninit::<u32>().unwrap_err().is_capacity_exhausted());
    assert!(pool.try_alloc_uninit_rc::<u32>().unwrap_err().is_capacity_exhausted());
    assert!(pool.try_alloc_box(9_u64).unwrap_err().is_capacity_exhausted());
    assert_eq!(*held, 0);
}

macro_rules! local_multi_pool_full_panics {
    ($name:ident, $method:ident $(, $arg:expr)?) => {
        #[test]
        #[should_panic(expected = "the pool reached its maximum capacity")]
        fn $name() {
            let pool = LocalMultiPool::builder().chunk_size(1).max_chunks(1).build();
            let _held = pool.alloc_box(0_u32);
            let _ = pool.$method::<u32>($($arg)?);
        }
    };
}

local_multi_pool_full_panics!(local_multi_panic_alloc_box, alloc_box, 1);
local_multi_pool_full_panics!(local_multi_panic_alloc, alloc, 1);
local_multi_pool_full_panics!(local_multi_panic_alloc_rc, alloc_rc, 1);
local_multi_pool_full_panics!(local_multi_panic_alloc_rc_pin, alloc_rc_pin, 1);
local_multi_pool_full_panics!(local_multi_panic_alloc_uninit_box, alloc_uninit_box);
local_multi_pool_full_panics!(local_multi_panic_alloc_uninit, alloc_uninit);
local_multi_pool_full_panics!(local_multi_panic_alloc_uninit_rc, alloc_uninit_rc);

macro_rules! local_multi_pool_full_closure_panics {
    ($name:ident, $method:ident) => {
        #[test]
        #[should_panic(expected = "the pool reached its maximum capacity")]
        fn $name() {
            let pool = LocalMultiPool::builder().chunk_size(1).max_chunks(1).build();
            let _held = pool.alloc_box(0_u32);
            let _ = pool.$method::<u32, _>(|| 1);
        }
    };
}

local_multi_pool_full_closure_panics!(local_multi_panic_alloc_box_with, alloc_box_with);
local_multi_pool_full_closure_panics!(local_multi_panic_alloc_with, alloc_with);
local_multi_pool_full_closure_panics!(local_multi_panic_alloc_rc_with, alloc_rc_with);
local_multi_pool_full_closure_panics!(local_multi_panic_alloc_rc_pin_with, alloc_rc_pin_with);

#[test]
fn local_multi_pool_handles_survive_the_router_and_keep_exact_drop_counts() {
    let drops = StdRc::new(Cell::new(0));
    let pool = LocalMultiPool::builder().chunk_size(1).build();
    let unique = pool.alloc_box(DropCounted(StdRc::clone(&drops)));
    let shared = pool.alloc_rc(DropCounted(StdRc::clone(&drops)));
    drop(pool);
    assert_eq!(drops.get(), 0);
    drop(unique);
    assert_eq!(drops.get(), 1);
    drop(shared);
    assert_eq!(drops.get(), 2);
}

#[test]
#[should_panic(expected = "chunk_bytes must be >= 1")]
fn local_multi_builder_rejects_zero_byte_target() {
    let _ = LocalMultiPool::builder().chunk_bytes(0).build();
}

#[test]
#[should_panic(expected = "chunk_size must be >= 1")]
fn local_multi_builder_rejects_zero_chunk_size() {
    let _ = LocalMultiPool::builder().chunk_size(0).build();
}

#[test]
#[should_panic(expected = "chunk_size exceeds the largest slot count")]
fn local_multi_builder_rejects_oversized_chunk_request() {
    let _ = LocalMultiPool::builder().chunk_size((1 << 31) + 1).build();
}

#[test]
fn local_multi_builder_custom_allocator_and_zero_caps_are_reported() {
    #[derive(Clone)]
    struct RejectingAllocator(u64);

    // SAFETY: the allocator never returns memory, so no pointer can be deallocated through it.
    unsafe impl Allocator for RejectingAllocator {
        fn allocate(&self, _layout: Layout) -> Result<NonNull<[u8]>, AllocError> {
            _ = self.0;
            Err(AllocError)
        }

        unsafe fn deallocate(&self, _ptr: NonNull<u8>, _layout: Layout) {
            unreachable!("the allocator never returns memory")
        }
    }

    let builder = LocalMultiPool::builder()
        .chunk_size(2)
        .max_chunks(0)
        .max_layouts(0)
        .allocator(RejectingAllocator(123_456_789));
    assert_eq!(
        format!("{builder:?}"),
        format!(
            "{} {{ sizing: Slots(2), max_chunks: Some(0), max_layouts: Some(0), .. }}",
            core::any::type_name_of_val(&builder)
        )
    );
    let pool = builder.build();
    assert_eq!(pool.max_layouts(), Some(0));
    assert_eq!(pool.max_chunks_of::<u32>(), 0);
    assert!(pool.try_alloc_box(1_u32).unwrap_err().is_capacity_exhausted());
}
