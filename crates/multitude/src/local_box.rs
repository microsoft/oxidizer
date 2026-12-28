// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Local counterpart to [`Box`](crate::Box). Keep both owner families aligned
//! with the checklist in `docs/IMPLEMENTATION.md`.

use core::borrow::BorrowMut;
use core::iter::FusedIterator;
use core::marker::PhantomData;
use core::mem::{self, MaybeUninit};
use core::ops::DerefMut;
use core::pin::Pin;
use core::ptr::{self, NonNull};

use allocator_api2::alloc::{Allocator, Global};
#[cfg(any(test, feature = "serde"))]
use serde::{Serialize, Serializer};

use crate::internal::chunk_ref::ChunkRef;
use crate::internal::local_chunk::LocalChunk;
use crate::internal::thin_dst::LocalPayload;
use crate::thin_smart_ptr_common::impl_thin_smart_ptr_common;
use crate::vec::LocalVec;
use crate::{Coercion, HandleMetadata, SmartPointerPointee};

/// An owned, mutable smart pointer to an arena-backed `T`.
///
/// Created via [`LocalArena::alloc_box`](crate::LocalArena::alloc_box).
///
/// Ownership is unique:
///
/// - Provides `&mut T` through `DerefMut` (exclusive ownership).
/// - **Not** [`Clone`] — single owner.
///
/// `LocalBox` can outlive the arena it came from and survives
/// [`LocalArena::reset`](crate::LocalArena::reset), and it runs `T`'s
/// destructor eagerly. As the sole owner, `LocalBox` drops `T` when the `LocalBox`
/// itself is dropped.
///
/// # `Send` and `Sync`
///
/// `LocalBox<T, A>` is neither [`Send`] nor [`Sync`]. It keeps no
/// multithreaded references or synchronization state.
///
/// # Pinning
///
/// `LocalBox` implements [`Unpin`] unconditionally, regardless of `T` or `A`.
/// Pinning a `LocalBox` is sound: the value stays at a fixed address for as long as
/// the `LocalBox` (or a pinned, leaked `LocalBox`) exists, satisfying
/// [`Pin`](core::pin::Pin)'s drop guarantee.
///
/// # Example
///
/// ```
/// use core::cell::RefCell;
///
/// use multitude::LocalArena;
///
/// let b = {
///     let arena = LocalArena::new();
///     arena.alloc_box(RefCell::new(vec![1, 2, 3]))
/// };
/// b.borrow_mut().push(4);
/// assert_eq!(&*b.borrow(), &[1, 2, 3, 4]);
/// ```
pub struct LocalBox<
    T: ?Sized + SmartPointerPointee,
    A: Allocator + Clone = Global,
    M: HandleMetadata<T> = <T as SmartPointerPointee>::StoredMetadata,
> {
    /// Pointer to the first byte of the contained value. The chunk header is
    /// recovered by masking. Slice and string lengths live immediately before
    /// the payload; trait-object vtable pointers live in `metadata`.
    ptr: NonNull<u8>,
    /// Per-handle metadata. This is zero-sized for sized values, slices, and
    /// strings; trait-object handles carry their vtable here.
    metadata: M,
    /// Marker for variance, drop checking, and single-thread ownership.
    _phantom: PhantomData<(*const T, A)>,
}

// The pointee is uniquely owned, while the allocator may be shared with the
// arena and other escaped handles.
impl<
    T: ?Sized + SmartPointerPointee + core::panic::RefUnwindSafe,
    A: Allocator + Clone + core::panic::RefUnwindSafe,
    M: HandleMetadata<T> + core::panic::RefUnwindSafe,
> core::panic::RefUnwindSafe for LocalBox<T, A, M>
{
}
impl<
    T: ?Sized + SmartPointerPointee + core::panic::UnwindSafe,
    A: Allocator + Clone + core::panic::RefUnwindSafe,
    M: HandleMetadata<T> + core::panic::UnwindSafe,
> core::panic::UnwindSafe for LocalBox<T, A, M>
{
}

impl<T: ?Sized + SmartPointerPointee, A: Allocator + Clone> LocalBox<T, A> {
    /// Builds a `LocalBox` from a thin payload pointer.
    ///
    /// See [`crate::LocalRc::from_raw`] for the metadata-recovery contract.
    ///
    /// # Safety
    ///
    /// - `thin` must reference the payload of a fully-initialized `T`
    ///   whose storage was bump-allocated from a [`LocalChunk<A>`], with any
    ///   allocation-resident metadata initialized. Handle-resident metadata
    ///   must instead be supplied through [`Self::from_raw_with_metadata`].
    /// - The caller must own one chunk reference for the returned `LocalBox`.
    ///   Ownership-preserving conversions may transfer an existing reference
    ///   rather than acquire a new one. The returned handle releases that
    ///   reference in [`Drop`].
    /// - `thin` must lie within the first `CHUNK_ALIGN` bytes of the
    ///   chunk's allocation so the header-from-mask helper recovers
    ///   the chunk address correctly.
    pub(crate) unsafe fn from_raw(thin: LocalPayload<A>) -> Self {
        let thin = thin.into_raw();
        Self {
            ptr: thin,
            metadata: T::metadata_from_allocation(thin),
            _phantom: PhantomData,
        }
    }

    /// Builds a `LocalBox` with explicitly supplied pointer metadata.
    ///
    /// # Safety
    ///
    /// `thin` and `metadata` must describe the same initialized `T`, and the
    /// allocation must carry the chunk reference required by [`Self::from_raw`].
    pub(crate) unsafe fn from_raw_with_metadata(thin: LocalPayload<A>, metadata: T::Metadata) -> Self {
        let thin = thin.into_raw();
        Self {
            ptr: thin,
            metadata: T::store_metadata(metadata),
            _phantom: PhantomData,
        }
    }

    /// Returns the thin chunk pointer (see [`crate::LocalRc::thin_ptr`]).
    pub(crate) fn thin_ptr(&self) -> LocalPayload<A> {
        // SAFETY: `self` owns one reference to the exact local chunk family
        // tagged by `A`, and keeps it live for the returned payload.
        unsafe { LocalPayload::new(self.ptr) }
    }

    /// Convert this uniquely-owned value into a pinned box.
    ///
    /// This mirrors [`std::boxed::Box::into_pin`]. The pointee does not move,
    /// and forgetting the returned pin leaks the allocation rather than making
    /// its storage available for reuse.
    ///
    /// ```
    /// let arena = multitude::LocalArena::new();
    /// let value = multitude::LocalBox::into_pin(arena.alloc_box(3_u8));
    /// assert_eq!(*value, 3);
    /// ```
    #[must_use]
    #[inline]
    pub fn into_pin(this: Self) -> Pin<Self> {
        // SAFETY: `LocalBox` uniquely owns a pointee whose chunk remains retained
        // until the box is dropped or leaked.
        unsafe { Pin::new_unchecked(this) }
    }

    /// Returns a raw mutable pointer to the value (fat if `T: ?Sized` is a DST).
    #[allow(
        clippy::needless_pass_by_ref_mut,
        reason = "associated-fn convention (like alloc::rc::Rc::as_ptr); &mut self conveys exclusive access"
    )]
    #[must_use]
    #[inline]
    pub fn as_mut_ptr(this: &mut Self) -> *mut T {
        this.as_fat_ptr().as_ptr()
    }
}

impl_thin_smart_ptr_common!(LocalBox);

impl<T, A: Allocator + Clone> LocalBox<T, A> {
    /// Converts this owner into a trait-object owner in place.
    ///
    /// The value is neither moved nor reallocated. See [`coerce!`](crate::coerce!)
    /// for the supported trait-object targets.
    #[cfg_attr(
        any(test, feature = "dst"),
        doc = "Custom trait objects must implement [`ptr_meta::Pointee`], normally via [`#[multitude::dst::pointee]`](crate::dst::pointee)."
    )]
    #[cfg_attr(
        not(any(test, feature = "dst")),
        doc = "Custom trait objects must implement [`ptr_meta::Pointee`], normally via `#[multitude::dst::pointee]` with the `dst` feature enabled."
    )]
    #[must_use]
    pub fn unsize<U, F>(this: Self, coercion: Coercion<T, U, F>) -> LocalBox<U, A>
    where
        U: ?Sized + SmartPointerPointee + ptr_meta::Pointee<Metadata = ptr_meta::DynMetadata<U>>,
        F: FnOnce(*const T) -> *const U,
    {
        let metadata = crate::coerce::unsize_metadata(this.ptr, coercion);
        let payload = this.thin_ptr();
        mem::forget(this);
        // SAFETY: the compiler-checked coercion produced `metadata` for the
        // initialized `T` at `payload`; ownership of the chunk reference moved
        // from `this` to the returned handle.
        unsafe { LocalBox::from_raw_with_metadata(payload, metadata) }
    }
}

impl<T: ?Sized + SmartPointerPointee, A: Allocator + Clone> From<LocalBox<T, A>> for Pin<LocalBox<T, A>> {
    #[inline]
    fn from(value: LocalBox<T, A>) -> Self {
        LocalBox::into_pin(value)
    }
}

// No `leak`: dropping the refcount risks UAF; keeping it leaks the chunk.

impl<T: ?Sized + SmartPointerPointee, A: Allocator + Clone, M: HandleMetadata<T>> Drop for LocalBox<T, A, M> {
    #[inline]
    fn drop(&mut self) {
        // Adopt the chunk's +1 before running `T::drop`, so a panic in
        // `T::drop` still releases the refcount via `ChunkRef`'s own `Drop`
        // during unwinding (the in-chunk slot leaks, per documented panic
        // semantics).
        //
        // SAFETY: `ptr` is hosted in a CHUNK_ALIGN-aligned `LocalChunk` whose
        // +1 reference this owner holds; `ChunkRef::from_value_ptr` adopts it and
        // releases it on drop. `T::drop` then runs in place (elided when
        // `needs_drop::<T>()` is false).
        unsafe {
            let _ref: ChunkRef<A, LocalChunk<A>> = ChunkRef::from_value_ptr(self.ptr);
            let fat = self.as_fat_ptr();
            ptr::drop_in_place(fat.as_ptr());
        }
    }
}

#[cfg(any(test, feature = "serde"))]
impl<T, A, M> Serialize for LocalBox<T, A, M>
where
    T: ?Sized + SmartPointerPointee + Serialize,
    A: Allocator + Clone,
    M: HandleMetadata<T>,
{
    #[inline]
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        (**self).serialize(serializer)
    }
}

impl<T, A: Allocator + Clone> LocalBox<MaybeUninit<T>, A> {
    /// Convert an initialized [`LocalBox<MaybeUninit<T>, A>`] into a [`LocalBox<T, A>`].
    ///
    /// This is O(1) — no copy,
    /// no allocation.
    ///
    /// # Safety
    ///
    /// The `MaybeUninit<T>` must contain a fully-initialized, valid `T`.
    ///
    /// ```
    /// use multitude::{LocalArena, LocalBox};
    ///
    /// let arena = LocalArena::new();
    /// let value = arena.alloc_zeroed_box::<u32>();
    /// // SAFETY: zero is a valid `u32` representation.
    /// let value: LocalBox<u32> = unsafe { value.assume_init() };
    /// assert_eq!(*value, 0);
    /// ```
    #[must_use]
    #[inline]
    pub unsafe fn assume_init(self) -> LocalBox<T, A> {
        let thin = self.thin_ptr();
        mem::forget(self);
        // SAFETY: the caller guarantees the `MaybeUninit<T>` holds an
        // initialized, valid `T`. For sized `T`, `MaybeUninit<T>` and `T` share
        // the same chunk layout (no prefix), so the thin pointer (whose chunk
        // `+1` is transferred via `mem::forget(self)`) reconstructs a valid
        // `LocalBox<T>`.
        unsafe { LocalBox::from_raw(thin) }
    }

    /// Convert an initialized pinned `LocalBox<MaybeUninit<T>, A>` into `Pin<LocalBox<T, A>>`.
    ///
    /// This is O(1).
    ///
    /// The pin is preserved across the cast: the value's address is
    /// the same `LocalBox` allocation's address; nothing moves.
    ///
    /// # Safety
    ///
    /// The `MaybeUninit<T>` must contain a fully-initialized, valid `T`.
    ///
    /// ```
    /// use core::pin::Pin;
    ///
    /// use multitude::{LocalArena, LocalBox};
    ///
    /// let arena = LocalArena::new();
    /// let value = Pin::new(arena.alloc_zeroed_box::<u32>());
    /// // SAFETY: zero is a valid `u32` representation.
    /// let value = unsafe { LocalBox::assume_init_pin(value) };
    /// assert_eq!(*value, 0);
    /// ```
    #[must_use]
    #[inline]
    pub unsafe fn assume_init_pin(this: Pin<Self>) -> Pin<LocalBox<T, A>>
    where
        A: 'static,
    {
        // SAFETY: `Pin::into_inner_unchecked` is sound because we immediately
        // re-pin the result, and the value's address is unchanged across the
        // cast (nothing moves). The caller's `assume_init` contract (the
        // `MaybeUninit<T>` holds a valid `T`) is forwarded unchanged.
        unsafe {
            let this: Self = Pin::into_inner_unchecked(this);
            LocalBox::into_pin(this.assume_init())
        }
    }
}

impl<T, A: Allocator + Clone> LocalBox<[MaybeUninit<T>], A> {
    /// Convert an initialized [`LocalBox<[MaybeUninit<T>], A>`](crate::LocalBox) into `LocalBox<[T], A>`.
    ///
    /// This is O(1) —
    /// no copy, no allocation.
    ///
    /// # Safety
    ///
    /// Every element of the slice must contain a fully-initialized,
    /// valid `T`.
    ///
    /// ```
    /// use multitude::{LocalArena, LocalBox};
    ///
    /// let arena = LocalArena::new();
    /// let values = arena.alloc_zeroed_slice_box::<u16>(3);
    /// // SAFETY: zero is a valid `u16` representation.
    /// let values: LocalBox<[u16]> = unsafe { values.assume_init() };
    /// assert_eq!(&*values, &[0, 0, 0]);
    /// ```
    #[must_use]
    #[inline]
    pub unsafe fn assume_init(self) -> LocalBox<[T], A> {
        let thin = self.thin_ptr();
        mem::forget(self);
        // SAFETY: the caller guarantees every element is an initialized, valid
        // `T`. `[MaybeUninit<T>]` and `[T]` share the same chunk prefix layout
        // (slice length as `usize`), so the length stored there already matches
        // the new fat pointer's metadata, and the thin pointer (whose chunk `+1`
        // is transferred via `mem::forget(self)`) reconstructs a valid `LocalBox<[T]>`.
        unsafe { LocalBox::from_raw(thin) }
    }

    /// Pinned-slice variant of [`Self::assume_init_pin`]. The slice's
    /// element addresses don't change across the cast.
    ///
    /// # Safety
    ///
    /// Every element must contain a fully-initialized, valid `T`.
    ///
    /// ```
    /// use core::pin::Pin;
    ///
    /// use multitude::{LocalArena, LocalBox};
    ///
    /// let arena = LocalArena::new();
    /// let values = Pin::new(arena.alloc_zeroed_slice_box::<u16>(2));
    /// // SAFETY: zero is a valid `u16` representation.
    /// let values = unsafe { LocalBox::assume_init_pin_slice(values) };
    /// assert_eq!(&*values, &[0, 0]);
    /// ```
    #[must_use]
    #[inline]
    pub unsafe fn assume_init_pin_slice(this: Pin<Self>) -> Pin<LocalBox<[T], A>>
    where
        A: 'static,
    {
        // SAFETY: `Pin::into_inner_unchecked` is sound because we immediately
        // re-pin the result, and the elements' addresses are unchanged across
        // the cast (nothing moves). The caller's slice `assume_init` contract
        // (every element is a valid `T`) is forwarded unchanged.
        unsafe {
            let this: Self = Pin::into_inner_unchecked(this);
            LocalBox::into_pin(this.assume_init())
        }
    }
}

impl<T: ?Sized + SmartPointerPointee, A: Allocator + Clone> DerefMut for LocalBox<T, A> {
    #[inline]
    fn deref_mut(&mut self) -> &mut T {
        // SAFETY: `as_fat_ptr` reconstructs the fat pointer to the live pointee
        // this `LocalBox` owns; the `&mut self` receiver proves exclusive access, so
        // handing out `&mut T` for that borrow's lifetime introduces no aliasing.
        unsafe { self.as_fat_ptr().as_mut() }
    }
}

impl<T: ?Sized + SmartPointerPointee, A: Allocator + Clone> AsMut<T> for LocalBox<T, A> {
    #[inline]
    fn as_mut(&mut self) -> &mut T {
        self
    }
}

impl<T: ?Sized + SmartPointerPointee, A: Allocator + Clone> BorrowMut<T> for LocalBox<T, A> {
    #[inline]
    fn borrow_mut(&mut self) -> &mut T {
        self
    }
}

impl<I: Iterator + ?Sized + SmartPointerPointee, A: Allocator + Clone> Iterator for LocalBox<I, A> {
    type Item = I::Item;

    #[inline]
    fn next(&mut self) -> Option<Self::Item> {
        (**self).next()
    }

    #[inline]
    fn size_hint(&self) -> (usize, Option<usize>) {
        (**self).size_hint()
    }

    #[inline]
    fn nth(&mut self, n: usize) -> Option<Self::Item> {
        (**self).nth(n)
    }
}

impl<I: DoubleEndedIterator + ?Sized + SmartPointerPointee, A: Allocator + Clone> DoubleEndedIterator for LocalBox<I, A> {
    #[inline]
    fn next_back(&mut self) -> Option<Self::Item> {
        (**self).next_back()
    }

    #[inline]
    fn nth_back(&mut self, n: usize) -> Option<Self::Item> {
        (**self).nth_back(n)
    }
}

impl<I: ExactSizeIterator + ?Sized + SmartPointerPointee, A: Allocator + Clone> ExactSizeIterator for LocalBox<I, A> {
    #[inline]
    fn len(&self) -> usize {
        (**self).len()
    }
}

impl<I: FusedIterator + ?Sized + SmartPointerPointee, A: Allocator + Clone> FusedIterator for LocalBox<I, A> {}

impl<'a, T, A: Allocator + Clone> From<LocalVec<'a, T, A>> for LocalBox<[T], A> {
    /// Freezes the vector into a fixed-length owned boxed slice.
    ///
    /// Generally **O(1)** (reuses the existing storage with no copy), except in
    /// rare edge cases where it falls back to an **O(n)** element move.
    #[inline]
    fn from(v: LocalVec<'a, T, A>) -> Self {
        v.into_boxed_slice()
    }
}
