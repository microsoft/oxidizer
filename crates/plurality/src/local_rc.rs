// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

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

use crate::coerce::{self, Coercion};
use crate::common::impl_handle_common_unsized;
use crate::pool::{LocalCore, drop_and_free_val, refcount_ptr};
use crate::slot::{SlotCell, check_refcount_overflow};

/// A single-threaded shared owner of a value in a [`LocalPool`](crate::LocalPool).
///
/// `LocalRc` is `!Send + !Sync` and uses a non-atomic slot reference count.
/// Detached handles may outlive the pool on the same thread.
pub struct LocalRc<T: ?Sized, A: Allocator = Global> {
    slot: NonNull<T>,
    _marker: PhantomData<A>,
    _not_send_sync: PhantomData<alloc::rc::Rc<()>>,
}

impl<T: ?Sized + core::panic::RefUnwindSafe, A: Allocator + core::panic::RefUnwindSafe> core::panic::RefUnwindSafe for LocalRc<T, A> {}
impl<T: ?Sized + core::panic::RefUnwindSafe, A: Allocator + core::panic::RefUnwindSafe> core::panic::UnwindSafe for LocalRc<T, A> {}

impl<T, A: Allocator> LocalRc<T, A> {
    #[inline]
    pub(crate) fn from_slot(slot: NonNull<SlotCell<T, Cell<u32>>>) -> Self {
        Self {
            slot: slot.cast(),
            _marker: PhantomData,
            _not_send_sync: PhantomData,
        }
    }

    /// Erases this handle to an unsized value.
    #[must_use]
    pub fn unsize<U: ?Sized>(this: Self, coercion: Coercion<T, U, impl FnOnce(*const T) -> *const U>) -> LocalRc<U, A> {
        let value = coerce::unsize(this.slot, coercion);
        forget(this);
        LocalRc::from_value(value)
    }

    /// Erases a pinned handle while preserving its pinning guarantee.
    ///
    /// Pinning requires `A: 'static`.
    #[must_use]
    pub fn unsize_pin<U: ?Sized>(this: Pin<Self>, coercion: Coercion<T, U, impl FnOnce(*const T) -> *const U>) -> Pin<LocalRc<U, A>>
    where
        A: 'static,
    {
        // SAFETY: no ordinary handle escapes before the erased handle is pinned.
        // `A: 'static` guarantees the backing allocator cannot reclaim storage
        // while a forgotten handle retains its pool claim.
        unsafe {
            let owner = Pin::into_inner_unchecked(this);
            LocalRc::into_pin_fresh(Self::unsize(owner, coercion))
        }
    }
}

impl<T: ?Sized, A: Allocator> LocalRc<T, A> {
    #[inline]
    pub(crate) fn from_value(value: NonNull<T>) -> Self {
        Self {
            slot: value,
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
    #[expect(
        clippy::unnecessary_lazy_evaluations,
        reason = "creating an exclusive reference before the count is known would alias shared handles"
    )]
    pub fn get_mut(this: &mut Self) -> Option<&mut T> {
        // SAFETY: the slot is occupied while this handle is alive.
        let unique = unsafe { (*refcount_ptr::<T, Cell<u32>>(this.slot)).get() == 1 };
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
    pub(crate) fn write_value(&mut self, value: T) {
        // SAFETY: allocation APIs create a uniquely owned uninitialized slot.
        unsafe { self.slot.as_mut().write(value) };
    }

    /// Converts an initialized slot from `MaybeUninit<T>` to `T`.
    ///
    /// # Safety
    /// The value must be initialized, and `self` must be the sole owner of the
    /// allocation, including any type-erased handles. Unique ownership ensures
    /// no other handle can later reclaim the slot as an uninitialized value
    /// without running `T::drop`.
    #[must_use]
    pub unsafe fn assume_init(self) -> LocalRc<T, A> {
        let value = self.slot.cast();
        forget(self);
        LocalRc::from_value(value)
    }
}

impl<T: ?Sized, A: Allocator> Clone for LocalRc<T, A> {
    #[inline]
    fn clone(&self) -> Self {
        // SAFETY: LocalRc cannot leave its single thread.
        let count = unsafe { &*refcount_ptr::<T, Cell<u32>>(self.slot) };
        let old = count.get();
        check_refcount_overflow(old);
        count.set(old + 1);
        Self::from_value(self.slot)
    }
}

impl<T: ?Sized, A: Allocator> Deref for LocalRc<T, A> {
    type Target = T;

    #[inline]
    fn deref(&self) -> &T {
        // SAFETY: the slot is occupied while this handle lives.
        unsafe { self.slot.as_ref() }
    }
}

impl<T: ?Sized, A: Allocator> Drop for LocalRc<T, A> {
    #[inline]
    fn drop(&mut self) {
        // SAFETY: LocalRc cannot leave its single thread.
        let count = unsafe { &*refcount_ptr::<T, Cell<u32>>(self.slot) };
        let previous = count.get();
        if previous != 1 {
            count.set(previous - 1);
            return;
        }
        // SAFETY: this is the last handle and the value is initialized.
        unsafe { drop_and_free_val::<T, LocalCore>(self.slot) };
    }
}

impl_handle_common_unsized!(LocalRc);
