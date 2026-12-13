// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use alloc::alloc::{Layout, alloc as system_alloc, dealloc as system_dealloc, handle_alloc_error as system_handle_alloc_error};
use alloc::collections::BTreeMap;
use core::cell::Cell;
use core::{ptr, slice};
use std::panic::{self, AssertUnwindSafe};
use std::sync::{Mutex, OnceLock};
use std::thread::{self, ThreadId};

const GUARD_BYTES: usize = 64;

std::thread_local! {
    static FAIL_NEXT: Cell<bool> = const { Cell::new(false) };
    static FAILED_LAYOUT: Cell<Option<Layout>> = const { Cell::new(None) };
    static EXPECTED_REALLOCATION: Cell<Option<(Layout, usize)>> = const { Cell::new(None) };
    static UNWIND_FAILURE: Cell<bool> = const { Cell::new(false) };
}

struct AllocationFailure(Layout);

pub(super) fn expect_allocation_failure<T>(expected: Layout, operation: impl FnOnce() -> T) {
    struct Reset;
    impl Drop for Reset {
        fn drop(&mut self) {
            FAIL_NEXT.set(false);
            FAILED_LAYOUT.set(None);
            UNWIND_FAILURE.set(false);
        }
    }
    let _reset = Reset;
    assert!(!UNWIND_FAILURE.replace(true), "failure expectation already armed");
    fail_next_allocation();
    let Err(failure) = panic::catch_unwind(AssertUnwindSafe(operation)) else {
        panic!("a failed allocation must reach its nonreturning error handler");
    };
    let failure = failure
        .downcast_ref::<AllocationFailure>()
        .expect("allocation failure must report its Layout, not an unrelated panic");
    assert_eq!(failure.0, expected, "report the intended allocation Layout");
}

fn fail_next_allocation() {
    assert!(!FAIL_NEXT.replace(true), "allocation failure already armed");
}

fn allocation_fails(layout: Layout) -> bool {
    if FAIL_NEXT.replace(false) {
        FAILED_LAYOUT.set(Some(layout));
        true
    } else {
        false
    }
}

pub(super) fn handle_alloc_error(layout: Layout) -> ! {
    if let Some(expected) = FAILED_LAYOUT.take() {
        assert_eq!(layout, expected, "report the allocation's exact failed Layout");
        if UNWIND_FAILURE.replace(false) {
            panic::panic_any(AllocationFailure(layout));
        }
    }
    system_handle_alloc_error(layout)
}

pub(super) fn expect_reallocation<T>(old: Layout, new_size: usize, operation: impl FnOnce() -> T) -> T {
    struct Reset;
    impl Drop for Reset {
        fn drop(&mut self) {
            EXPECTED_REALLOCATION.set(None);
        }
    }
    assert!(
        EXPECTED_REALLOCATION.replace(Some((old, new_size))).is_none(),
        "reallocation expectation already armed"
    );
    let _reset = Reset;
    let result = operation();
    assert!(EXPECTED_REALLOCATION.get().is_none(), "the reservation must actually reallocate");
    result
}

fn guard_pattern(pointer: *mut u8) -> [u8; size_of::<usize>()] {
    ((pointer as usize).wrapping_mul(0x9e37_79b9) ^ (usize::MAX / 255 * 0xa5)).to_ne_bytes()
}

#[derive(Clone, Copy)]
struct Allocation {
    requested: Layout,
    actual: Layout,
    owner: ThreadId,
}

fn allocations() -> &'static Mutex<BTreeMap<usize, Allocation>> {
    static LIVE: OnceLock<Mutex<BTreeMap<usize, Allocation>>> = OnceLock::new();
    LIVE.get_or_init(|| Mutex::new(BTreeMap::new()))
}

pub(super) fn live_allocations() -> (usize, usize) {
    let owner = thread::current().id();
    allocations()
        .lock()
        .expect("allocation registry")
        .values()
        .filter(|allocation| allocation.owner == owner)
        .fold((0, 0), |(count, bytes), allocation| {
            (count + 1, bytes + allocation.requested.size())
        })
}

fn padded(layout: Layout) -> Layout {
    Layout::from_size_align(layout.size().checked_add(GUARD_BYTES).expect("guard size"), layout.align()).expect("guarded allocation layout")
}

#[expect(
    clippy::multiple_unsafe_ops_per_block,
    reason = "grouped pointer and SIMD operations share a single verified safety precondition"
)]
unsafe fn check_guard(pointer: *mut u8, allocation: Allocation) {
    // SAFETY: the registry owns a live allocation with GUARD_BYTES of padding.
    let guard = unsafe { slice::from_raw_parts(pointer.add(allocation.requested.size()), GUARD_BYTES) };
    let pattern = guard_pattern(pointer);
    assert!(
        guard.iter().enumerate().all(|(i, &byte)| byte == pattern[i % pattern.len()]),
        "raw allocation overrun"
    );
}

#[expect(
    clippy::multiple_unsafe_ops_per_block,
    reason = "grouped pointer and SIMD operations share a single verified safety precondition"
)]
unsafe fn write_guard(pointer: *mut u8, layout: Layout) {
    let pattern = guard_pattern(pointer);
    for i in 0..GUARD_BYTES {
        // SAFETY: the caller allocated GUARD_BYTES beyond the requested layout.
        unsafe {
            pointer.add(layout.size() + i).write(pattern[i % pattern.len()]);
        };
    }
}

// These are ordinary Rust wrappers, not a GlobalAlloc implementation: contract
// assertions can unwind safely, and System's size-insensitive frees cannot hide
// an incorrect Layout. Padding catches small overruns before they corrupt a peer.
#[expect(
    clippy::multiple_unsafe_ops_per_block,
    reason = "grouped pointer and SIMD operations share a single verified safety precondition"
)]
pub(super) unsafe fn alloc(layout: Layout) -> *mut u8 {
    if allocation_fails(layout) {
        return ptr::null_mut();
    }
    let actual = padded(layout);
    // SAFETY: actual is a nonzero, validated layout.
    let pointer = unsafe { system_alloc(actual) };
    if !pointer.is_null() {
        // SAFETY: requested bytes and guard are within the actual allocation.
        unsafe {
            ptr::write_bytes(pointer, 0xcd, layout.size());
            write_guard(pointer, layout);
        }
        allocations().lock().expect("allocation registry").insert(
            pointer as usize,
            Allocation {
                requested: layout,
                actual,
                owner: thread::current().id(),
            },
        );
    }
    pointer
}

pub(super) unsafe fn dealloc(pointer: *mut u8, layout: Layout) {
    let allocation = allocations().lock().expect("allocation registry").get(&(pointer as usize)).copied();
    let Some(allocation) = allocation else {
        // SAFETY: untracked Vec storage retains the caller's allocator contract.
        unsafe { system_dealloc(pointer, layout) };
        return;
    };
    assert_eq!(layout, allocation.requested, "deallocation must use its allocation's Layout");
    // SAFETY: the registry proves this pointer and its guarded layout are live.
    unsafe {
        check_guard(pointer, allocation);
    }
    allocations().lock().expect("allocation registry").remove(&(pointer as usize));
    // SAFETY: the exclusively owned pointer was allocated with this actual layout.
    unsafe { system_dealloc(pointer, allocation.actual) };
}

#[expect(
    clippy::multiple_unsafe_ops_per_block,
    reason = "grouped pointer and SIMD operations share a single verified safety precondition"
)]
pub(super) unsafe fn realloc(pointer: *mut u8, layout: Layout, size: usize) -> *mut u8 {
    assert!(size > 0, "reallocation size must be nonzero");
    if let Some((expected_old, expected_size)) = EXPECTED_REALLOCATION.take() {
        assert_eq!(layout, expected_old, "reallocate using the actual old Layout");
        assert_eq!(size, expected_size, "reallocate the intended number of bytes");
    }
    if allocation_fails(Layout::from_size_align(size, layout.align()).expect("new layout")) {
        return ptr::null_mut();
    }
    let allocation = allocations().lock().expect("allocation registry").get(&(pointer as usize)).copied();
    let Some(allocation) = allocation else {
        let replacement_layout = Layout::from_size_align(size, layout.align()).expect("new allocation layout");
        // SAFETY: the new nonzero layout is valid; the old allocation remains live.
        let replacement = unsafe { system_alloc(replacement_layout) };
        if !replacement.is_null() {
            // SAFETY: both allocations are live and disjoint; their common prefix is readable.
            unsafe {
                ptr::copy_nonoverlapping(pointer, replacement, layout.size().min(size));
                system_dealloc(pointer, layout);
            }
        }
        return replacement;
    };
    assert_eq!(layout, allocation.requested, "reallocation must use its allocation's Layout");
    let requested = Layout::from_size_align(size, layout.align()).expect("new allocation layout");
    let actual = padded(requested);
    // SAFETY: the registry proves the pointer and guarded layout are live.
    unsafe { check_guard(pointer, allocation) };
    let mut live = allocations().lock().expect("allocation registry");
    // SAFETY: the old allocation remains live, forcing a distinct replacement.
    let replacement = unsafe { system_alloc(actual) };
    if !replacement.is_null() {
        // SAFETY: the new allocation contains the requested bytes and guard.
        unsafe {
            ptr::copy_nonoverlapping(pointer, replacement, layout.size().min(size));
            if size > layout.size() {
                ptr::write_bytes(replacement.add(layout.size()), 0xcd, size - layout.size());
            }
            write_guard(replacement, requested);
        }
        live.remove(&(pointer as usize));
        // SAFETY: the old owner was removed before freeing its exact allocation.
        unsafe { system_dealloc(pointer, allocation.actual) };
        live.insert(
            replacement as usize,
            Allocation {
                requested,
                actual,
                owner: allocation.owner,
            },
        );
    }
    replacement
}

#[test]
#[expect(
    clippy::multiple_unsafe_ops_per_block,
    reason = "grouped pointer and SIMD operations share a single verified safety precondition"
)]
fn reallocating_moves_the_owner_and_preserves_the_initialized_prefix() {
    let old = Layout::array::<u8>(8).unwrap();
    let new = Layout::array::<u8>(16).unwrap();
    // SAFETY: both layouts are valid and the prefix is initialized before moving.
    unsafe {
        let pointer = alloc(old);
        assert!(!pointer.is_null());
        pointer.copy_from_nonoverlapping(b"original".as_ptr(), old.size());
        let replacement = realloc(pointer, old, new.size());
        assert!(!replacement.is_null());
        assert_ne!(replacement, pointer);
        assert_eq!(slice::from_raw_parts(replacement, 8), b"original");
        dealloc(replacement, new);
    }
}

#[test]
#[expect(
    clippy::multiple_unsafe_ops_per_block,
    reason = "grouped pointer and SIMD operations share a single verified safety precondition"
)]
fn copying_another_allocations_padding_does_not_hide_an_overrun() {
    let layout = Layout::new::<usize>();
    // SAFETY: the observer pads both allocations by GUARD_BYTES.
    unsafe {
        let source = alloc(layout);
        let destination = alloc(layout);
        assert!(!source.is_null() && !destination.is_null());
        let allocation = *allocations()
            .lock()
            .expect("allocation registry")
            .get(&(destination as usize))
            .expect("tracked destination");
        ptr::copy_nonoverlapping(source.add(layout.size()), destination.add(layout.size()), size_of::<usize>());
        assert!(panic::catch_unwind(|| check_guard(destination, allocation)).is_err());
        write_guard(destination, layout);
        dealloc(destination, layout);
        dealloc(source, layout);
    }
}
