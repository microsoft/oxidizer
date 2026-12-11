// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

#![expect(
    clippy::multiple_unsafe_ops_per_block,
    reason = "pointer-recovery and slot-lifecycle paths group tightly-coupled unsafe operations under a single documented safety invariant; one block per operation would duplicate that invariant and obscure it"
)]

use core::cell::Cell;
use core::marker::PhantomData;
use core::mem::{MaybeUninit, forget};
use core::ops::{Deref, DerefMut};
use core::pin::Pin;
use core::ptr::NonNull;

use allocator_api2::alloc::{Allocator, Global};

use crate::coerce::{self, Coercion};
use crate::common::{impl_handle_common_unsized, impl_handle_mut_unsized};
use crate::pool::{LocalCore, drop_and_free_val};
use crate::slot::SlotCell;

/// A unique single-threaded owner of a value in a [`LocalPool`](crate::LocalPool).
///
/// `LocalBox` is `!Send + !Sync` and can outlive the pool on the same thread.
///
/// Derefs to `&T`/`&mut T`; dropping it runs `T`'s destructor and returns the
/// slot to the pool. `LocalBox` may outlive the `LocalPool` handle.
///
/// `LocalBox` is generic over `T: ?Sized`, so it can own an unsized value — a trait
/// object (`LocalBox<dyn Trait>`) or a slice (`LocalBox<[U]>`) — obtained from a sized
/// `LocalBox` via [`LocalBox::unsize`]. A `LocalBox` of a `Sized` `T` is exactly **one pointer
/// wide**; the unsized forms carry the extra pointer metadata (vtable or length)
/// just like [`alloc::boxed::Box`], and the slot's bookkeeping is recovered from
/// the value's runtime size and alignment on drop.
pub struct LocalBox<T: ?Sized, A: Allocator = Global> {
    /// Pointer to the **value** (field 0 of its `SlotCell<T>`). The value never
    /// moves, so this is stable. For a `Sized` `T` this is one word; for an
    /// unsized `T` it is a fat pointer. The free path recovers the slot's
    /// bookkeeping from the value's size/align.
    slot: NonNull<T>,
    _marker: PhantomData<A>,
    _not_send_sync: PhantomData<alloc::rc::Rc<()>>,
}

// The pointee is uniquely owned, while the allocator may be shared with the
// pool and other detached handles.
impl<T: ?Sized + core::panic::RefUnwindSafe, A: Allocator + core::panic::RefUnwindSafe> core::panic::RefUnwindSafe for LocalBox<T, A> {}
impl<T: ?Sized + core::panic::UnwindSafe, A: Allocator + core::panic::RefUnwindSafe> core::panic::UnwindSafe for LocalBox<T, A> {}

impl<T, A: Allocator> LocalBox<T, A> {
    #[inline]
    pub(crate) fn from_slot(slot: NonNull<SlotCell<T, Cell<u32>>>) -> Self {
        Self {
            // The value is field 0 of `SlotCell<T>`, so its address is the slot
            // address.
            slot: slot.cast::<T>(),
            _marker: PhantomData,
            _not_send_sync: PhantomData,
        }
    }

    /// Erases a `LocalBox<T>` into a `LocalBox<U>` for an unsized `U` (e.g. `dyn Trait` or
    /// a slice), keeping the value in its pool slot.
    ///
    /// The [`Coercion`] token proves that `T` can be unsized to `U` while
    /// preserving the value's address and provenance. Use the [`coerce!`](crate::coerce!)
    /// macro for arbitrary trait objects or a provided constructor such as
    /// [`Coercion::to_slice`].
    ///
    /// ```
    /// use core::fmt::Debug;
    ///
    /// use plurality::{LocalBox, LocalPool, coerce};
    ///
    /// let pool = LocalPool::<u32>::new();
    /// let b = pool.alloc_box(7u32);
    /// let dyn_b: LocalBox<dyn Debug> = LocalBox::unsize::<dyn Debug>(b, coerce!(dyn Debug));
    /// assert_eq!(format!("{dyn_b:?}"), "7");
    /// ```
    ///
    /// The returned `LocalBox<U>` owns the same slot; dropping it runs `T`'s
    /// destructor (through `U`'s metadata) and returns the slot to the pool.
    ///
    /// A coercion token operates on the raw value pointer so the slot's full
    /// provenance is retained for reclamation.
    #[must_use]
    pub fn unsize<U: ?Sized>(this: Self, coercion: Coercion<T, U, impl FnOnce(*const T) -> *const U>) -> LocalBox<U, A> {
        let value = coerce::unsize(this.slot, coercion);
        // The returned box inherits ownership of the same slot.
        forget(this);
        LocalBox::from_value(value)
    }
}

impl<T: ?Sized, A: Allocator> LocalBox<T, A> {
    #[inline]
    pub(crate) fn from_value(value: NonNull<T>) -> Self {
        Self {
            slot: value,
            _marker: PhantomData,
            _not_send_sync: PhantomData,
        }
    }

    /// Converts this unique owner into a pinned owner.
    #[must_use]
    #[inline]
    pub fn into_pin(this: Self) -> Pin<Self>
    where
        A: 'static,
    {
        // SAFETY: the uniquely owned value remains in its occupied pool slot
        // until it is dropped. Forgetting the owner leaks rather than reuses it.
        unsafe { Pin::new_unchecked(this) }
    }

    /// Consumes the handle and returns the raw value pointer **without** freeing
    /// the slot, leaving the value alive and the slot occupied.
    ///
    /// This is the escape hatch for manual lifetime management (mirroring
    /// [`alloc::boxed::Box::into_raw`]): ownership of the slot is transferred to
    /// the returned pointer. The value is not dropped and the slot is not
    /// returned to the pool until the pointer is handed back to
    /// [`from_raw`](Self::from_raw). The pointer stays valid and stable (the
    /// value never moves) until then.
    #[must_use]
    #[inline]
    pub fn into_raw(this: Self) -> NonNull<T> {
        let ptr = this.slot;
        // Suppress the drop so the slot stays occupied; the caller now owns it.
        forget(this);
        ptr
    }

    /// Reconstructs a `LocalBox` from a pointer produced by [`into_raw`](Self::into_raw),
    /// taking back ownership of the slot.
    ///
    /// # Safety
    /// `ptr` must be the exact pointer returned by [`into_raw`](Self::into_raw),
    /// including unchanged metadata for a slice or trait object, and the
    /// reconstructed `LocalBox` must use the same allocator type `A` as the
    /// original. This function must run on the originating thread that created
    /// the pool or handle. The original backing storage and initialized value
    /// must still be valid. The pointer must be passed to `from_raw` **exactly
    /// once**. After this call the reconstructed `LocalBox` owns the slot;
    /// dropping it runs the value's destructor and returns the slot to the pool.
    #[must_use]
    #[inline]
    pub unsafe fn from_raw(ptr: NonNull<T>) -> Self {
        Self::from_value(ptr)
    }

    /// Borrows the owned value as a [`Pin<&mut T>`].
    ///
    /// The value's address is fixed and mutable access that could move a
    /// `!Unpin` value is unavailable. This is useful for repeatedly polling a
    /// pooled `Future` without consuming the handle.
    #[must_use]
    #[inline]
    pub fn as_pin_mut(&mut self) -> Pin<&mut T>
    where
        A: 'static,
    {
        // SAFETY: the slot is uniquely owned and stable, and `DerefMut`/`AsMut`
        // are implemented only when `T: Unpin`.
        unsafe { Pin::new_unchecked(self.slot.as_mut()) }
    }
}

impl<T: ?Sized, A: Allocator + 'static> From<LocalBox<T, A>> for Pin<LocalBox<T, A>> {
    #[inline]
    fn from(handle: LocalBox<T, A>) -> Self {
        LocalBox::into_pin(handle)
    }
}

impl<T, A: Allocator> LocalBox<MaybeUninit<T>, A> {
    #[inline]
    pub(crate) fn write_value(&mut self, value: T) {
        // SAFETY: allocation APIs call this only for a freshly reserved,
        // uniquely owned uninitialized slot.
        unsafe { self.slot.as_mut().write(value) };
    }

    /// Converts an uninitialized box into an initialized one.
    ///
    /// # Safety
    /// The value must have been fully initialized (e.g. via
    /// [`MaybeUninit::write`]) before calling.
    #[must_use]
    pub unsafe fn assume_init(self) -> LocalBox<T, A> {
        let value = self.slot.cast::<T>();
        // Don't run the uninit box's destructor; transfer the slot as-is.
        forget(self);
        LocalBox::from_value(value)
    }

    /// Converts a pinned, uninitialized box into a pinned, initialized one.
    ///
    /// Pinning requires `A: 'static`.
    ///
    /// # Safety
    /// The value must have been fully initialized before calling.
    #[must_use]
    pub unsafe fn assume_init_pin(this: Pin<Self>) -> Pin<LocalBox<T, A>>
    where
        A: 'static,
    {
        // SAFETY: the caller guarantees the value is initialized; the slot
        // address is unchanged, so re-pinning is sound. A `'static` allocator
        // cannot be reclaimed while a forgotten pin retains its pool claim.
        unsafe {
            let inner = Pin::into_inner_unchecked(this);
            Pin::new_unchecked(inner.assume_init())
        }
    }
}

impl<T: ?Sized, A: Allocator> Deref for LocalBox<T, A> {
    type Target = T;

    #[inline]
    fn deref(&self) -> &T {
        // SAFETY: the slot is occupied for as long as this `LocalBox` is alive.
        unsafe { self.slot.as_ref() }
    }
}

impl<T: ?Sized + Unpin, A: Allocator> DerefMut for LocalBox<T, A> {
    #[inline]
    fn deref_mut(&mut self) -> &mut T {
        // SAFETY: this `LocalBox` is the unique owner of the occupied slot.
        unsafe { self.slot.as_mut() }
    }
}

impl<T: ?Sized, A: Allocator> Drop for LocalBox<T, A> {
    #[inline]
    fn drop(&mut self) {
        // SAFETY: unique owner; the last (only) handle to the occupied slot.
        unsafe { drop_and_free_val::<T, LocalCore>(self.slot) };
    }
}

impl_handle_common_unsized!(LocalBox);
impl_handle_mut_unsized!(LocalBox);
