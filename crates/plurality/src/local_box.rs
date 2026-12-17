// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

// Parallel family: keep this wrapper in parity with `boxed.rs` using the
// checklist in `docs/IMPLEMENTATION.md`, "Parallel-family parity matrix &
// maintenance checklist".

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

use crate::common::{impl_handle_common_unsized, impl_handle_mut_unsized};
use crate::pool::{ErasedSlot, LocalCore, drop_and_free_val};
use crate::slot::SlotCell;
use crate::{Coercion, coerce};

/// A unique owner allocated by a [`LocalPool`](crate::LocalPool) or
/// [`LocalMultiPool`](crate::LocalMultiPool).
///
/// `LocalBox` is `!Send + !Sync` and can outlive the pool on the same thread.
///
/// Dereferencing yields `&T`, and mutable dereferencing yields `&mut T` when
/// `T: Unpin`. Dropping it runs `T`'s destructor and returns the slot to the
/// pool. Pinned mutable access through [`as_pin_mut`](Self::as_pin_mut) requires
/// `A: 'static`.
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
    slot: ErasedSlot<T, LocalCore>,
    _marker: PhantomData<A>,
    _not_send_sync: PhantomData<alloc::rc::Rc<()>>,
}

// The pointee is uniquely owned, while the allocator may be shared with the
// pool and other detached handles.
impl<T: ?Sized + core::panic::RefUnwindSafe, A: Allocator + core::panic::RefUnwindSafe> core::panic::RefUnwindSafe for LocalBox<T, A> {}
impl<T: ?Sized + core::panic::UnwindSafe, A: Allocator + core::panic::RefUnwindSafe> core::panic::UnwindSafe for LocalBox<T, A> {}

impl<T, A: Allocator> LocalBox<T, A> {
    #[inline]
    /// Constructs a detached local owner from a claimed occupied slot.
    ///
    /// # Safety
    /// The slot must be live, initialized, exclusively owned, and carry one
    /// detached pool claim for the originating pool with allocator type `A`.
    pub(crate) unsafe fn from_slot(slot: NonNull<SlotCell<T, Cell<u32>>>) -> Self {
        Self {
            // The value is field 0 of `SlotCell<T>`, so its address is the slot
            // address.
            // SAFETY: `from_slot` transfers the local-core slot claim to this
            // unique owner exactly once.
            slot: unsafe { ErasedSlot::from_value(slot.cast::<T>()) },
            _marker: PhantomData,
            _not_send_sync: PhantomData,
        }
    }

    /// Unsizes a box without moving its value.
    ///
    /// The target `U` may be a trait object or a slice.
    ///
    /// The [`Coercion`] token proves that `T` can be unsized to `U` while
    /// preserving the value's address and provenance. Use the [`coerce!`](crate::coerce!)
    /// macro for arbitrary trait objects or a provided constructor such as
    /// [`Coercion::to_slice`].
    ///
    /// ```
    /// trait Number {
    ///     fn value(&self) -> u32;
    /// }
    ///
    /// impl Number for u32 {
    ///     fn value(&self) -> u32 {
    ///         *self
    ///     }
    /// }
    ///
    /// use plurality::{LocalBox, LocalPool, coerce};
    ///
    /// let pool = LocalPool::<u32>::new();
    /// let b = pool.alloc_box(7u32);
    /// let dyn_b: LocalBox<dyn Number> = LocalBox::unsize::<dyn Number>(b, coerce!(dyn Number));
    /// assert_eq!(dyn_b.value(), 7);
    /// ```
    ///
    /// The returned `LocalBox<U>` owns the same slot; dropping it runs `T`'s
    /// destructor (through `U`'s metadata) and returns the slot to the pool.
    ///
    /// A coercion token operates on the raw value pointer so the slot's full
    /// provenance is retained for reclamation.
    #[must_use]
    pub fn unsize<U: ?Sized>(this: Self, coercion: Coercion<T, U, impl FnOnce(*const T) -> *const U>) -> LocalBox<U, A> {
        let value = coerce::unsize(this.slot.as_non_null(), coercion);
        // The returned box inherits ownership of the same slot.
        forget(this);
        // SAFETY: the coercion changed only metadata, and `forget` transfers
        // the initialized slot and its detached pool claim exactly once.
        unsafe { LocalBox::from_value(value) }
    }
}

impl<T: ?Sized, A: Allocator> LocalBox<T, A> {
    #[inline]
    /// Constructs a detached local owner from a transferred payload pointer.
    ///
    /// # Safety
    /// `value` must point into an owned initialized slot whose unique handle
    /// claim and one detached pool claim transfer exactly once.
    unsafe fn from_value(value: NonNull<T>) -> Self {
        Self {
            // SAFETY: the caller transfers a payload and all ownership claims
            // from a pool that uses `LocalCore`.
            slot: unsafe { ErasedSlot::from_value(value) },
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

    /// Transfers the occupied slot to a raw pointer.
    ///
    /// This is the escape hatch for manual lifetime management (mirroring
    /// [`alloc::boxed::Box::into_raw`]): ownership of the slot is transferred to
    /// the returned pointer without freeing it. The value is not dropped and
    /// the slot is not returned until the pointer is handed back to
    /// [`from_raw`](Self::from_raw) and the reconstructed owner is dropped.
    /// Abandoning or losing the pointer is permitted, but leaks the value, its
    /// slot, and the retained pool claim.
    #[must_use]
    #[inline]
    pub fn into_raw(this: Self) -> NonNull<T> {
        let ptr = this.slot.as_non_null();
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
    /// the pool or handle. The allocator instance originally stored by the
    /// pool, including anything it borrows, must remain live from
    /// [`into_raw`](Self::into_raw) through reconstruction, release of
    /// ownership, and final teardown, because dropping the last handle can tear
    /// down the pool and call `allocator.deallocate`. The chunk backing the
    /// slot and any arena borrowed by the allocator must remain valid and must
    /// not be reclaimed or reused until the pool, or the layout pool for a
    /// [`LocalMultiPool`](crate::LocalMultiPool), itself deallocates the chunk.
    /// This can occur after the reconstructed `LocalBox` is dropped because
    /// another detachable handle can delay teardown.
    ///
    /// `ptr` must still point to a valid, initialized `T`. The value must not
    /// have been moved out or dropped. When ownership transfers to the
    /// reconstructed `LocalBox`, no other reference or access to the value may
    /// be active.
    ///
    /// Each pointer from one transfer may be reclaimed at most once. After
    /// this call the reconstructed `LocalBox` owns the slot; dropping it runs
    /// the value's destructor and returns the slot to the pool.
    #[must_use]
    #[inline]
    pub unsafe fn from_raw(ptr: NonNull<T>) -> Self {
        // SAFETY: the raw-transfer contract is the constructor's ownership and
        // allocator-type contract.
        unsafe { Self::from_value(ptr) }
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
        let value = self.slot.as_non_null().cast::<T>();
        // Don't run the uninit box's destructor; transfer the slot as-is.
        forget(self);
        // SAFETY: the caller initialized the value and `forget` transfers the
        // sole owner and its pool claim at the same payload address.
        unsafe { LocalBox::from_value(value) }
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
        // SAFETY: this owning handle keeps the slot live and initialized for
        // the borrow, and its `&self` borrow excludes an exclusive reference.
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
        unsafe { drop_and_free_val(self.slot) };
    }
}

impl_handle_common_unsized!(LocalBox);
impl_handle_mut_unsized!(LocalBox);

/// Preserves the allocator lifetime requirement for pinned local box
/// operations.
///
/// ```compile_fail
/// use allocator_api2::alloc::Global;
/// use plurality::{LocalBox, LocalPool};
///
/// let allocator = Global;
/// let pool = LocalPool::<u32>::builder().allocator(&allocator).build();
/// let value = pool.alloc_box(1);
/// _ = LocalBox::into_pin(value);
/// ```
///
/// ```compile_fail
/// use core::pin::Pin;
/// use allocator_api2::alloc::Global;
/// use plurality::LocalPool;
///
/// let allocator = Global;
/// let pool = LocalPool::<u32>::builder().allocator(&allocator).build();
/// _ = Pin::from(pool.alloc_box(1));
/// ```
///
/// ```compile_fail
/// use allocator_api2::alloc::Global;
/// use plurality::LocalPool;
///
/// let allocator = Global;
/// let pool = LocalPool::<u32>::builder().allocator(&allocator).build();
/// let mut value = pool.alloc_box(1);
/// _ = value.as_pin_mut();
/// ```
///
/// ```compile_fail
/// use core::pin::Pin;
/// use allocator_api2::alloc::Global;
/// use plurality::{LocalBox, LocalPool};
///
/// let allocator = Global;
/// let pool = LocalPool::<u32>::builder().allocator(&allocator).build();
/// let mut value = pool.alloc_uninit_box();
/// value.write(1);
/// // `Pin::new` accepts the `Unpin` target without applying the allocator
/// // lifetime requirement; `assume_init_pin` is the failure under test.
/// let pinned = Pin::new(value);
/// // SAFETY: the value was initialized above.
/// _ = unsafe { LocalBox::assume_init_pin(pinned) };
/// ```
#[cfg(doctest)]
#[doc(hidden)]
struct LocalBoxPinRequiresStaticAllocator;
