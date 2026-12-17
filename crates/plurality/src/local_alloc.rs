// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

// Parallel family: keep this wrapper in parity with `alloced.rs` using the
// checklist in `docs/IMPLEMENTATION.md`, "Parallel-family parity matrix &
// maintenance checklist".

use core::cell::Cell;
use core::marker::PhantomData;
use core::mem::{MaybeUninit, forget};
use core::ops::{Deref, DerefMut};
use core::ptr::NonNull;

use allocator_api2::alloc::{Allocator, Global};

use crate::LocalPool;
use crate::common::{impl_handle_common, impl_handle_mut};
use crate::pool::{LocalCore, drop_and_free_borrowed};
use crate::slot::SlotCell;

/// A unique owner that borrows the originating [`LocalPool`](crate::LocalPool)
/// or [`LocalMultiPool`](crate::LocalMultiPool).
///
/// Its borrow keeps the originating pool alive. Allocation and reclamation
/// therefore skip pool-claim updates, but the handle is `!Send`, cannot
/// outlive the pool, and cannot be stored in `'static` data. Use
/// [`LocalBox`](crate::LocalBox) for a detached owner.
///
/// Derefs to `&T`/`&mut T`; dropping it runs `T`'s destructor and returns the
/// slot to the pool.
///
/// `LocalAlloc` cannot be pinned because forgetting it may end the pool borrow
/// without keeping the backing storage alive.
///
/// # Examples
///
/// ```
/// use plurality::LocalPool;
///
/// let pool = LocalPool::new();
/// {
///     let mut value = pool.alloc(String::from("thread"));
///     value.push_str("-local");
///     assert_eq!(&*value, "thread-local");
/// }
/// ```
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
    /// Constructs a borrowed local owner from a claimed occupied slot.
    ///
    /// # Safety
    /// The slot must be live, initialized, exclusively owned, and transferred
    /// exactly once under a valid borrow of its originating local pool.
    pub(crate) unsafe fn from_slot(slot: NonNull<SlotCell<T, Cell<u32>>>) -> Self {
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
        // SAFETY: the caller initialized the value, and `forget` transfers the
        // handle's exclusive slot claim under the same local pool borrow.
        unsafe { LocalAlloc::<T, A>::from_slot(slot) }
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
        unsafe { drop_and_free_borrowed::<T, LocalCore>(self.slot) };
    }
}

impl_handle_common!(LocalAlloc, 'pool);
impl_handle_mut!(LocalAlloc, 'pool);
