// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use core::marker::PhantomData;
use core::mem::{MaybeUninit, forget};
use core::ops::{Deref, DerefMut};
use core::ptr::NonNull;

use allocator_api2::alloc::{Allocator, Global};

use crate::Pool;
use crate::common::{impl_handle_common, impl_handle_mut};
use crate::pool::drop_and_free_borrowed;
use crate::slot::SlotCell;

/// A unique, owning handle that borrows its originating [`Pool`] or [`MultiPool`](crate::MultiPool).
///
/// Its lifetime keeps the originating pool alive. Allocation and reclamation
/// therefore skip pool-reference updates. The handle is `!Send`, cannot outlive
/// that pool, and cannot be stored in `'static` data — use [`Box`](crate::Box)
/// for detached storage.
///
/// Derefs to `&T`/`&mut T`; dropping it runs `T`'s destructor and returns the
/// slot to the pool.
///
/// `Alloc` cannot be pinned because forgetting it may end the pool borrow
/// without keeping the backing storage alive.
pub struct Alloc<'pool, T, A: Allocator = Global> {
    slot: NonNull<SlotCell<T>>,
    // The `Pool` reference models the originating `Pool` or `MultiPool` borrow:
    // it prevents outliving either owner and keeps this handle on one thread.
    _pool: PhantomData<&'pool Pool<T, A>>,
}

// `Alloc` semantically owns its slot and exposes no path to the pool or its
// allocator; `_pool` only carries the borrow lifetime and thread affinity.
// Dropping the handle destroys `T` and atomically returns the slot without
// accessing `A`, so its unwind contracts depend only on `T`. Borrowing it
// mutably still produces `&mut Alloc`, which remains `!UnwindSafe`.
impl<T: core::panic::RefUnwindSafe, A: Allocator> core::panic::RefUnwindSafe for Alloc<'_, T, A> {}
impl<T: core::panic::UnwindSafe, A: Allocator> core::panic::UnwindSafe for Alloc<'_, T, A> {}

impl<T, A: Allocator> Alloc<'_, T, A> {
    /// Constructs a borrowed owner from a claimed slot.
    ///
    /// # Safety
    /// `slot` must be the address of a live, exclusively claimed occupied
    /// slot, initialized for `T`, whose value is laid out for this handle.
    /// Its ownership must transfer exactly once, and the returned lifetime must
    /// be covered by a valid borrow of the originating pool. `Alloc` claims no
    /// pool reference.
    #[inline]
    pub(crate) unsafe fn from_slot(slot: NonNull<SlotCell<T>>) -> Self {
        Self { slot, _pool: PhantomData }
    }
}

impl<'pool, T, A: Allocator> Alloc<'pool, MaybeUninit<T>, A> {
    /// Converts an uninitialized handle into an initialized one.
    ///
    /// # Safety
    /// The value must have been fully initialized before calling.
    #[must_use]
    pub unsafe fn assume_init(self) -> Alloc<'pool, T, A> {
        let slot = self.slot.cast::<SlotCell<T>>();
        // Don't run the uninit handle's destructor; transfer the slot as-is.
        forget(self);
        // SAFETY: the caller initialized the value, and `forget` transfers
        // this handle's exclusive claimed slot under the existing pool borrow.
        unsafe { Alloc::from_slot(slot) }
    }
}

impl<T, A: Allocator> Deref for Alloc<'_, T, A> {
    type Target = T;

    #[inline]
    fn deref(&self) -> &T {
        // SAFETY: the slot is occupied for as long as this `Alloc` is alive.
        unsafe { SlotCell::value_ref(self.slot) }
    }
}

impl<T, A: Allocator> DerefMut for Alloc<'_, T, A> {
    #[inline]
    fn deref_mut(&mut self) -> &mut T {
        // SAFETY: this `Alloc` is the unique owner of the occupied slot.
        unsafe { SlotCell::value_mut(self.slot) }
    }
}

impl<T, A: Allocator> Drop for Alloc<'_, T, A> {
    #[inline]
    fn drop(&mut self) {
        // SAFETY: unique owner of the occupied slot. No `pool_refcount` work —
        // the `'pool` borrow proves the pool is alive.
        unsafe { drop_and_free_borrowed::<T>(self.slot) };
    }
}

impl_handle_common!(Alloc, 'pool);
impl_handle_mut!(Alloc, 'pool);
