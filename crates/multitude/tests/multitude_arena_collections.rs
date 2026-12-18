// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Public arena allocation and collection contracts.

use core::alloc::Layout;
use core::cell::Cell;
use core::cmp::Ordering;
use std::sync::Arc as Shared;
use std::sync::atomic::{AtomicUsize, Ordering as AtomicOrdering};

use allocator_api2::alloc::Allocator;
use multitude::{Arena, Cow, LocalArena};
use multitude_testing as common;

#[derive(Clone)]
struct DropValue(Shared<AtomicUsize>, usize);

struct BorrowedDropCounter<'a>(&'a AtomicUsize);

#[derive(Clone, Copy)]
#[repr(align(65536))]
struct ChunkAlignedNonzero {
    _storage: [u8; 65536],
}

// The alignment is CHUNK_ALIGN / 2, the smart-pointer alignment cap.
// A ZST avoids materializing an over-aligned stack value on Windows.
#[derive(Clone, Copy)]
#[repr(align(32768))]
struct SmartPtrOverAlignedZst;

#[test]
fn fallible_allocations_reject_smart_ptr_overaligned_zst() {
    let arena = Arena::new();
    let err = arena.try_alloc_with(|| SmartPtrOverAlignedZst).err().unwrap();
    assert!(err.is_alignment_too_large());
    let err = arena.try_alloc_arc_with(|| SmartPtrOverAlignedZst).err().unwrap();
    assert!(err.is_alignment_too_large());
    let err = arena.try_alloc_rc_with(|| SmartPtrOverAlignedZst).err().unwrap();
    assert!(err.is_alignment_too_large());
    let err = arena.try_alloc_box_with(|| SmartPtrOverAlignedZst).err().unwrap();
    assert!(err.is_alignment_too_large());

    let empty: &[SmartPtrOverAlignedZst] = &[];
    let err = arena.try_alloc_slice_copy_arc(empty).err().unwrap();
    assert!(err.is_alignment_too_large());
    let err = arena.try_alloc_slice_copy_rc(empty).err().unwrap();
    assert!(err.is_alignment_too_large());
}

#[test]
fn local_fallible_allocations_reject_smart_ptr_overaligned_zst_before_initializing() {
    let arena = LocalArena::new();
    let initialized = Cell::new(false);

    let err = arena
        .try_alloc_with(|| {
            initialized.set(true);
            SmartPtrOverAlignedZst
        })
        .err()
        .unwrap();
    assert!(err.is_alignment_too_large());
    assert!(!initialized.replace(false));

    let err = arena
        .try_alloc_rc_with(|| {
            initialized.set(true);
            SmartPtrOverAlignedZst
        })
        .err()
        .unwrap();
    assert!(err.is_alignment_too_large());
    assert!(!initialized.replace(false));

    let err = arena
        .try_alloc_box_with(|| {
            initialized.set(true);
            SmartPtrOverAlignedZst
        })
        .err()
        .unwrap();
    assert!(err.is_alignment_too_large());
    assert!(!initialized.replace(false));
}

#[test]
fn native_alignment_rejects_empty_nonzero_element_slice() {
    let arena = Arena::new();
    let empty: &[ChunkAlignedNonzero] = &[];
    expect_error(arena.try_alloc_slice_copy(empty));
    expect_error(arena.try_alloc_slice_clone(empty));
    expect_error(arena.try_alloc_slice_copy_box(empty));
}

#[test]
fn unit_slice_metadata_supports_usize_max_without_iteration() {
    let arena = Arena::new();
    // SAFETY: () has alignment one and occupies zero bytes for any length;
    // dangling is non-null and aligned, and no backing memory is accessed.
    let source = unsafe { core::slice::from_raw_parts(core::ptr::NonNull::<()>::dangling().as_ptr(), usize::MAX) };
    let copied = arena.try_alloc_slice_copy(source).unwrap();
    assert_eq!(copied.len(), usize::MAX);
    let boxed = arena.try_alloc_slice_copy_box(source).unwrap();
    assert_eq!(boxed.len(), usize::MAX);
}

impl Drop for BorrowedDropCounter<'_> {
    fn drop(&mut self) {
        self.0.fetch_add(1, AtomicOrdering::Relaxed);
    }
}

#[test]
fn box_assume_init_transfers_chunk_ownership() {
    let drops = AtomicUsize::new(0);
    let tracker = common::TrackingAllocator::new();
    let initialized = {
        let arena = Arena::new_in(tracker.clone());
        let mut values = arena.alloc_uninit_slice_box::<BorrowedDropCounter<'_>>(4);
        for slot in values.iter_mut() {
            slot.write(BorrowedDropCounter(&drops));
        }
        // SAFETY: every MaybeUninit slot was initialized above.
        std::mem::ManuallyDrop::new(unsafe { values.assume_init() })
    };
    assert_eq!(tracker.live_chunks(), 1);
    assert_eq!(drops.load(AtomicOrdering::Relaxed), 0);
    drop(std::mem::ManuallyDrop::into_inner(initialized));
    assert_eq!(drops.load(AtomicOrdering::Relaxed), 4);
    assert_eq!(tracker.live_chunks(), 0);
}

#[test]
fn empty_prefixed_strings_reserve_exact_interior_byte() {
    for family in 0..3 {
        let arena = Arena::builder().with_capacity(512).build();
        let payload = match family {
            0 => arena.alloc_str_box("").as_ptr(),
            1 => arena.alloc_str_arc("").as_ptr(),
            _ => arena.alloc_str_rc("").as_ptr(),
        };
        let next = arena.alloc(91_u8);
        assert_eq!((&raw const *next).addr(), payload.addr() + 1);
        assert_eq!(*next, 91);
    }
}

#[test]
fn in_place_rc_freeze_preserves_vector_address() {
    let arena = Arena::new();
    let mut values = arena.alloc_vec_with_capacity::<u32>(5);
    values.extend_from_slice([11, 22, 33]);
    let pointer = values.as_ptr();
    let shared = values.try_into_rc_slice().unwrap();
    assert_eq!(shared.as_ptr().cast::<u32>(), pointer);
    assert_eq!(&*shared, &[11, 22, 33]);
}

#[test]
fn empty_string_rc_freeze_reports_fallback_allocation_errors() {
    let arena = Arena::new_in(common::FailingAllocator::new(0));
    expect_error(arena.alloc_string().try_into_rc_str());
}

#[test]
fn vector_integer_overflows_without_allocating_or_iterating() {
    let arena = Arena::new_in(common::FailingAllocator::new(0));
    let mut units = arena.alloc_vec::<()>();
    // SAFETY: () has no storage or invalid bit patterns; all usize::MAX ZST slots are initialized.
    unsafe { units.set_len(usize::MAX) };
    expect_error(units.try_push(()));
    expect_error(units.try_extend_from_slice([()]));
    assert_eq!(units.len(), usize::MAX);
    let mut aligned = arena.alloc_vec::<u128>();
    expect_error(aligned.try_reserve(usize::MAX / core::mem::size_of::<u128>()));
    assert_eq!(aligned.len(), 0);
    assert_eq!(aligned.capacity(), 0);
}

#[test]
fn splice_relocation_drops_empty_drain_without_old_pointer_arithmetic() {
    let arena = Arena::new();
    let drops = AtomicUsize::new(0);
    let mut values = arena.alloc_vec_with_capacity(3);
    values.extend([1_u8, 2, 3].map(|value| (value, BorrowedDropCounter(&drops))));
    let before = values.as_ptr().addr();
    let blocker = arena.alloc(197_u8);
    drop(values.splice(1..2, [9_u8, 10, 11, 12].map(|value| (value, BorrowedDropCounter(&drops)))));
    assert!(values.as_ptr().addr() > before);
    assert_eq!(values.iter().map(|(value, _)| *value).collect::<Vec<_>>(), [1, 9, 10, 11, 12, 3]);
    assert_eq!(*blocker, 197);
    assert_eq!(drops.load(AtomicOrdering::Relaxed), 1);
    drop(values);
    assert_eq!(drops.load(AtomicOrdering::Relaxed), 7);
}

#[test]
fn oversized_failures_return_errors_without_initialization() {
    let arena = Arena::builder_in(common::SendFailingAllocator::new(0))
        .max_normal_alloc(4096)
        .build();
    let source = [7_u8; 8192];
    expect_error(arena.try_alloc(source));
    expect_error(arena.try_alloc_with(|| -> [u8; 8192] { panic!("initializer ran") }));
    expect_error(arena.try_alloc_box(source));
    expect_error(arena.try_alloc_box_with(|| -> [u8; 8192] { panic!("initializer ran") }));
    expect_error(arena.try_alloc_rc(source));
    expect_error(arena.try_alloc_arc(source));
    expect_error(arena.try_alloc_slice_copy(source));
    expect_error(arena.try_alloc_slice_clone(source));
    expect_error(arena.try_alloc_slice_fill_with(8192, |_| -> u8 { panic!("initializer ran") }));
    expect_error(arena.try_alloc_slice_fill_iter((0..8192).map(|_| -> u8 { panic!("iterator consumed") })));
    expect_error(arena.try_alloc_slice_copy_box(source));
    expect_error(arena.try_alloc_slice_copy_rc(source));
    expect_error(arena.try_alloc_slice_copy_arc(source));
    expect_error(arena.try_alloc_slice_fill_with_box(8192, |_| -> u8 { panic!("initializer ran") }));
    expect_error(arena.try_alloc_slice_fill_with_rc(8192, |_| -> u8 { panic!("initializer ran") }));
    expect_error(arena.try_alloc_slice_fill_with_arc(8192, |_| -> u8 { panic!("initializer ran") }));
    expect_error(arena.try_alloc_string_from_utf8_lossy(b"x"));
}

#[test]
fn utf16_lossy_growth_errors_include_odd_trailing_unit() {
    // The compact input still spans initial capacity and replacement growth.
    let unit_count = if cfg!(miri) { 40 } else { 400 };
    let invalid = std::vec![0xd800_u16; unit_count];
    for family in 0..5 {
        let arena = Arena::builder().byte_budget(512).with_capacity(512).build();
        // A 512-byte chunk with 400 filler bytes leaves enough room for the
        // initial reservation and valid prefix. The odd trailing unit then
        // needs replacement growth that does not fit in the remainder.
        #[cfg(miri)]
        let _filler = arena.alloc_slice_copy(std::vec![0_u8; 400]);
        let result = match family {
            0 => arena.try_alloc_string_from_utf16_lossy(&invalid),
            1 => arena.try_alloc_string_from_utf16le_lossy(invalid.iter().copied().flat_map(u16::to_le_bytes).collect::<Vec<_>>()),
            2 => arena.try_alloc_string_from_utf16be_lossy(invalid.iter().copied().flat_map(u16::to_be_bytes).collect::<Vec<_>>()),
            3 => arena.try_alloc_string_from_utf16le_lossy(
                std::vec![0x0041_u16; unit_count]
                    .into_iter()
                    .flat_map(u16::to_le_bytes)
                    .chain([0xff])
                    .collect::<Vec<_>>(),
            ),
            _ => arena.try_alloc_string_from_utf16be_lossy(
                std::vec![0x0041_u16; unit_count]
                    .into_iter()
                    .flat_map(u16::to_be_bytes)
                    .chain([0xff])
                    .collect::<Vec<_>>(),
            ),
        };
        expect_error(result);
    }
}

impl Drop for DropValue {
    fn drop(&mut self) {
        self.0.fetch_add(self.1, AtomicOrdering::Relaxed);
    }
}

#[test]
fn allocator_resize_zero_alignment_and_lifetimes() {
    let tracker = common::TrackingAllocator::new();
    {
        let arena = Arena::new_in(tracker.clone());
        let handle = &arena;
        let empty = Layout::from_size_align(0, 64).unwrap();
        let empty_ptr = handle.allocate(empty).unwrap();
        assert_eq!(empty_ptr.len(), 0);
        assert_eq!(empty_ptr.cast::<u8>().as_ptr().addr() % 64, 0);
        assert_eq!(tracker.live_chunks(), 0);
        // SAFETY: this is the zero-sized allocation returned by this handle.
        unsafe { handle.deallocate(empty_ptr.cast(), empty) };

        for relocate in [false, true] {
            let old = Layout::from_size_align(3, 1).unwrap();
            let new = Layout::from_size_align(17, if relocate { 64 } else { 1 }).unwrap();
            let ptr = handle.allocate(old).unwrap().cast::<u8>();
            // SAFETY: the allocation contains three writable bytes.
            unsafe { ptr.as_ptr().copy_from_nonoverlapping([11, 22, 33].as_ptr(), 3) };
            // SAFETY: ptr owns old; new is larger and has a valid alignment.
            let grown = unsafe { handle.grow_zeroed(ptr, old, new) }.unwrap();
            assert_eq!(grown.len(), 17);
            assert_eq!(grown.cast::<u8>().as_ptr().addr() % new.align(), 0);
            // SAFETY: grow_zeroed preserves the initialized prefix and zeros its tail.
            let bytes = unsafe { grown.as_ref() };
            assert_eq!(&bytes[..3], &[11, 22, 33]);
            assert_eq!(&bytes[3..], &[0; 14]);
            if !relocate {
                assert_eq!(grown.cast::<u8>(), ptr);
            }
            let shrunk_layout = Layout::from_size_align(2, 1).unwrap();
            // SAFETY: grown owns new and the requested size is smaller.
            let shrunk = unsafe { handle.shrink(grown.cast(), new, shrunk_layout) }.unwrap();
            // SAFETY: the first two bytes are preserved by shrink.
            assert_eq!(unsafe { shrunk.as_ref() }, &[11, 22]);
            // SAFETY: shrunk owns shrunk_layout; shrinking to zero is valid.
            let zero = unsafe { handle.shrink(shrunk.cast(), shrunk_layout, empty) }.unwrap();
            assert_eq!(zero.len(), 0);
            // SAFETY: zero is returned by this allocator for empty.
            unsafe { handle.deallocate(zero.cast(), empty) };
        }
        let old = Layout::from_size_align(1, 1).unwrap();
        let new = Layout::from_size_align(4096, 8).unwrap();
        let ptr = handle.allocate(old).unwrap().cast::<u8>();
        // SAFETY: ptr has one writable byte.
        unsafe { ptr.as_ptr().write(197) };
        let blocker = arena.alloc(55_u64);
        // SAFETY: ptr owns old; new is larger, so allocation and copying are valid.
        let grown = unsafe { handle.grow(ptr, old, new) }.unwrap();
        // SAFETY: grow preserves the initialized first byte.
        assert_eq!(unsafe { grown.cast::<u8>().as_ptr().read() }, 197);
        assert_eq!(*blocker, 55);
        // SAFETY: grown is returned for new by this handle.
        unsafe { handle.deallocate(grown.cast(), new) };
        let legacy = allocator_api2_02::alloc::Allocator::allocate(&handle, old).unwrap();
        // SAFETY: the legacy handle returned this pointer for old.
        unsafe { allocator_api2_02::alloc::Allocator::deallocate(&handle, legacy.cast(), old) };
    }
    assert_eq!(tracker.live_chunks(), 0);
    assert_eq!(tracker.live_bytes(), 0);
}

#[test]
fn allocator_failures_do_not_panic_or_run_initializers() {
    let arena = Arena::new_in(common::FailingAllocator::new(0));
    expect_error(<&Arena<_> as Allocator>::allocate(&&arena, Layout::new::<u64>()));
    expect_error(arena.try_alloc_with(|| -> u64 { panic!("initializer ran before reservation") }));
    expect_error(arena.try_alloc_box_with(|| -> u64 { panic!("initializer ran before reservation") }));
    expect_error(arena.try_alloc_rc_with(|| -> u64 { panic!("initializer ran before reservation") }));
    expect_error(arena.try_alloc_slice_fill_with(3, |_| -> u64 { panic!("initializer ran before reservation") }));
    expect_error(arena.try_alloc_slice_fill_with_box(3, |_| -> u64 { panic!("initializer ran before reservation") }));
    expect_error(arena.try_alloc_slice_fill_with_rc(3, |_| -> u64 { panic!("initializer ran before reservation") }));
    expect_error(arena.try_alloc_slice_copy([1_u32, 2]));
    expect_error(arena.try_alloc_slice_clone([String::from("one")]));
    expect_error(arena.try_alloc_slice_copy_box([1_u32, 2]));
    expect_error(arena.try_alloc_slice_clone_box([String::from("one")]));
    expect_error(arena.try_alloc_slice_copy_rc([1_u32, 2]));
    expect_error(arena.try_alloc_slice_clone_rc([String::from("one")]));
    expect_error(arena.try_alloc_slice_fill_iter([1_u32, 2]));
    expect_error(arena.try_alloc_slice_fill_iter_box([1_u32, 2]));
    expect_error(arena.try_alloc_slice_fill_iter_rc([1_u32, 2]));
    expect_error(arena.try_alloc_str_box("nonempty"));
    expect_error(arena.try_alloc_str_rc("nonempty"));
    expect_error(arena.try_alloc_uninit::<u64>());
    expect_error(arena.try_alloc_zeroed::<u64>());
    expect_error(arena.try_alloc_uninit_box::<u64>());
    expect_error(arena.try_alloc_zeroed_box::<u64>());
    expect_error(arena.try_alloc_uninit_rc::<u64>());
    expect_error(arena.try_alloc_zeroed_rc::<u64>());
    expect_error(arena.try_alloc_uninit_slice::<u64>(3));
    expect_error(arena.try_alloc_zeroed_slice::<u64>(3));
    expect_error(arena.try_alloc_uninit_slice_box::<u64>(3));
    expect_error(arena.try_alloc_zeroed_slice_box::<u64>(3));
    expect_error(arena.try_alloc_uninit_slice_rc::<u64>(3));
    expect_error(arena.try_alloc_zeroed_slice_rc::<u64>(3));
    let arc_arena = Arena::new_in(common::SendFailingAllocator::new(0));
    expect_error(arc_arena.try_alloc_arc_with(|| -> u64 { panic!("initializer ran before reservation") }));
    expect_error(arc_arena.try_alloc_slice_fill_with_arc(3, |_| -> u64 { panic!("initializer ran before reservation") }));
    expect_error(arc_arena.try_alloc_slice_copy_arc([1_u32, 2]));
    expect_error(arc_arena.try_alloc_slice_clone_arc([String::from("one")]));
    expect_error(arc_arena.try_alloc_slice_fill_iter_arc([1_u32, 2]));
    expect_error(arc_arena.try_alloc_str_arc("nonempty"));
    expect_error(arc_arena.try_alloc_uninit_arc::<u64>());
    expect_error(arc_arena.try_alloc_zeroed_arc::<u64>());
    expect_error(arc_arena.try_alloc_uninit_slice_arc::<u64>(3));
    expect_error(arc_arena.try_alloc_zeroed_slice_arc::<u64>(3));
    expect_error(arena.try_alloc([7_u8; 9000]));
    expect_error(arena.try_alloc_box([7_u8; 9000]));
    expect_error(arena.try_alloc_rc([7_u8; 9000]));
    expect_error(arc_arena.try_alloc_arc([7_u8; 9000]));
    expect_error(arena.try_alloc_slice_copy([7_u8; 9000]));
    expect_error(arena.try_alloc_slice_clone([7_u8; 9000]));
    expect_error(arena.try_alloc_str_box("a".repeat(9000)));
    #[cfg(not(miri))]
    {
        let expansion_arena = Arena::new_in(common::FailingAllocator::new(1));
        expect_error(expansion_arena.try_alloc_string_from_utf8_lossy([0xff; 5000]));
    }
    #[cfg(miri)]
    {
        let expansion_arena = Arena::builder_in(common::FailingAllocator::new(1)).with_capacity(512).build();
        // The filler leaves room for the input reservation. Invalid bytes then
        // need their larger replacement encoding and require a failed refill.
        let _filler = expansion_arena.alloc_slice_copy([0_u8; 400]);
        expect_error(expansion_arena.try_alloc_string_from_utf8_lossy([0xff; 40]));
    }
}

#[test]
fn all_slice_paths_keep_values_lengths_and_ownership() {
    let tracker = common::SendTrackingAllocator::new();
    let lengths: &[usize] = if cfg!(miri) {
        // Under Miri, lower max_normal_alloc to 4096 so len=1025 (4100 B) hits
        // the same oversized-chunk path as len=20_000 (80 KiB) natively.
        &[0, 1, 2, 7, 16, 1025]
    } else {
        &[0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 16, 257, 20_000]
    };
    for &len in lengths {
        let arena = if cfg!(miri) {
            Arena::builder_in(tracker.clone()).max_normal_alloc(4096).build()
        } else {
            Arena::new_in(tracker.clone())
        };
        #[cfg(not(miri))]
        let expected: Vec<u32> = (0..len).map(|index| u32::try_from(index * 7 + 3).unwrap()).collect();
        #[cfg(miri)]
        let expected = {
            // Repeated storage avoids constructing and decoding a second long
            // sequence while sentinels still identify every copied region.
            let mut expected = std::vec![17_u32; len];
            if len > 0 {
                expected[0] = 3;
            }
            if len > 1 {
                expected[len / 2] = 29;
                expected[len - 1] = 31;
            }
            expected
        };
        let assert_values = |actual: &[u32]| {
            assert_eq!(actual.len(), len);
            if cfg!(miri) && len > 64 {
                assert_eq!(actual[0], expected[0]);
                assert_eq!(actual[len / 2], expected[len / 2]);
                assert_eq!(actual[len - 1], expected[len - 1]);
            } else {
                assert_eq!(actual, expected);
            }
        };
        assert_values(&arena.alloc_slice_copy(&expected));
        assert_values(&arena.alloc_slice_clone(&expected));
        assert_values(&arena.alloc_slice_fill_with(len, |index| expected[index]));
        assert_values(&arena.alloc_slice_fill_iter(expected.iter().copied()));
        let boxed = arena.alloc_slice_copy_box(&expected);
        let arc = arena.alloc_slice_copy_arc(&expected);
        let rc = arena.alloc_slice_copy_rc(&expected);
        let fill_box = arena.alloc_slice_fill_with_box(len, |index| expected[index]);
        let fill_arc = arena.alloc_slice_fill_with_arc(len, |index| expected[index]);
        let filled_local = arena.alloc_slice_fill_with_rc(len, |index| expected[index]);
        let iter_box = arena.alloc_slice_fill_iter_box(expected.iter().copied());
        let iter_arc = arena.alloc_slice_fill_iter_arc(expected.iter().copied());
        let iter_rc = arena.alloc_slice_fill_iter_rc(expected.iter().copied());
        drop(arena);
        for actual in [
            &*boxed,
            &*arc,
            &*rc,
            &*fill_box,
            &*fill_arc,
            &*filled_local,
            &*iter_box,
            &*iter_arc,
            &*iter_rc,
        ] {
            assert_values(actual);
        }
    }
    assert_eq!(tracker.live_chunks(), 0);
    assert_eq!(tracker.live_bytes(), 0);
    let arena = Arena::new();
    assert_eq!(arena.alloc_slice_copy([(); 7]).len(), 7);
    assert_eq!(arena.alloc_slice_copy_box([(); 7]).len(), 7);
    assert_eq!(arena.alloc_slice_copy_rc([(); 7]).len(), 7);
    assert_eq!(arena.alloc_slice_copy_arc([(); 7]).len(), 7);
    let unsupported_alignment = Layout::from_size_align(32768, 32768).unwrap();
    expect_error(<&Arena<_> as Allocator>::allocate(&&arena, unsupported_alignment));
}

#[test]
fn partial_slice_initialization_drops_only_completed_values() {
    let arena = Arena::new();
    for owner in 0..4 {
        let drops = Shared::new(AtomicUsize::new(0));
        let initializer = |index| {
            assert_ne!(index, 3, "planned initializer failure");
            DropValue(Shared::clone(&drops), 1)
        };
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| match owner {
            0 => drop(arena.alloc_slice_fill_with(5, initializer)),
            1 => drop(arena.alloc_slice_fill_with_box(5, initializer)),
            2 => drop(arena.alloc_slice_fill_with_rc(5, initializer)),
            _ => drop(arena.alloc_slice_fill_with_arc(5, initializer)),
        }));
        expect_error(result);
        assert_eq!(drops.load(AtomicOrdering::Relaxed), 3);
    }
    let drops = Shared::new(AtomicUsize::new(0));
    let boxed = arena.alloc_box(DropValue(Shared::clone(&drops), 1));
    let rc = arena.alloc_rc(DropValue(Shared::clone(&drops), 2));
    let arc = arena.alloc_arc(DropValue(Shared::clone(&drops), 4));
    let rc_clone = multitude::Rc::clone(&rc);
    let arc_clone = multitude::Arc::clone(&arc);
    drop(boxed);
    drop(rc);
    drop(arc);
    assert_eq!(drops.load(AtomicOrdering::Relaxed), 1);
    drop(rc_clone);
    assert_eq!(drops.load(AtomicOrdering::Relaxed), 3);
    drop(arc_clone);
    assert_eq!(drops.load(AtomicOrdering::Relaxed), 7);
}

#[test]
fn zeroed_and_uninitialized_storage() {
    let arena = if cfg!(miri) {
        Arena::builder().max_normal_alloc(4096).build()
    } else {
        Arena::new()
    };
    let mut scalar = arena.alloc_uninit::<u64>();
    assert_eq!(*scalar.write(0x1234_5678_9abc_def0), 0x1234_5678_9abc_def0);
    let lengths: &[usize] = if cfg!(miri) { &[0, 1, 7, 513] } else { &[0, 1, 7, 9000] };
    for &len in lengths {
        let refs = arena.alloc_zeroed_slice::<u64>(len);
        let boxed = arena.alloc_zeroed_slice_box::<u64>(len);
        let arc = arena.alloc_zeroed_slice_arc::<u64>(len);
        let rc = arena.alloc_zeroed_slice_rc::<u64>(len);
        let uninit = arena.alloc_uninit_slice::<u64>(len);
        let uninit_box = arena.alloc_uninit_slice_box::<u64>(len);
        let uninit_arc = arena.alloc_uninit_slice_arc::<u64>(len);
        let local_uninitialized = arena.alloc_uninit_slice_rc::<u64>(len);
        for slots in [&*uninit, &*uninit_box, &*uninit_arc, &*local_uninitialized] {
            assert_eq!(slots.len(), len);
        }
        for slots in [&*refs, &*boxed, &*arc, &*rc] {
            assert_eq!(slots.len(), len);
            if cfg!(miri) && len > 64 {
                for index in [0, len / 2, len - 1] {
                    // SAFETY: all slots were zero-filled; zero is a valid u64.
                    assert_eq!(unsafe { slots[index].assume_init() }, 0);
                }
            } else {
                for slot in slots {
                    // SAFETY: all slots were zero-filled; zero is a valid u64.
                    assert_eq!(unsafe { slot.assume_init() }, 0);
                }
            }
        }
    }
}

#[test]
fn comparisons_and_box_iterator_forwarding() {
    let arena = Arena::new();
    let first = arena.alloc(1_u8);
    let same = arena.alloc(1_u8);
    let last = arena.alloc(2_u8);
    assert_eq!(first.cmp(&same), Ordering::Equal);
    assert_eq!(last.cmp(&first), Ordering::Greater);
    let first: Cow<'_, str> = Cow::Borrowed("a");
    let same: Cow<'_, str> = Cow::Borrowed("a");
    let last: Cow<'_, str> = Cow::Borrowed("z");
    assert_eq!(first.cmp(&same), Ordering::Equal);
    assert_eq!(last.cmp(&first), Ordering::Greater);
    let mut iterator = arena.alloc_box(0..10);
    assert_eq!(iterator.nth_back(2), Some(7));
    assert_eq!(iterator.next(), Some(0));
    assert_eq!(iterator.nth_back(0), Some(6));
    assert_eq!(iterator.len(), 5);
}

#[test]
fn vector_mutations_drains_splices_and_zst() {
    let arena = Arena::new();
    let mut actual = arena.alloc_vec();
    let mut expected = Vec::new();
    for value in 0..40_u32 {
        actual.push(value);
        expected.push(value);
    }
    assert_eq!(AsRef::<[u32]>::as_ref(&actual), expected);
    actual.insert(0, 99);
    expected.insert(0, 99);
    actual.insert(17, 88);
    expected.insert(17, 88);
    assert_eq!(actual.remove(3), expected.remove(3));
    assert_eq!(actual.swap_remove(7), expected.swap_remove(7));
    actual.retain_mut(|value| {
        *value += 3;
        *value % 2 == 0
    });
    expected.retain_mut(|value| {
        *value += 3;
        *value % 2 == 0
    });
    assert_eq!(actual.as_slice(), expected);
    actual.extend_from_within(2..5);
    expected.extend_from_within(2..5);
    actual.resize_with(actual.len(), || panic!("same-length resize called initializer"));
    actual.resize(actual.len() + 3, 77);
    expected.resize(expected.len() + 3, 77);
    actual.dedup();
    expected.dedup();
    assert_eq!(actual.as_slice(), expected);
    for (start, end) in [(0, 0), (2, 5), (1, 1)] {
        let mut left = actual.drain(start..end);
        let mut right = expected.drain(start..end);
        assert_eq!(left.next(), right.next());
        assert_eq!(left.next_back(), right.next_back());
        drop(left);
        drop(right);
        assert_eq!(actual.as_slice(), expected);
    }
    let mut splice = actual.splice(1..3, [90, 91, 92, 93]);
    assert_eq!(
        format!("{splice:?}"),
        format!("{} {{ remaining: 2 }}", core::any::type_name_of_val(&splice))
    );
    assert_eq!(splice.next(), expected.get(1).copied());
    drop(splice);
    expected.splice(1..3, [90, 91, 92, 93]);
    assert_eq!(actual.as_slice(), expected);
    let tail = actual.split_off(3);
    let expected_tail = expected.split_off(3);
    assert_eq!(tail.as_slice(), expected_tail);
    assert_eq!(actual.as_slice(), expected);
    let boxed = tail.into_boxed_slice();
    assert_eq!(&*boxed, expected_tail);
    let mut zst = arena.alloc_vec::<()>();
    zst.extend([(); 5]);
    assert_eq!(zst.split_off(2).len(), 3);
    assert_eq!(zst.len(), 2);
    zst.resize_with(2, || panic!("equal-length resize called initializer"));
    zst.shrink_to_fit();
    assert_eq!(zst.len(), 2);
    let mut a = arena.alloc_vec();
    a.extend([1_u8, 2]);
    let mut b = arena.alloc_vec();
    b.extend([1_u8, 3]);
    assert_eq!(a.cmp(&a), Ordering::Equal);
    assert_eq!(b.cmp(&a), Ordering::Greater);
    let mut hint_text = arena.alloc_string();
    hint_text.push_str("a😀");
    let mut hint_drain = hint_text.drain(..);
    assert_eq!(hint_drain.size_hint(), (2, Some(5)));
    assert_eq!(hint_drain.next(), Some('a'));
    assert_eq!(hint_drain.size_hint(), (1, Some(4)));
    assert_eq!(hint_drain.next_back(), Some('😀'));
    assert_eq!(hint_drain.size_hint(), (0, Some(0)));
}

#[test]
fn string_unicode_editing_and_drain() {
    let arena = Arena::new();
    let mut actual = arena.alloc_string();
    let mut expected = String::new();
    actual.extend(['a', 'é', '😀', 'z']);
    expected.extend(['a', 'é', '😀', 'z']);
    actual.truncate(actual.len());
    assert_eq!(actual.as_str(), expected);
    actual.insert(1, '中');
    expected.insert(1, '中');
    actual.insert_str(0, "");
    actual.insert_str(0, "ß");
    expected.insert(0, 'ß');
    actual.retain(|ch| ch != 'é');
    expected.retain(|ch| ch != 'é');
    assert_eq!(actual.as_str(), expected);
    actual.replace_range(0..2, "Q");
    expected.replace_range(0..2, "Q");
    let mut left = actual.drain(1..5);
    let mut right = expected.drain(1..5);
    assert_eq!(format!("{left:?}"), "Drain { .. }");
    assert_eq!(left.next(), right.next());
    assert_eq!(left.next_back(), right.next_back());
    assert_eq!(left.next(), right.next());
    assert_eq!(left.next_back(), right.next_back());
    drop(left);
    drop(right);
    assert_eq!(actual.as_str(), expected);
    actual.push('\0');
    expected.push('\0');
    assert_eq!(actual.pop(), expected.pop());
    let tail = actual.split_off(1);
    let expected_tail = expected.split_off(1);
    assert_eq!(actual.as_str(), expected);
    assert_eq!(&*tail.into_rc_str(), expected_tail);
    let a = arena.alloc_string_from_utf8_lossy(b"same");
    let b = arena.alloc_string_from_utf8_lossy(b"z");
    assert_eq!(a.cmp(&a), Ordering::Equal);
    assert_eq!(b.cmp(&a), Ordering::Greater);
}

#[test]
fn builder_budgets_debug_and_resize_failures() {
    let debug = format!("{:?}", Arena::builder().max_normal_alloc(4096).byte_budget(123).with_capacity(512));
    assert_eq!(
        debug,
        "ArenaBuilder { max_normal_alloc: 4096, byte_budget: Some(123), capacity: 512 }"
    );
    let arena = Arena::builder_in(common::FailingAllocator::new(0))
        .with_capacity(0)
        .try_build()
        .unwrap();
    assert_eq!(format!("{arena:?}"), "Arena { .. }");
    expect_error(Arena::builder_in(common::FailingAllocator::new(0)).with_capacity(512).try_build());
    expect_error(Arena::builder().byte_budget(511).with_capacity(512).try_build());
    expect_error(arena.try_alloc(17_u64));
    let arena = Arena::builder().byte_budget(0).build();
    expect_error(arena.try_alloc_slice_copy([3_u64; 100]));
    let mut vec = arena.alloc_vec::<u64>();
    expect_error(vec.try_push(1));
    expect_error(vec.try_insert(0, 1));
    expect_error(vec.try_resize(3, 1));
    expect_error(vec.try_resize_with(3, || 1));
    expect_error(vec.try_extend_from_slice([1, 2]));
    assert_eq!(vec.len(), 0);
    let mut text = arena.alloc_string();
    expect_error(text.try_push('é'));
    expect_error(text.try_push_str("owned"));
    expect_error(text.try_insert(0, 'é'));
    expect_error(text.try_insert_str(0, "owned"));
    expect_error(text.try_replace_range(.., "owned"));
    assert!(text.is_empty());
    for threshold in [0, 4095, usize::MAX] {
        let result = std::panic::catch_unwind(|| drop(Arena::builder().max_normal_alloc(threshold).build()));
        expect_error(result);
    }
    for capacity in [1, 511] {
        let result = std::panic::catch_unwind(|| drop(Arena::builder().with_capacity(capacity).build()));
        expect_error(result);
    }
    let arena = Arena::new();
    let mut values = arena.alloc_vec::<u64>();
    values.push(1);
    expect_error(values.try_reserve(usize::MAX));
    expect_error(values.try_reserve_exact(usize::MAX));
    assert_eq!(values.as_slice(), &[1]);
    expect_error(arena.try_alloc_vec_with_capacity::<u64>(usize::MAX));
    expect_error(arena.try_alloc_uninit_slice::<u64>(usize::MAX));
    expect_error(arena.try_alloc_uninit_slice_box::<u64>(usize::MAX));
}

#[test]
fn local_references_survive_refill_and_retirement() {
    let tracker = common::TrackingAllocator::new();
    for family in 0..5 {
        let arena = Arena::builder_in(tracker.clone()).max_normal_alloc(4096).build();
        match family {
            0 => {
                let value = arena.alloc([17_u8; 128]);
                check_refill_retention(&arena, &*value);
            }
            1 => {
                let value = arena.alloc_slice_copy([17_u8; 128]);
                check_refill_retention(&arena, &value);
            }
            2 => {
                let value = arena.alloc_slice_fill_with(128, |_| 17_u8);
                check_refill_retention(&arena, &value);
            }
            3 => {
                if cfg!(miri) {
                    let value = arena.alloc_slice_copy([17_u8; 4200]);
                    check_refill_retention(&arena, &value);
                } else {
                    let value = arena.alloc_slice_copy([17_u8; 9000]);
                    check_refill_retention(&arena, &value);
                }
            }
            _ => {
                let value = arena.alloc_str("\u{11}".repeat(128));
                check_refill_retention(&arena, value.as_bytes());
            }
        }
    }
    assert_eq!(tracker.live_chunks(), 0);
    assert_eq!(tracker.live_bytes(), 0);
}

fn check_refill_retention(arena: &Arena<common::TrackingAllocator>, first: &[u8]) {
    let rounds = if cfg!(miri) { 6_u8 } else { 20_u8 };
    for marker in 0..rounds {
        let scratch = arena.alloc_slice_copy([marker; 1000]);
        assert_eq!(scratch[999], marker);
        if cfg!(miri) {
            assert_eq!(first[0], 17);
            assert_eq!(first[first.len() / 2], 17);
            assert_eq!(first[first.len() - 1], 17);
        } else {
            assert!(first.iter().all(|byte| *byte == 17));
        }
    }
}

#[test]
fn warm_chunk_budget_reservation_families() {
    for family in 0..17 {
        let arena = Arena::builder().byte_budget(512).with_capacity(512).build();
        match family {
            0 => assert_eq!(*arena.try_alloc(17_u64).unwrap(), 17),
            1 => assert_eq!(*arena.try_alloc_box(17_u64).unwrap(), 17),
            2 => assert_eq!(*arena.try_alloc_arc(17_u64).unwrap(), 17),
            3 => assert_eq!(*arena.try_alloc_rc(17_u64).unwrap(), 17),
            4 => assert_eq!(&*arena.try_alloc_slice_copy([17_u64, 18, 19]).unwrap(), &[17, 18, 19]),
            5 => assert_eq!(&*arena.try_alloc_slice_clone([17_u64, 18, 19]).unwrap(), &[17, 18, 19]),
            6 => assert_eq!(&*arena.try_alloc_slice_fill_with(3, |index| index + 17).unwrap(), &[17, 18, 19]),
            7 => assert_eq!(&*arena.try_alloc_slice_fill_iter([17_u64, 18, 19]).unwrap(), &[17, 18, 19]),
            8 => assert_eq!(&*arena.try_alloc_slice_copy_box([17_u64, 18, 19]).unwrap(), &[17, 18, 19]),
            9 => assert_eq!(&*arena.try_alloc_slice_copy_arc([17_u64, 18, 19]).unwrap(), &[17, 18, 19]),
            10 => assert_eq!(&*arena.try_alloc_slice_copy_rc([17_u64, 18, 19]).unwrap(), &[17, 18, 19]),
            11 => assert_eq!(&*arena.try_alloc_str_box("text").unwrap(), "text"),
            12 => assert_eq!(&*arena.try_alloc_str_arc("text").unwrap(), "text"),
            13 => assert_eq!(&*arena.try_alloc_str_rc("text").unwrap(), "text"),
            14 => {
                let mut values = arena.try_alloc_vec_with_capacity::<u64>(3).unwrap();
                values.extend([17, 18, 19]);
                assert_eq!(values.as_slice(), &[17, 18, 19]);
            }

            15 => {
                let mut values = arena.try_alloc_vec_with_capacity::<u128>(3).unwrap();
                values.extend([17, 18, 19]);
                assert_eq!(&*values.try_into_arc_slice().unwrap(), &[17, 18, 19]);
            }
            _ => assert_eq!(&*arena.try_alloc_str("text").unwrap(), "text"),
        }
    }
}

#[test]
fn failed_allocator_resize_preserves_old_block() {
    let arena = Arena::builder().byte_budget(512).with_capacity(512).build();
    let handle = &arena;
    let old = Layout::from_size_align(1, 1).unwrap();
    let oversized = Layout::from_size_align(9000, 1).unwrap();
    let ptr = handle.allocate(old).unwrap().cast::<u8>();
    // SAFETY: ptr owns one writable byte.
    unsafe { ptr.as_ptr().write(73) };
    // SAFETY: ptr owns old; the requested layout grows it. Failure retains ptr.
    expect_error(unsafe { handle.grow(ptr, old, oversized) });
    // SAFETY: the preceding failed grow retained ptr and its initialized byte.
    assert_eq!(unsafe { ptr.as_ptr().read() }, 73);
    // SAFETY: ptr still owns old; failure again retains that allocation.
    expect_error(unsafe { handle.grow_zeroed(ptr, old, oversized) });
    let unsupported_alignment = Layout::from_size_align(1, 32768).unwrap();
    // SAFETY: ptr owns old; the new layout requests the same size with stricter alignment.
    expect_error(unsafe { handle.shrink(ptr, old, unsupported_alignment) });
    // SAFETY: both failed resizes retained the original initialized byte.
    assert_eq!(unsafe { ptr.as_ptr().read() }, 73);
    // SAFETY: ptr still owns old because all resize attempts failed.
    unsafe { handle.deallocate(ptr, old) };
}

#[cfg(test)]
fn expect_error<T, E>(result: Result<T, E>) {
    let Err(_) = result else {
        panic!("the fixture requires this operation to return its injected error");
    };
    drop(result);
}

#[test]
fn empty_append_preserves_split_storage_capacities() {
    let arena = Arena::new();
    let mut values = arena.alloc_vec_with_capacity::<u8>(8);
    values.extend_from_slice([1, 2, 3, 4, 5, 6]);
    let mut tail = values.split_off(3);
    assert_eq!(tail.as_slice(), &[4, 5, 6]);
    tail.clear();
    assert_eq!(values.capacity(), 3);
    assert_eq!(tail.capacity(), 5);
    values.try_append(&mut tail).unwrap();
    assert_eq!(values.as_slice(), &[1, 2, 3]);
    assert_eq!(values.capacity(), 3);
    assert_eq!(tail.capacity(), 5);
    assert!(tail.is_empty());
}

#[test]
fn split_routing_preserves_empty_tail_and_zst_capacities() {
    let arena = Arena::new();
    let mut values = arena.alloc_vec_with_capacity::<u8>(8);
    values.extend_from_slice([1, 2, 3]);
    let tail = values.try_split_off(3).unwrap();
    assert_eq!(values.capacity(), 8);
    assert_eq!(values.as_slice(), &[1, 2, 3]);
    assert!(tail.is_empty());
    assert_eq!(tail.capacity(), 0);
    let mut single = arena.alloc_vec_with_capacity::<u8>(1);
    single.push(7);
    let tail = single.try_split_off(0).unwrap();
    assert_eq!(single.capacity(), 0);
    assert_eq!(tail.as_slice(), &[7]);
    let mut units = arena.alloc_vec::<()>();
    units.extend([(); 7]);
    let tail = units.try_split_off(2).unwrap();
    assert_eq!(units.len(), 2);
    assert_eq!(tail.len(), 5);
    assert_eq!(units.capacity(), usize::MAX);
    assert_eq!(tail.capacity(), usize::MAX);
}
