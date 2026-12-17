// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

// Parallel family: keep this wrapper in parity with `rc.rs` using the
// checklist in `docs/IMPLEMENTATION.md`, "Parallel-family parity matrix &
// maintenance checklist".

#![expect(
    clippy::multiple_unsafe_ops_per_block,
    reason = "slot reference-count recovery groups pointer recovery and the corresponding single-block count access"
)]

use core::cell::Cell;
use core::marker::PhantomData;
use core::mem::{MaybeUninit, forget};
use core::ops::Deref;
use core::pin::Pin;
use core::ptr::{NonNull, addr_eq};

use allocator_api2::alloc::{Allocator, Global};

use crate::common::impl_handle_common_unsized;
use crate::pool::{ErasedSlot, LocalCore, drop_and_free_val, refcount_ptr};
use crate::slot::{SlotCell, check_refcount_overflow};
use crate::{Coercion, coerce};

/// A shared owner allocated by a [`LocalPool`](crate::LocalPool) or
/// [`LocalMultiPool`](crate::LocalMultiPool).
///
/// `LocalRc` is `!Send + !Sync` and uses a non-atomic slot reference count.
/// Detached handles may outlive the pool on the same thread.
///
/// # Examples
///
/// ```
/// # extern crate alloc;
/// use alloc::rc::Rc;
/// use core::cell::RefCell;
///
/// use plurality::LocalPool;
///
/// let pool = LocalPool::new();
/// let value = pool.alloc_rc(Rc::new(RefCell::new(1)));
/// let clone = value.clone();
/// *clone.borrow_mut() = 2;
/// assert_eq!(*value.borrow(), 2);
/// ```
pub struct LocalRc<T: ?Sized, A: Allocator = Global> {
    /// Offset-zero payload address of the originating live, occupied local
    /// slot.
    ///
    /// That slot has an initialized `Cell<u32>` slot link at the
    /// geometry-defined offset. Unsizing may change pointer metadata, but it
    /// preserves the payload address and therefore this slot.
    slot: ErasedSlot<T, LocalCore>,
    _marker: PhantomData<A>,
    _not_send_sync: PhantomData<alloc::rc::Rc<()>>,
}

// The handle's count transition invokes no user code, and final-drop cleanup
// restores slot ownership while the allocator remains live. Shared payload and
// allocator observations must therefore be unwind safe across a caught panic.
impl<T: ?Sized + core::panic::RefUnwindSafe, A: Allocator + core::panic::RefUnwindSafe> core::panic::RefUnwindSafe for LocalRc<T, A> {}
impl<T: ?Sized + core::panic::RefUnwindSafe, A: Allocator + core::panic::RefUnwindSafe> core::panic::UnwindSafe for LocalRc<T, A> {}

impl<T, A: Allocator> LocalRc<T, A> {
    #[inline]
    /// Constructs a local shared claim from an occupied slot with count one.
    ///
    /// # Safety
    /// The slot must be live and initialized, its count must be one, and its
    /// detached pool claim must transfer exactly once with allocator type `A`.
    pub(crate) unsafe fn from_slot(slot: NonNull<SlotCell<T, Cell<u32>>>) -> Self {
        Self {
            // SAFETY: `from_slot` transfers the pool's initial local slot count
            // claim to this shared owner exactly once.
            slot: unsafe { ErasedSlot::from_value(slot.cast()) },
            _marker: PhantomData,
            _not_send_sync: PhantomData,
        }
    }

    /// Erases this handle to an unsized value.
    #[must_use]
    pub fn unsize<U: ?Sized>(this: Self, coercion: Coercion<T, U, impl FnOnce(*const T) -> *const U>) -> LocalRc<U, A> {
        let value = coerce::unsize(this.slot.as_non_null(), coercion);
        forget(this);
        // SAFETY: the coercion changes only metadata, and `forget` transfers
        // the one shared slot and detached pool claim.
        unsafe { LocalRc::from_value(value) }
    }

    /// Erases a pinned handle while preserving its pinning guarantee.
    ///
    /// Pinning requires `A: 'static`.
    #[must_use]
    pub fn unsize_pin<U: ?Sized>(this: Pin<Self>, coercion: Coercion<T, U, impl FnOnce(*const T) -> *const U>) -> Pin<LocalRc<U, A>>
    where
        A: 'static,
    {
        // SAFETY: `this` is already pinned, and `unsize` changes only pointer
        // metadata without moving or exposing the value. If the owner is
        // forgotten, its outstanding pool claim retains `PoolInner`, the
        // stored allocator (or `LocalMultiPool` layout clone), and the chunk,
        // preventing teardown. The `Allocator` contract guarantees the
        // still-allocated chunk remains valid. `A: 'static` separately excludes
        // allocator types with shorter-lived borrows.
        unsafe {
            let owner = Pin::into_inner_unchecked(this);
            Pin::new_unchecked(Self::unsize(owner, coercion))
        }
    }
}

impl<T: ?Sized, A: Allocator> LocalRc<T, A> {
    #[inline]
    /// Constructs a local shared claim from a transferred payload pointer.
    ///
    /// # Safety
    /// `value` must point into an occupied slot with a live claim for exactly
    /// one additional owner and preserve the originating allocator type.
    unsafe fn from_value(value: NonNull<T>) -> Self {
        Self {
            // SAFETY: the caller transfers a payload and local slot claim from
            // a pool that uses `LocalCore`.
            slot: unsafe { ErasedSlot::from_value(value) },
            _marker: PhantomData,
            _not_send_sync: PhantomData,
        }
    }

    /// Pins a newly constructed handle.
    ///
    /// # Safety
    /// No ordinary unpinned alias may exist.
    #[inline]
    pub(crate) unsafe fn into_pin_fresh(this: Self) -> Pin<Self>
    where
        A: 'static,
    {
        // SAFETY: required by the caller contract. A `'static` allocator cannot
        // be reclaimed while a forgotten pin retains its pool claim.
        unsafe { Pin::new_unchecked(this) }
    }

    /// Returns an exclusive reference when this is the only handle.
    #[must_use]
    pub fn get_mut(this: &mut Self) -> Option<&mut T> {
        // SAFETY: the field invariant makes this payload pointer recover the
        // initialized counter of the live occupied local slot. Thread
        // confinement permits `Cell` access.
        let unique = unsafe { (*refcount_ptr(this.slot)).get() == 1 };
        unique.then(|| {
            // SAFETY: count one proves exclusive ownership.
            unsafe { this.slot.as_mut() }
        })
    }

    /// Returns whether two handles identify the same allocation.
    #[must_use]
    pub fn ptr_eq(a: &Self, b: &Self) -> bool {
        addr_eq(a.slot.as_ptr(), b.slot.as_ptr())
    }
}

impl<T, A: Allocator> LocalRc<MaybeUninit<T>, A> {
    #[inline]
    /// Writes `value` into a uniquely owned uninitialized slot.
    ///
    /// # Safety
    ///
    /// The reference count must be one, and no clone or type-erased handle to
    /// this allocation may exist.
    pub(crate) unsafe fn write_value(&mut self, value: T) {
        // SAFETY: the caller guarantees sole ownership for exclusive access.
        unsafe { self.slot.as_mut().write(value) };
    }

    /// Converts an initialized slot from `MaybeUninit<T>` to `T`.
    ///
    /// If an unconverted `LocalRc<MaybeUninit<T>>` clone is the last handle to
    /// drop, `T`'s destructor does not run.
    ///
    /// # Safety
    /// The value must have been fully initialized before calling. If other
    /// `LocalRc` clones to this slot exist, they must observe an initialized
    /// value.
    #[must_use]
    pub unsafe fn assume_init(self) -> LocalRc<T, A> {
        let value = self.slot.as_non_null().cast();
        forget(self);
        // SAFETY: the caller initialized the value and `forget` transfers this
        // handle's one slot and detached pool claim.
        unsafe { LocalRc::from_value(value) }
    }
}

impl<T: ?Sized, A: Allocator> Clone for LocalRc<T, A> {
    #[inline]
    fn clone(&self) -> Self {
        // SAFETY: the field invariant recovers the initialized counter of this
        // live occupied local slot. `LocalRc` cannot leave its single thread,
        // so the `Cell` access is non-atomic.
        let count = unsafe { &*refcount_ptr(self.slot) };
        let old = count.get();
        check_refcount_overflow(old);
        count.set(old + 1);
        // SAFETY: the increment established the additional slot claim represented
        // by this clone and preserved the originating allocator type.
        unsafe { Self::from_value(self.slot.as_non_null()) }
    }
}

impl<T: ?Sized, A: Allocator> Deref for LocalRc<T, A> {
    type Target = T;

    #[inline]
    fn deref(&self) -> &T {
        // SAFETY: this handle keeps the slot live and initialized for the
        // borrow. Shared-handle API rules exclude a conflicting exclusive
        // reference while this `&self` borrow exists.
        unsafe { self.slot.as_ref() }
    }
}

impl<T: ?Sized, A: Allocator> Drop for LocalRc<T, A> {
    #[inline]
    fn drop(&mut self) {
        // SAFETY: the field invariant recovers the initialized counter of this
        // live occupied local slot. `LocalRc` cannot leave its single thread,
        // so the `Cell` access is non-atomic.
        let count = unsafe { &*refcount_ptr(self.slot) };
        let previous = count.get();
        if previous != 1 {
            count.set(previous - 1);
            return;
        }
        // SAFETY: this is the last handle and the value is initialized.
        unsafe { drop_and_free_val(self.slot) };
    }
}

impl_handle_common_unsized!(LocalRc);

#[cfg(all(test, not(loom)))]
#[test]
fn local_rc_clone_checks_the_actual_increment_at_the_overflow_boundary() {
    let pool = crate::LocalPool::<u32>::new();
    let value = pool.alloc_rc(17_u32);
    // SAFETY: this test is the sole owner and restores the artificial count
    // before the initialized slot's ordinary destructor can run.
    let count = unsafe { &*refcount_ptr(value.slot) };
    count.set(i32::MAX as u32);
    let requested = crate::test_hooks::abort_was_requested(|| drop(value.clone()));
    count.set(1);
    assert!(requested);
    assert_eq!(*value, 17);
}

/// Preserves the allocator lifetime requirement for pinned unsized local
/// owners.
///
/// ```compile_fail
/// use core::fmt::Debug;
/// use core::pin::Pin;
/// use allocator_api2::alloc::Global;
/// use plurality::{LocalPool, LocalRc, coerce};
///
/// let allocator = Global;
/// let pool = LocalPool::<u32>::builder().allocator(&allocator).build();
/// // `Pin::new` accepts the `Unpin` target without applying the allocator
/// // lifetime requirement; `unsize_pin` is the failure under test.
/// let pinned = Pin::new(pool.alloc_rc(1));
/// let _: Pin<LocalRc<dyn Debug, _>> = LocalRc::unsize_pin(pinned, coerce!(dyn Debug));
/// ```
#[cfg(doctest)]
#[doc(hidden)]
struct LocalRcPinRequiresStaticAllocator;
