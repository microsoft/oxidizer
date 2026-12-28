// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

#![expect(
    clippy::multiple_unsafe_ops_per_block,
    reason = "pointer-recovery and slot-lifecycle paths group tightly-coupled unsafe operations under a single documented safety invariant; one block per operation would duplicate that invariant and obscure it"
)]

use core::cell::UnsafeCell;
use core::mem::MaybeUninit;
use core::ptr::{NonNull, drop_in_place};

/// Free-list end-of-chain sentinel; the highest valid slot index is therefore
/// `u32::MAX - 1`.
pub(crate) const FREE_END: u32 = u32::MAX;

/// Largest pool whose live-allocation count plus the pool owner fits in
/// `AtomicUsize`, while every slot still has a non-sentinel `u32` index.
#[cfg(target_pointer_width = "64")]
pub(crate) const MAX_POOL_SLOTS: u64 = FREE_END as u64;

/// On narrow-pointer targets, the pool lifetime refcount is the tighter bound.
#[cfg(not(target_pointer_width = "64"))]
pub(crate) const MAX_POOL_SLOTS: u64 = (usize::MAX as u64).saturating_sub(1);

/// Largest chunk size a caller may request.
///
/// Chunk sizes are rounded up to a power of two, and this is the greatest
/// `u32` whose next power of two is still representable in `u32`.
pub(crate) const MAX_CHUNK_SIZE_SLOTS: u32 = 1 << 31;

/// Refcount overflow guard, mirroring `alloc::sync::Arc`.
const MAX_REFCOUNT: u32 = i32::MAX as u32;

/// Aborts before the refcount exceeds [`MAX_REFCOUNT`].
#[inline]
pub(crate) fn check_refcount_overflow(old: u32) {
    if old >= MAX_REFCOUNT {
        abort();
    }
}

/// Aborts on overflow via a double panic, including in `no_std`.
#[cold]
#[inline(never)]
#[cfg_attr(coverage_nightly, coverage(off))]
#[expect(clippy::panic, reason = "deliberate double-panic to abort on refcount overflow in no_std")]
fn abort() -> ! {
    #[cfg(all(test, not(loom)))]
    crate::test_hooks::intercept_abort();
    let _bomb = RefcountOverflowBomb;
    panic!("plurality: refcount overflow");
}

struct RefcountOverflowBomb;

impl Drop for RefcountOverflowBomb {
    #[expect(clippy::panic, reason = "a second panic deliberately aborts on refcount overflow in no_std")]
    fn drop(&mut self) {
        panic!("plurality: refcount overflow");
    }
}

#[cfg(all(test, not(loom)))]
mod refcount_overflow_tests {
    extern crate std;

    use super::*;

    #[test]
    fn overflow_policy_aborts_at_the_exact_refcount_boundary() {
        assert!(!crate::test_hooks::abort_was_requested(|| check_refcount_overflow(
            MAX_REFCOUNT - 1
        )));
        assert!(crate::test_hooks::abort_was_requested(|| check_refcount_overflow(MAX_REFCOUNT)));
        assert!(crate::test_hooks::abort_was_requested(|| check_refcount_overflow(MAX_REFCOUNT + 1)));
    }

    #[test]
    fn overflow_bomb_destructor_panics_before_any_unwinding_is_started() {
        let payload = std::panic::catch_unwind(|| drop(RefcountOverflowBomb)).unwrap_err();
        assert_eq!(payload.downcast_ref::<&str>(), Some(&"plurality: refcount overflow"));
    }
}

/// A single slot in a chunk: storage for one `T`, a core-selected reference
/// count that doubles as the free-list link when the slot is free, and the
/// slot's immutable in-chunk index.
#[repr(C)]
pub(crate) struct SlotCell<T, S> {
    /// The value. Initialized only while the slot is occupied.
    pub(crate) value: UnsafeCell<MaybeUninit<T>>,
    /// State-dependent slot-link word.
    ///
    /// While occupied, shared owners (`Arc`, `Rc`, and `LocalRc`) keep a count
    /// of at least one. Unique-owner handles do not read or initialize this
    /// word; they leave the stale free-list value until `push_free` replaces
    /// it. While free, the word stores the next global free-list index or
    /// [`FREE_END`].
    ///
    /// `S` selects storage, not access semantics. Atomic cores store
    /// `AtomicU32`; their free-list and `Arc` paths use atomic operations.
    /// `Rc` uses `AtomicU32`'s plain pointer in production because `Rc` cannot
    /// cross threads, and uses relaxed atomics under Loom. Local cores store
    /// `Cell<u32>`, and their `LocalRc` and free-list paths use `Cell` access.
    pub(crate) refcount: S,
    /// Immutable in-chunk index (`0..N`), written once at chunk init. Drives the
    /// pointer-to-chunk-header recovery in [`crate::chunk`].
    pub(crate) index: u32,
}

/// Value accessors centralizing the raw-pointer access into the slot's
/// `UnsafeCell<MaybeUninit<T>>`, so every handle shares one audited `unsafe`
/// body.
impl<T, S> SlotCell<T, S> {
    /// Borrows the contained value.
    ///
    /// # Safety
    /// The slot must be occupied and its value initialized, and the borrow must
    /// respect Rust's aliasing rules for its returned lifetime.
    #[inline]
    pub(crate) unsafe fn value_ref<'a>(slot: NonNull<Self>) -> &'a T {
        // SAFETY: caller guarantees an occupied, initialized slot.
        unsafe { &*(*(*slot.as_ptr()).value.get()).as_ptr() }
    }

    /// Exclusively borrows the contained value.
    ///
    /// # Safety
    /// The slot must be occupied and initialized, and the caller must hold
    /// exclusive access to it for the returned lifetime.
    #[inline]
    pub(crate) unsafe fn value_mut<'a>(slot: NonNull<Self>) -> &'a mut T {
        // SAFETY: caller guarantees exclusive access to an initialized slot.
        unsafe { &mut *(*(*slot.as_ptr()).value.get()).as_mut_ptr() }
    }

    /// Writes a value into a freshly popped (exclusively owned) slot.
    ///
    /// # Safety
    /// The slot must have just been popped off the free list, so its value
    /// storage is logically uninitialized and exclusively owned.
    #[inline]
    pub(crate) unsafe fn write_value(slot: NonNull<Self>, value: T) {
        // SAFETY: caller guarantees exclusive ownership of an uninitialized slot.
        unsafe { (*(*slot.as_ptr()).value.get()).write(value) };
    }

    /// Runs the contained value's destructor in place.
    ///
    /// # Safety
    /// The slot must be occupied and initialized, and its value must not be
    /// accessed afterwards.
    #[inline]
    pub(crate) unsafe fn drop_value(slot: NonNull<Self>) {
        // SAFETY: caller guarantees an occupied, initialized slot dropped once.
        unsafe {
            drop_in_place((*(*slot.as_ptr()).value.get()).as_mut_ptr());
        };
    }
}
