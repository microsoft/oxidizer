// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use core::cell::Cell;
use core::marker::PhantomData;
use core::mem::{MaybeUninit, forget};
use core::ops::{Deref, DerefMut};
use core::ptr::NonNull;

use allocator_api2::alloc::{Allocator, Global};

use crate::common::{impl_handle_common, impl_handle_mut};
use crate::local_pool::LocalPool;
use crate::pool::{LocalCore, drop_and_free_local};
use crate::slot::SlotCell;

/// A unique, owning handle that borrows a [`LocalPool`](crate::LocalPool).
///
/// `LocalAlloc` is the cheapest handle: because its `'pool` lifetime statically proves
/// the pool outlives it, allocating and freeing skip the pool's reference count
/// entirely. The trade-off is that it is `!Send` and cannot outlive the pool or
/// be stored in `'static` data — use [`LocalBox`](crate::LocalBox) for that.
///
/// Derefs to `&T`/`&mut T`; dropping it runs `T`'s destructor and returns the
/// slot to the pool.
///
/// `LocalAlloc` cannot be pinned because forgetting it may end the pool borrow
/// without keeping the backing storage alive.
pub struct LocalAlloc<'pool, T, A: Allocator = Global> {
    slot: NonNull<SlotCell<T, Cell<u32>>>,
    // Ties the handle to the pool borrow (so it can't outlive the pool) and, via
    // `&LocalPool` being `!Send`/`!Sync`, keeps the handle on one thread.
    _pool: PhantomData<&'pool LocalPool<T, A>>,
    _not_send_sync: PhantomData<alloc::rc::Rc<()>>,
}

// `LocalAlloc` semantically owns its slot and exposes no path to the pool or its
// allocator; `_pool` only carries the borrow lifetime and thread affinity.
// Dropping the handle destroys `T` and returns the slot without
// accessing `A`, so its unwind contracts depend only on `T`. Borrowing it
// mutably still produces `&mut LocalAlloc`, which remains `!UnwindSafe`.
impl<T: core::panic::RefUnwindSafe, A: Allocator> core::panic::RefUnwindSafe for LocalAlloc<'_, T, A> {}
impl<T: core::panic::UnwindSafe, A: Allocator> core::panic::UnwindSafe for LocalAlloc<'_, T, A> {}

impl<T, A: Allocator> LocalAlloc<'_, T, A> {
    #[inline]
    pub(crate) fn from_slot(slot: NonNull<SlotCell<T, Cell<u32>>>) -> Self {
        Self {
            slot,
            _pool: PhantomData,
            _not_send_sync: PhantomData,
        }
    }
}

impl<'pool, T, A: Allocator> LocalAlloc<'pool, MaybeUninit<T>, A> {
    /// Converts an uninitialized handle into an initialized one.
    ///
    /// # Safety
    /// The value must have been fully initialized before calling.
    #[must_use]
    pub unsafe fn assume_init(self) -> LocalAlloc<'pool, T, A> {
        let slot = self.slot.cast::<SlotCell<T, Cell<u32>>>();
        // Don't run the uninit handle's destructor; transfer the slot as-is.
        forget(self);
        LocalAlloc::<T, A>::from_slot(slot)
    }
}

impl<T, A: Allocator> Deref for LocalAlloc<'_, T, A> {
    type Target = T;

    #[inline]
    fn deref(&self) -> &T {
        // SAFETY: the slot is occupied for as long as this `LocalAlloc` is alive.
        unsafe { SlotCell::value_ref(self.slot) }
    }
}

impl<T, A: Allocator> DerefMut for LocalAlloc<'_, T, A> {
    #[inline]
    fn deref_mut(&mut self) -> &mut T {
        // SAFETY: this `LocalAlloc` is the unique owner of the occupied slot.
        unsafe { SlotCell::value_mut(self.slot) }
    }
}

impl<T, A: Allocator> Drop for LocalAlloc<'_, T, A> {
    #[inline]
    fn drop(&mut self) {
        // SAFETY: unique owner of the occupied slot. No `pool_refcount` work —
        // the `'pool` borrow proves the pool is alive.
        unsafe { drop_and_free_local::<T, LocalCore>(self.slot) };
    }
}

impl_handle_common!(LocalAlloc, 'pool);
impl_handle_mut!(LocalAlloc, 'pool);
