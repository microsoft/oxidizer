// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

// Parallel family: keep this wrapper in parity with `local_box.rs` using the
// checklist in `docs/IMPLEMENTATION.md`, "Parallel-family parity matrix &
// maintenance checklist".

#![expect(
    clippy::multiple_unsafe_ops_per_block,
    reason = "pointer-recovery and slot-lifecycle paths group tightly-coupled unsafe operations under a single documented safety invariant; one block per operation would duplicate that invariant and obscure it"
)]

use core::marker::PhantomData;
use core::mem::{MaybeUninit, forget};
use core::ops::{Deref, DerefMut};
use core::pin::Pin;
use core::ptr::NonNull;

use allocator_api2::alloc::{Allocator, Global};

use crate::atomic::AtomicU32;
use crate::common::{impl_handle_common_unsized, impl_handle_mut_unsized};
use crate::pool::{AtomicCore, ErasedSlot, drop_and_free_val};
use crate::slot::SlotCell;
use crate::{Coercion, coerce};

/// A unique, owning handle to a value in a [`Pool`](crate::Pool) or [`MultiPool`](crate::MultiPool).
///
/// Dereferencing produces `&T`. It produces `&mut T` when `T: Unpin`;
/// [`as_pin_mut`](Self::as_pin_mut) provides pinned mutable access and requires
/// `A: 'static`. Dropping the handle runs `T`'s destructor and returns the slot.
/// `Box` may outlive its originating pool.
///
/// `Box` is generic over `T: ?Sized`, so it can own an unsized value — a trait
/// object (`Box<dyn Trait>`) or a slice (`Box<[U]>`) — obtained from a sized
/// `Box` via [`Box::unsize`]. A `Box` of a `Sized` `T` is exactly **one pointer
/// wide**; the unsized forms carry the extra pointer metadata (vtable or length)
/// just like [`alloc::boxed::Box`], and the slot's bookkeeping is recovered from
/// the value's runtime size and alignment on drop.
pub struct Box<T: ?Sized, A: Allocator = Global> {
    /// Pointer to the **value** (field 0 of its `SlotCell<T>`). The value never
    /// moves, so this is stable. For a `Sized` `T` this is one word; for an
    /// unsized `T` it is a fat pointer. The free path recovers the slot's
    /// bookkeeping from the value's size/align.
    slot: ErasedSlot<T, AtomicCore>,
    _marker: PhantomData<A>,
}

// SAFETY: a `Box` is the unique owner of its slot; the pool machinery it touches
// on drop is atomic. Sending requires `T: Send` and a thread-safe allocator.
unsafe impl<T: ?Sized + Send, A: Allocator + Send + Sync> Send for Box<T, A> {}
// SAFETY: `&Box` only exposes `&T`, so sharing needs `T: Sync`.
unsafe impl<T: ?Sized + Sync, A: Allocator + Send + Sync> Sync for Box<T, A> {}

// The pointee is uniquely owned, while the allocator may be shared with the
// pool and other detached handles.
impl<T: ?Sized + core::panic::RefUnwindSafe, A: Allocator + core::panic::RefUnwindSafe> core::panic::RefUnwindSafe for Box<T, A> {}
impl<T: ?Sized + core::panic::UnwindSafe, A: Allocator + core::panic::RefUnwindSafe> core::panic::UnwindSafe for Box<T, A> {}

impl<T, A: Allocator> Box<T, A> {
    #[inline]
    /// Constructs a detached owner from a claimed occupied slot.
    ///
    /// # Safety
    /// The slot must be live, initialized, exclusively owned, and carry one
    /// detached pool claim for the originating pool with allocator type `A`.
    pub(crate) unsafe fn from_slot(slot: NonNull<SlotCell<T, AtomicU32>>) -> Self {
        Self {
            // The value is field 0 of `SlotCell<T>`, so its address is the slot
            // address.
            // SAFETY: `from_slot` transfers the pool's atomic-core slot claim
            // to this unique owner exactly once.
            slot: unsafe { ErasedSlot::from_value(slot.cast::<T>()) },
            _marker: PhantomData,
        }
    }

    /// Unsizes a box without moving its value.
    ///
    /// The [`Coercion`] token proves that `T` can be unsized to `U` while
    /// preserving the value's address and provenance. Use the [`coerce!`](crate::coerce!)
    /// macro for arbitrary trait objects or a provided constructor such as
    /// [`Coercion::to_slice`].
    ///
    /// ```
    /// trait Value {
    ///     fn value(&self) -> u32;
    /// }
    ///
    /// impl Value for u32 {
    ///     fn value(&self) -> u32 {
    ///         *self
    ///     }
    /// }
    ///
    /// use plurality::{Box, Pool, coerce};
    ///
    /// let pool = Pool::<u32>::new();
    /// let b = pool.alloc_box(7u32);
    /// let erased: Box<dyn Value> = Box::unsize::<dyn Value>(b, coerce!(dyn Value));
    /// assert_eq!(erased.value(), 7);
    /// ```
    ///
    /// The returned `Box<U>` owns the same slot; dropping it runs `T`'s
    /// destructor (through `U`'s metadata) and returns the slot to the pool.
    ///
    /// A coercion token operates on the raw value pointer so the slot's full
    /// provenance is retained for reclamation.
    #[must_use]
    pub fn unsize<U: ?Sized>(this: Self, coercion: Coercion<T, U, impl FnOnce(*const T) -> *const U>) -> Box<U, A> {
        let value = coerce::unsize(this.slot.as_non_null(), coercion);
        // The returned box inherits ownership of the same slot.
        forget(this);
        // SAFETY: `coerce::unsize` preserves the live occupied slot address,
        // and `forget` transfers this unique owner and its pool claim. The
        // resulting handle preserves this handle's `A`.
        unsafe { Box::from_value(value) }
    }
}

impl<T: ?Sized, A: Allocator> Box<T, A> {
    /// Constructs a detached owner from an occupied value pointer.
    ///
    /// # Safety
    /// `value` must be the address of a live, initialized occupied slot and
    /// carry the pointer metadata established for `T`. `A` must be the
    /// allocator type used by the originating pool, including any lifetime
    /// carried by that type; a different `A` could falsely grant cross-thread
    /// teardown or extend the allocator lifetime. Its unique ownership and one
    /// pool reference claim must transfer exactly once.
    #[inline]
    unsafe fn from_value(value: NonNull<T>) -> Self {
        Self {
            // SAFETY: the caller transfers a payload and all ownership claims
            // from a pool that uses `AtomicCore`.
            slot: unsafe { ErasedSlot::from_value(value) },
            _marker: PhantomData,
        }
    }

    /// Converts this unique owner into a pinned owner.
    ///
    /// Pinning requires `A: 'static`; see [crate#pinning](crate#pinning).
    #[must_use]
    #[inline]
    pub fn into_pin(this: Self) -> Pin<Self>
    where
        A: 'static,
    {
        // SAFETY: the uniquely owned value remains in its occupied pool slot
        // until dropped. If this owner is forgotten, its outstanding pool
        // claim keeps `PoolInner` and its stored allocator (or the layout
        // pool's cloned allocator for `MultiPool`) alive, prevents chunk
        // teardown, and preserves the still-allocated chunk as guaranteed by
        // `Allocator`. Separately, `A: 'static` excludes allocator types that
        // carry shorter-lived borrows.
        unsafe { Pin::new_unchecked(this) }
    }

    /// Transfers the occupied slot to a raw pointer.
    ///
    /// This is the escape hatch for manual lifetime management (mirroring
    /// [`alloc::boxed::Box::into_raw`]): ownership of the slot is transferred to
    /// the returned pointer. The value is not dropped and the slot is not
    /// returned to the pool until the pointer is reclaimed with
    /// [`from_raw`](Self::from_raw) and the reconstructed owner is dropped.
    /// Abandoning or losing the raw pointer leaks the value and occupied slot
    /// and leaves the detached pool claim outstanding. The pointer stays valid and stable (the
    /// value never moves) until then, provided the allocator's backing storage
    /// remains valid.
    #[must_use]
    #[inline]
    pub fn into_raw(this: Self) -> NonNull<T> {
        let ptr = this.slot.as_non_null();
        // Suppress the drop so the slot stays occupied; the caller now owns it.
        forget(this);
        ptr
    }

    /// Reconstructs a `Box` from a pointer produced by [`into_raw`](Self::into_raw),
    /// taking back ownership of the slot.
    ///
    /// # Safety
    /// `ptr` must be the exact pointer returned by [`into_raw`](Self::into_raw),
    /// including unchanged metadata for a slice or trait object, and the
    /// reconstructed `Box` must use the same allocator type `A` as the original.
    /// The allocator instance originally stored by the pool, including anything
    /// it borrows, must remain live from [`into_raw`](Self::into_raw) through
    /// reconstruction, release of ownership, and final teardown, because
    /// dropping the last handle can tear down the pool and call
    /// `allocator.deallocate`. The chunk backing the slot and any arena borrowed
    /// by the allocator must remain valid and must not be reclaimed or reused
    /// from [`into_raw`](Self::into_raw) until the pool, or the layout pool for a
    /// [`MultiPool`](crate::MultiPool), itself deallocates the chunk during
    /// teardown. This can occur after the reconstructed `Box` is dropped,
    /// because another detachable handle can delay teardown.
    ///
    /// `ptr` must still point to a valid, initialized `T`. The value must not
    /// have been moved out or dropped. When ownership transfers to the
    /// reconstructed `Box`, no other reference or access to the value may be
    /// active.
    ///
    /// A raw pointer from one transfer may be reclaimed at most once. After
    /// this call the reconstructed `Box` owns the slot; dropping it runs the
    /// value's destructor and returns the slot to the pool.
    #[must_use]
    #[inline]
    pub unsafe fn from_raw(ptr: NonNull<T>) -> Self {
        // SAFETY: the caller satisfies this raw-transfer function's contract,
        // which is exactly the constructor's slot and accounting contract.
        unsafe { Self::from_value(ptr) }
    }

    /// Borrows the owned value as a [`Pin<&mut T>`].
    ///
    /// The value's address is fixed and mutable access that could move a
    /// `!Unpin` value is unavailable. This is useful for repeatedly polling a
    /// pooled `Future` without consuming the handle.
    ///
    /// Pinning requires `A: 'static`; see [crate#pinning](crate#pinning).
    #[must_use]
    #[inline]
    pub fn as_pin_mut(&mut self) -> Pin<&mut T>
    where
        A: 'static,
    {
        // SAFETY: the slot is uniquely owned and stable, and `DerefMut`/
        // `AsMut`/`BorrowMut` are implemented only when `T: Unpin`, so the
        // caller cannot move a `!Unpin` value after this borrow ends. If the
        // `Box` is forgotten, its outstanding pool claim retains `PoolInner`,
        // the stored allocator (or `MultiPool` layout clone), and the chunk,
        // preventing teardown. The `Allocator` contract guarantees the
        // still-allocated chunk remains valid. `A: 'static` separately excludes
        // allocator types with shorter-lived borrows.
        unsafe { Pin::new_unchecked(self.slot.as_mut()) }
    }
}

/// Converts a unique pool owner into a pinned owner.
///
/// See [crate#pinning](crate#pinning) for the allocator lifetime requirement.
impl<T: ?Sized, A: Allocator + 'static> From<Box<T, A>> for Pin<Box<T, A>> {
    #[inline]
    fn from(handle: Box<T, A>) -> Self {
        Box::into_pin(handle)
    }
}

impl<T, A: Allocator> Box<MaybeUninit<T>, A> {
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
    pub unsafe fn assume_init(self) -> Box<T, A> {
        let value = self.slot.as_non_null().cast::<T>();
        // Don't run the uninit box's destructor; transfer the slot as-is.
        forget(self);
        // SAFETY: the caller initialized the payload, and `forget` transfers
        // this handle's unique slot ownership and pool claim. `A` is preserved.
        unsafe { Box::from_value(value) }
    }

    /// Converts a pinned, uninitialized box into a pinned, initialized one.
    ///
    /// Pinning requires `A: 'static`; see [crate#pinning](crate#pinning).
    ///
    /// # Safety
    /// The value must have been fully initialized before calling.
    #[must_use]
    pub unsafe fn assume_init_pin(this: Pin<Self>) -> Pin<Box<T, A>>
    where
        A: 'static,
    {
        // SAFETY: the caller guarantees the value is initialized; the slot
        // address is unchanged, so re-pinning is sound. If the pinned owner is
        // forgotten, its outstanding pool claim retains `PoolInner`, its
        // stored allocator (or the `MultiPool` layout clone), and the chunk,
        // preventing teardown. The `Allocator` contract guarantees the
        // still-allocated chunk remains valid. `A: 'static` separately excludes
        // allocator types with shorter-lived borrows.
        unsafe {
            let inner = Pin::into_inner_unchecked(this);
            Pin::new_unchecked(inner.assume_init())
        }
    }
}

impl<T: ?Sized, A: Allocator> Deref for Box<T, A> {
    type Target = T;

    #[inline]
    fn deref(&self) -> &T {
        // SAFETY: this owning handle keeps the slot live and initialized for
        // the borrow, and its `&self` borrow excludes an exclusive reference.
        unsafe { self.slot.as_ref() }
    }
}

impl<T: ?Sized + Unpin, A: Allocator> DerefMut for Box<T, A> {
    #[inline]
    fn deref_mut(&mut self) -> &mut T {
        // SAFETY: this `Box` is the unique owner of the occupied slot.
        unsafe { self.slot.as_mut() }
    }
}

impl<T: ?Sized, A: Allocator> Drop for Box<T, A> {
    #[inline]
    fn drop(&mut self) {
        // SAFETY: unique owner; the last (only) handle to the occupied slot.
        unsafe { drop_and_free_val(self.slot) };
    }
}

impl_handle_common_unsized!(Box);
impl_handle_mut_unsized!(Box);

/// Preserves the allocator lifetime requirement for pinned box operations.
///
/// ```compile_fail
/// use allocator_api2::alloc::Global;
/// use plurality::{Box, Pool};
///
/// let allocator = Global;
/// let pool = Pool::<u32>::builder().allocator(&allocator).build();
/// let value = pool.alloc_box(1);
/// _ = Box::into_pin(value);
/// ```
///
/// ```compile_fail
/// use core::pin::Pin;
/// use allocator_api2::alloc::Global;
/// use plurality::Pool;
///
/// let allocator = Global;
/// let pool = Pool::<u32>::builder().allocator(&allocator).build();
/// _ = Pin::from(pool.alloc_box(1));
/// ```
///
/// ```compile_fail
/// use allocator_api2::alloc::Global;
/// use plurality::Pool;
///
/// let allocator = Global;
/// let pool = Pool::<u32>::builder().allocator(&allocator).build();
/// let mut value = pool.alloc_box(1);
/// _ = value.as_pin_mut();
/// ```
///
/// ```compile_fail
/// use core::pin::Pin;
/// use allocator_api2::alloc::Global;
/// use plurality::{Box, Pool};
///
/// let allocator = Global;
/// let pool = Pool::<u32>::builder().allocator(&allocator).build();
/// let mut value = pool.alloc_uninit_box();
/// value.write(1);
/// // `Pin::new` accepts the `Unpin` target without applying the allocator
/// // lifetime requirement; `assume_init_pin` is the failure under test.
/// let pinned = Pin::new(value);
/// // SAFETY: the value was initialized above.
/// _ = unsafe { Box::assume_init_pin(pinned) };
/// ```
#[cfg(doctest)]
#[doc(hidden)]
struct BoxPinRequiresStaticAllocator;
