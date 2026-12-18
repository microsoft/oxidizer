// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

#![allow(
    clippy::unwrap_used,
    reason = "these tests require fixture setup and successful checked operations; unexpected errors must fail immediately"
)]
#![allow(clippy::std_instead_of_core, reason = "test allocators use std state")]
#![allow(clippy::items_after_statements, reason = "test-local types stay adjacent to their single scenario")]

//! Public behavior tests for `LocalArena`.

use core::alloc::Layout;
use core::cell::{Cell, RefCell};
use core::marker::PhantomPinned;
use core::ptr::{self, NonNull};
use std::rc::Rc as StdRc;
use std::sync::atomic::{AtomicBool, Ordering};

use allocator_api2::alloc::{AllocError, Allocator, Global};
use multitude::{LocalArena, LocalArenaBuilder, LocalBox, LocalRc};
use multitude_testing as common;
static_assertions::assert_impl_all!(LocalArenaBuilder<Global>: Unpin);
static_assertions::assert_not_impl_any!(LocalBox<str>: Clone);
static_assertions::assert_not_impl_any!(LocalBox<u64>: Clone);
static_assertions::assert_impl_all!(LocalBox<PhantomPinned>: Unpin);
static_assertions::assert_impl_all!(LocalRc<PhantomPinned>: Unpin);

#[test]
fn core_allocations_and_reset_reuse_the_current_chunk() {
    let mut arena = LocalArena::builder().with_capacity(512).build();
    let first = arena.alloc(11_u64);
    let pointer = (&raw const *first).addr();
    drop(first);
    arena.alloc_box(12_u64);
    arena.alloc_rc(13_u64);
    arena.reset();

    let again = arena.alloc(21_u64);
    assert_eq!((&raw const *again).addr(), pointer);
    let statistics = arena.stats();
    assert_eq!(statistics.normal_chunks_allocated_since_reset, 0);
    assert_eq!(statistics.resets, 1);
}

#[test]
fn allocation_forms_construct_values_in_arena_storage() {
    let arena = LocalArena::new();
    let value = arena.alloc_with(|| 41_u64);
    let fallible = arena.try_alloc(1_u32).unwrap();
    let uninit = arena.alloc_uninit::<u16>();
    let copied = arena.alloc_slice_copy([1_u16, 2, 3]);
    let cloned = arena.alloc_slice_clone([String::from("a"), String::from("b")]);
    let text = arena.alloc_str("local");

    assert_eq!((*value, *fallible), (41, 1));
    assert!(uninit.as_ptr().is_aligned());
    assert_eq!(&*copied, &[1, 2, 3]);
    assert_eq!(cloned.as_ref(), ["a", "b"]);
    assert_eq!(&*text, "local");
}

#[test]
fn detached_local_handles_outlive_the_arena() {
    let (boxed, shared) = {
        let arena = LocalArena::new();
        (arena.alloc_box(37_u64), arena.alloc_rc(String::from("owned")))
    };

    assert_eq!(*boxed, 37);
    assert_eq!(&**shared, "owned");
}

#[test]
fn reset_retains_live_handles_but_rewinds_sole_owner() {
    let mut arena = LocalArena::builder().with_capacity(512).build();
    let local = arena.alloc(3_u64);
    let first = (&raw const *local).addr();
    drop(local);
    arena.reset();
    assert_eq!((&raw const *arena.alloc(4_u64)).addr(), first);

    let retained = arena.alloc_rc(9_u64);
    let retained_pointer = retained.as_ptr().addr();
    arena.reset();
    let next = arena.alloc_box(10_u64);
    assert_ne!(next.as_ptr().addr(), retained_pointer);
    assert_eq!(*retained, 9);
}

#[test]
fn cache_grows_after_reset() {
    let mut arena = LocalArena::builder().max_normal_alloc(4096).with_capacity(512).build();
    drop(arena.alloc(1_u8));
    arena.reset();
    drop(arena.alloc_box([0_u8; 700]));
    assert!(arena.stats().normal_chunks_allocated >= 2);
}

#[test]
fn byte_budget_rejects_exhausting_allocation() {
    let budgeted = LocalArena::builder().byte_budget(512).build();
    _ = budgeted.try_alloc([0_u8; 128]).unwrap();
    let error = budgeted.try_alloc([0_u8; 700]).unwrap_err();
    assert_eq!(error.to_string(), "the arena's configured byte budget prevented allocation");
}

#[test]
fn oversized_allocations_are_accounted() {
    let oversized = LocalArena::builder().max_normal_alloc(4096).build();
    let bytes = vec![5_u8; 8192];
    assert_eq!(oversized.alloc_slice_copy_box(&bytes).len(), bytes.len());
    assert_eq!(oversized.stats().oversized_chunks_allocated, 1);
}

#[test]
fn aligned_zero_sized_and_sized_allocations_are_aligned() {
    let arena = LocalArena::new();
    #[repr(align(64))]
    struct AlignedZst;
    #[repr(align(256))]
    struct Aligned(u8);

    let zst: LocalBox<AlignedZst> = arena.alloc_box(AlignedZst);
    assert_eq!(zst.as_ptr().addr() % core::mem::align_of::<AlignedZst>(), 0);

    let aligned = arena.alloc_box(Aligned(7));
    assert_eq!(aligned.as_ptr().addr() % core::mem::align_of::<Aligned>(), 0);
    assert_eq!(aligned.0, 7);
}

#[test]
fn over_cutover_aligned_zsts_use_oversized_chunks() {
    #[repr(align(8192))]
    struct WideZst;

    let arena = LocalArena::builder().max_normal_alloc(4096).build();
    arena.try_alloc_box(WideZst).unwrap();
    arena.try_alloc_rc(WideZst).unwrap();
}

#[test]
fn allocator_panic_rolls_back_byte_budget_reservation() {
    #[derive(Clone)]
    struct PanicOnceAllocator(StdRc<AtomicBool>);

    // SAFETY: successful calls forward exactly to `Global`.
    unsafe impl Allocator for PanicOnceAllocator {
        fn allocate(&self, layout: Layout) -> Result<NonNull<[u8]>, AllocError> {
            // This swap only consumes a one-shot test flag; it publishes no
            // state that another allocation must observe.
            assert!(!self.0.swap(false, Ordering::Relaxed), "planned allocator panic");
            Global.allocate(layout)
        }

        unsafe fn deallocate(&self, ptr: NonNull<u8>, layout: Layout) {
            // SAFETY: successful allocations came from `Global` with this layout.
            unsafe { Global.deallocate(ptr, layout) };
        }
    }

    let allocator = PanicOnceAllocator(StdRc::new(AtomicBool::new(true)));
    let arena = LocalArena::builder_in(allocator).byte_budget(512).build();
    let result = std::panic::catch_unwind(|| arena.try_alloc_box(1_u8));
    _ = result.unwrap_err();

    let value = arena.try_alloc_box(2_u8).unwrap();
    assert_eq!(*value, 2);
}

#[test]
fn custom_non_send_allocator_is_supported() {
    #[derive(Clone)]
    struct LocalAllocator(StdRc<RefCell<usize>>);

    // SAFETY: all successful allocations and deallocations are forwarded to
    // `Global`; the shared cell only observes successful calls.
    unsafe impl Allocator for LocalAllocator {
        fn allocate(&self, layout: Layout) -> Result<NonNull<[u8]>, AllocError> {
            let allocation = Global.allocate(layout)?;
            *self.0.borrow_mut() += 1;
            Ok(allocation)
        }

        unsafe fn deallocate(&self, ptr: NonNull<u8>, layout: Layout) {
            // SAFETY: the custom allocator forwards pointers under the `Allocator` contract.
            unsafe { Global.deallocate(ptr, layout) };
        }
    }

    let allocator = LocalAllocator(StdRc::new(RefCell::new(0)));
    let allocations = StdRc::clone(&allocator.0);
    let arena = LocalArena::new_in(allocator);
    assert_eq!(*arena.alloc(17_u64), 17);
    assert_eq!(*allocations.borrow(), 1);
}

#[derive(Clone, Default)]
struct ReentrantAllocator {
    state: StdRc<RefCell<ReentrantState>>,
}

#[derive(Clone, Copy, Default)]
enum ReentryMode {
    #[default]
    None,
    Allocate,
    Deallocate,
    AllocateThenDeallocate,
}

#[derive(Default)]
struct ReentrantState {
    arena: *const LocalArena<ReentrantAllocator>,
    mode: ReentryMode,
    reentered: bool,
    deallocation_reentered: bool,
    observed: Option<NonNull<u64>>,
}

// SAFETY: all successful allocations and deallocations are forwarded to
// `Global`; callbacks only re-enter through the live arena pointer installed
// by each test.
unsafe impl Allocator for ReentrantAllocator {
    fn allocate(&self, layout: Layout) -> Result<NonNull<[u8]>, AllocError> {
        let action = {
            let mut state = self.state.borrow_mut();
            match state.mode {
                ReentryMode::Allocate if !state.reentered => {
                    state.reentered = true;
                    Some((state.arena, Some(0xA11A_CAFE_u64)))
                }
                ReentryMode::AllocateThenDeallocate if !state.reentered => {
                    state.reentered = true;
                    Some((state.arena, None))
                }
                ReentryMode::None | ReentryMode::Allocate | ReentryMode::Deallocate | ReentryMode::AllocateThenDeallocate => None,
            }
        };
        if let Some((arena, Some(value))) = action {
            // SAFETY: the test installs the live arena pointer before the callback is armed.
            let arena = unsafe { &*arena };
            let allocation = core::mem::ManuallyDrop::new(arena.alloc(value));
            self.state.borrow_mut().observed = Some(NonNull::from(&**allocation));
        } else if let Some((arena, None)) = action {
            // SAFETY: the test installs the live arena pointer before the callback is armed.
            let arena = unsafe { &*arena };
            let allocation_layout = Layout::new::<u64>();
            let allocation = Allocator::allocate(&arena, allocation_layout).unwrap().cast::<u8>();
            // SAFETY: this pointer came from the immediately preceding allocate call.
            unsafe { Allocator::deallocate(&arena, allocation, allocation_layout) };
        }
        Global.allocate(layout)
    }

    unsafe fn deallocate(&self, ptr: NonNull<u8>, layout: Layout) {
        // SAFETY: the custom allocator forwards pointers under the `Allocator` contract.
        unsafe { Global.deallocate(ptr, layout) };
        let arena_and_value = {
            let mut state = self.state.borrow_mut();
            match state.mode {
                ReentryMode::Deallocate if !state.reentered => {
                    state.reentered = true;
                    Some((state.arena, 0xDEAD_BEEF_u64))
                }
                ReentryMode::AllocateThenDeallocate if !state.deallocation_reentered => {
                    state.deallocation_reentered = true;
                    Some((state.arena, 0xDEAD_BEEF_u64))
                }
                ReentryMode::None | ReentryMode::Allocate | ReentryMode::Deallocate | ReentryMode::AllocateThenDeallocate => None,
            }
        };
        if let Some((arena, value)) = arena_and_value {
            // SAFETY: the test installs the live arena pointer before the callback is armed.
            let arena = unsafe { &*arena };
            let allocation = core::mem::ManuallyDrop::new(arena.alloc(value));
            self.state.borrow_mut().observed = Some(NonNull::from(&**allocation));
        }
    }
}

#[test]
fn allocate_callback_can_refill_reentrantly_and_keep_its_alloc_live() {
    let allocator = ReentrantAllocator::default();
    let arena = LocalArena::new_in(allocator.clone());
    allocator.state.borrow_mut().arena = &raw const arena;
    allocator.state.borrow_mut().mode = ReentryMode::Allocate;

    assert_eq!(*arena.alloc(1_u64), 1);
    let observed = allocator.state.borrow().observed.expect("allocation callback must run");
    // SAFETY: the forgotten arena-lifetime handle remains in its retired live chunk until `arena` drops.
    assert_eq!(unsafe { ptr::read(observed.as_ptr()) }, 0xA11A_CAFE);

    drop(arena);
}

#[test]
fn deallocate_callback_can_refill_reentrantly_during_outer_refill() {
    let allocator = ReentrantAllocator::default();
    let mut arena = LocalArena::builder_in(allocator.clone()).max_normal_alloc(4096).build();
    allocator.state.borrow_mut().arena = &raw const arena;

    drop(arena.alloc_box(1_u8));
    allocator.state.borrow_mut().mode = ReentryMode::Deallocate;
    drop(arena.alloc_box([0_u8; 2048]));

    let observed = allocator.state.borrow().observed.expect("deallocation callback must run");
    // SAFETY: the outer refill retained the reentrant chunk before replacing the current chunk.
    assert_eq!(unsafe { ptr::read(observed.as_ptr()) }, 0xDEAD_BEEF);
    arena.reset();
}

#[test]
fn nested_allocate_then_deallocate_reentry_preserves_live_alloc() {
    let allocator = ReentrantAllocator::default();
    let mut arena = LocalArena::builder_in(allocator.clone()).max_normal_alloc(4096).build();
    allocator.state.borrow_mut().arena = &raw const arena;

    // The setup footprint mirrors `LocalChunk::header_size` so alignment
    // padding lands the rounded chunk on the intended cache class. It leaves
    // enough space for the callback's aligned scalar; the next request then
    // exhausts that remainder while remaining on the normal path.
    drop(arena.alloc_box([0_u8; 456]));
    allocator.state.borrow_mut().mode = ReentryMode::AllocateThenDeallocate;
    drop(arena.alloc_box([0_u8; 2048]));

    let observed = allocator.state.borrow().observed.expect("nested callback must run");
    // SAFETY: the forgotten arena-lifetime handle remains owned by the
    // current chunk after the outer refill completes.
    assert_eq!(unsafe { ptr::read(observed.as_ptr()) }, 0xDEAD_BEEF);
    arena.reset();
}

#[test]
fn unwind_safely_releases_constructor_and_drop_paths() {
    struct DropCounter<'a>(&'a core::cell::Cell<usize>);
    impl Drop for DropCounter<'_> {
        fn drop(&mut self) {
            self.0.set(self.0.get() + 1);
        }
    }

    let allocator = common::TrackingAllocator::new();
    let arena = LocalArena::new_in(allocator.clone());
    let count = core::cell::Cell::new(0);
    let allocation = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        _ = arena.try_alloc_box_with(|| -> DropCounter<'_> { panic!("constructor") });
    }));
    assert!(allocation.is_err());
    drop(arena);
    assert_eq!(count.get(), 0);
    assert_eq!(allocator.live_chunks(), 0);

    struct Panics;
    impl Drop for Panics {
        fn drop(&mut self) {
            panic!("drop");
        }
    }
    let allocator = common::TrackingAllocator::new();
    let arena = LocalArena::new_in(allocator.clone());
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(arena.alloc_box(Panics))));
    assert!(result.is_err());
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(arena.alloc_rc(Panics))));
    assert!(result.is_err());
    assert_eq!(arena.try_alloc(8_u64).unwrap().to_string(), "8");
    drop(arena);
    assert_eq!(allocator.live_chunks(), 0);
}

#[test]
fn slice_callback_destructor_panic_drops_initialized_elements() {
    struct Element(StdRc<Cell<usize>>);
    impl Drop for Element {
        fn drop(&mut self) {
            self.0.set(self.0.get() + 1);
        }
    }
    struct PanickyProducer;
    impl Drop for PanickyProducer {
        fn drop(&mut self) {
            panic!("planned producer drop panic");
        }
    }

    let dropped = StdRc::new(Cell::new(0));
    let arena = LocalArena::new();
    let producer = PanickyProducer;
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe({
        let dropped = StdRc::clone(&dropped);
        move || {
            _ = arena.alloc_slice_fill_with_box(4, move |_| {
                _ = &producer;
                Element(StdRc::clone(&dropped))
            });
        }
    }));

    assert!(result.is_err());
    assert_eq!(dropped.get(), 4);
}

#[test]
fn slice_iterator_destructor_panic_drops_initialized_elements() {
    struct Element(StdRc<Cell<usize>>);
    impl Drop for Element {
        fn drop(&mut self) {
            self.0.set(self.0.get() + 1);
        }
    }
    struct PanickyIterator {
        next: std::ops::Range<usize>,
        dropped: StdRc<Cell<usize>>,
    }
    impl Iterator for PanickyIterator {
        type Item = Element;

        fn next(&mut self) -> Option<Self::Item> {
            self.next.next().map(|_| Element(StdRc::clone(&self.dropped)))
        }
    }
    impl ExactSizeIterator for PanickyIterator {
        fn len(&self) -> usize {
            self.next.len()
        }
    }
    impl Drop for PanickyIterator {
        fn drop(&mut self) {
            panic!("planned iterator drop panic");
        }
    }

    let dropped = StdRc::new(Cell::new(0));
    let arena = LocalArena::new();
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        _ = arena.alloc_slice_fill_iter_box(PanickyIterator {
            next: 0..4,
            dropped: StdRc::clone(&dropped),
        });
    }));

    assert!(result.is_err());
    assert_eq!(dropped.get(), 4);
}
