// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Scalar value allocation helpers on [`Arena`].
//!
//! Public docs live on [`Arena`] itself.

use core::mem;
use core::pin::Pin;
use core::ptr::NonNull;

use allocator_api2::alloc::Allocator;

use crate::arena::ExpectAlloc;
use crate::arena::reserve::SmartReservation;
use crate::internal::chunk_ref::ChunkRef;
use crate::internal::thin_dst::{AtomicStrong, LocalStrong, Strong};
use crate::internal::uninit::Uninit;
use crate::internal::{Chunk, thin_dst};
use crate::{Alloc, AllocError, Arc, Arena, Box, Rc};

/// Worst-case bytes consumed by a single value allocation of type `T` in
/// a chunk: value bytes + alignment padding.
#[inline]
const fn worst_case_payload<T>() -> usize {
    mem::size_of::<T>().saturating_add(mem::align_of::<T>())
}

#[test]
fn zero_sized_worst_case_payload_is_exactly_one_byte() {
    assert_eq!(worst_case_payload::<()>(), 1);
}

#[test]
fn worst_case_payload_retains_the_alignment_of_zero_sized_values() {
    #[repr(align(8192))]
    struct WideZst;

    assert_eq!(worst_case_payload::<WideZst>(), 8192);
}

/// Worst-case bytes consumed by a single strong-prefixed value allocation
/// under policy `S` ([`AtomicStrong`](thin_dst::AtomicStrong) for `Arc`,
/// [`LocalStrong`](thin_dst::LocalStrong) for `Rc`): the shared
/// strong-count prefix + value bytes + front alignment slack (`S::block_align`).
/// Using `S::block_align` keeps the hint tight for `Rc`'s sub-4-byte alignments
/// instead of over-budgeting at the `Arc` 4-byte strong-count floor. (`Box` is
/// not strong-prefixed — it allocates through the separate non-prefixed path.)
#[inline]
fn worst_case_strong_payload<S: Strong, T>() -> usize {
    let align = mem::align_of::<T>();
    let value_bytes = if mem::size_of::<T>() == 0 { 1 } else { mem::size_of::<T>() };
    thin_dst::strong_prefix_bytes_for(align, 0)
        .saturating_add(value_bytes)
        .saturating_add(S::block_align(align))
}

impl<A: Allocator + Clone> Arena<A> {
    /// Allocate `value` and return a `Send + Sync` reference-counted smart pointer.
    ///
    /// Cloning and dropping are **O(1)**. For a cheaper single-thread
    /// alternative, see [`Self::alloc_rc`].
    ///
    /// # Panics
    ///
    /// Panics if the underlying allocator fails or if  `align_of::<T>()` is at least 32 KiB.
    /// Use [`Self::try_alloc_arc`] for a fallible variant.
    ///
    /// # Example
    ///
    /// ```
    /// let arena = multitude::Arena::new();
    /// let value = arena.alloc_arc(7);
    /// assert_eq!(*value, 7);
    /// ```
    #[inline]
    pub fn alloc_arc<T: Send + Sync>(&self, value: T) -> Arc<T, A>
    where
        A: Send + Sync,
    {
        self.try_alloc_arc_with::<T, _>(move || value).expect_alloc()
    }

    /// Fallible variant of [`Self::alloc_arc`].
    ///
    /// Returns Err([`AllocError`]) instead of panicking if the backing
    /// allocator fails. The supplied `value` is dropped on failure.
    ///
    /// # Errors
    ///
    /// Returns [`AllocError`] if the backing allocator fails or if the data alignment
    /// is at least 32 KiB.
    ///
    /// # Panics
    ///
    /// Propagates a panic from `f`; no value is returned.
    ///
    /// # Example
    ///
    /// ```
    /// let arena = multitude::Arena::new();
    /// let Ok(value) = arena.try_alloc_arc(8) else {
    ///     panic!("allocation failed");
    /// };
    /// assert_eq!(*value, 8);
    /// ```
    #[inline]
    pub fn try_alloc_arc<T: Send + Sync>(&self, value: T) -> Result<Arc<T, A>, AllocError>
    where
        A: Send + Sync,
    {
        self.try_alloc_arc_with::<T, _>(move || value)
    }

    /// Allocate the result of `f` in a chunk and return an [`Arc`].
    ///
    /// The returned [`Arc`] is safe for cross-thread sharing. Storage is
    /// reserved before `f` runs, then its result is moved into that storage.
    ///
    /// # Panics
    ///
    /// Panics if the underlying allocator fails or if the `align_of::<T>()` is at least 32 KiB.
    /// Use [`Self::try_alloc_arc_with`] for a fallible variant.
    ///
    /// # Example
    ///
    /// ```
    /// let arena = multitude::Arena::new();
    /// let value = arena.alloc_arc_with(|| String::from("arc"));
    /// assert_eq!(&*value, "arc");
    /// ```
    #[inline]
    pub fn alloc_arc_with<T: Send + Sync, F: FnOnce() -> T>(&self, f: F) -> Arc<T, A>
    where
        A: Send + Sync,
    {
        self.try_alloc_arc_with::<T, F>(f).expect_alloc()
    }

    /// Fallible variant of [`Self::alloc_arc_with`].
    ///
    /// Returns Err([`AllocError`]) instead of panicking if the backing
    /// allocator cannot satisfy the request. The closure is not called on failure.
    ///
    /// # Errors
    ///
    /// Returns [`AllocError`] if the backing allocator fails or if the data alignment
    /// is at least 32 KiB.
    ///
    /// # Panics
    ///
    /// Propagates panics from `f`.
    ///
    /// # Example
    ///
    /// ```
    /// let arena = multitude::Arena::new();
    /// let Ok(value) = arena.try_alloc_arc_with(|| 9) else {
    ///     panic!("allocation failed");
    /// };
    /// assert_eq!(*value, 9);
    /// ```
    #[inline]
    pub fn try_alloc_arc_with<T: Send + Sync, F: FnOnce() -> T>(&self, f: F) -> Result<Arc<T, A>, AllocError>
    where
        A: Send + Sync,
    {
        self.impl_alloc_smart_prefixed_with::<AtomicStrong, T, F>(f)
    }

    /// Allocate `value` in a non-atomic, reference-counted [`Rc`].
    ///
    /// Like [`Self::alloc_arc`] but `Rc` is [`!Send`](Send)/[`!Sync`](Sync), so
    /// `T` needs no `Send`/`Sync` bound, clone/drop are cheaper (non-atomic),
    /// and `str`/`[u8]` pack slightly tighter.
    ///
    /// # Panics
    ///
    /// Panics if the underlying allocator fails or if `align_of::<T>()` is at least 32 KiB.
    /// Use [`Self::try_alloc_rc`] for a fallible variant.
    ///
    /// # Example
    ///
    /// ```
    /// let arena = multitude::Arena::new();
    /// let value = arena.alloc_rc(String::from("local"));
    /// assert_eq!(&*value, "local");
    /// ```
    #[inline]
    pub fn alloc_rc<T>(&self, value: T) -> Rc<T, A> {
        self.try_alloc_rc_with::<T, _>(move || value).expect_alloc()
    }

    /// Fallible variant of [`Self::alloc_rc`].
    ///
    /// # Errors
    ///
    /// Returns [`AllocError`] if the backing allocator fails or if the data alignment
    /// is at least 32 KiB.
    ///
    /// # Example
    ///
    /// ```
    /// let arena = multitude::Arena::new();
    /// let Ok(value) = arena.try_alloc_rc(10) else {
    ///     panic!("allocation failed");
    /// };
    /// assert_eq!(*value, 10);
    /// ```
    #[inline]
    pub fn try_alloc_rc<T>(&self, value: T) -> Result<Rc<T, A>, AllocError> {
        self.try_alloc_rc_with::<T, _>(move || value)
    }

    /// Allocate the result of `f` in a chunk and return an [`Rc`].
    ///
    /// See [`Self::alloc_rc`]. Storage is reserved before `f` runs, then its
    /// result is moved into that storage.
    ///
    /// # Panics
    ///
    /// Panics if the underlying allocator fails or if `align_of::<T>()` is at least 32 KiB.
    /// Use [`Self::try_alloc_rc_with`] for a fallible variant.
    ///
    /// # Example
    ///
    /// ```
    /// let arena = multitude::Arena::new();
    /// let value = arena.alloc_rc_with(|| 11);
    /// assert_eq!(*value, 11);
    /// ```
    #[inline]
    pub fn alloc_rc_with<T, F: FnOnce() -> T>(&self, f: F) -> Rc<T, A> {
        self.try_alloc_rc_with::<T, F>(f).expect_alloc()
    }

    /// Fallible variant of [`Self::alloc_rc_with`].
    ///
    /// # Errors
    ///
    /// Returns [`AllocError`] if the backing allocator fails or if the data alignment
    /// is at least 32 KiB.
    ///
    /// # Panics
    ///
    /// Propagates panics from `f`.
    ///
    /// # Example
    ///
    /// ```
    /// let arena = multitude::Arena::new();
    /// let Ok(value) = arena.try_alloc_rc_with(|| 12) else {
    ///     panic!("allocation failed");
    /// };
    /// assert_eq!(*value, 12);
    /// ```
    #[inline]
    pub fn try_alloc_rc_with<T, F: FnOnce() -> T>(&self, f: F) -> Result<Rc<T, A>, AllocError> {
        self.impl_alloc_smart_prefixed_with::<LocalStrong, T, F>(f)
    }

    /// Allocate `value` and return an owned, mutable [`Box`] smart pointer.
    ///
    /// `Drop` runs `T::drop` immediately when the smart pointer is dropped.
    ///
    /// # Panics
    ///
    /// Panics if the underlying allocator fails or if the `align_of::<T>()` is at least 32 KiB.
    /// Use [`Self::try_alloc_box`] for a fallible variant.
    ///
    /// # Example
    ///
    /// ```
    /// let arena = multitude::Arena::new();
    /// let value = arena.alloc_box(13);
    /// assert_eq!(*value, 13);
    /// ```
    #[inline]
    pub fn alloc_box<T>(&self, value: T) -> Box<T, A> {
        (self.impl_alloc_box_with::<T, _>(move || value)).expect_alloc()
    }

    /// Fallible variant of [`Self::alloc_box`].
    ///
    /// Returns Err([`AllocError`]) instead of panicking if the backing
    /// allocator cannot satisfy the request. The supplied `value` is
    /// dropped on failure.
    ///
    /// # Errors
    ///
    /// Returns [`AllocError`] if the backing allocator fails or if the data alignment
    /// is at least 32 KiB.
    ///
    /// # Example
    ///
    /// ```
    /// let arena = multitude::Arena::new();
    /// let Ok(value) = arena.try_alloc_box(14) else {
    ///     panic!("allocation failed");
    /// };
    /// assert_eq!(*value, 14);
    /// ```
    #[inline]
    pub fn try_alloc_box<T>(&self, value: T) -> Result<Box<T, A>, AllocError> {
        self.impl_alloc_box_with::<T, _>(move || value)
    }

    /// Moves a closure-produced value into arena storage before returning a
    /// mutable [`Box`].
    ///
    /// `Drop` runs `T::drop` immediately when the smart pointer is dropped.
    ///
    /// # Panics
    ///
    /// Panics if the underlying allocator fails or if the scalar alignment
    /// rule described by [`Self::alloc`] rejects `T`. A panic from `f`
    /// propagates without returning an owner, and the arena does not promise
    /// to undo storage reserved before it. Use [`Self::try_alloc_box_with`] for
    /// a fallible variant.
    ///
    /// # Example
    ///
    /// ```
    /// let arena = multitude::Arena::new();
    /// let value = arena.alloc_box_with(|| String::from("boxed"));
    /// assert_eq!(&*value, "boxed");
    /// ```
    #[inline]
    pub fn alloc_box_with<T, F: FnOnce() -> T>(&self, f: F) -> Box<T, A> {
        (self.impl_alloc_box_with::<T, F>(f)).expect_alloc()
    }

    /// Fallible variant of [`Self::alloc_box_with`].
    ///
    /// Returns Err([`AllocError`]) instead of panicking if the backing
    /// allocator fails. The closure is not called on allocator failure.
    ///
    /// # Errors
    ///
    /// Returns [`AllocError`] if the backing allocator fails or if the data alignment
    /// is at least 32 KiB.
    ///
    /// # Panics
    ///
    /// Propagates panics from `f`; no owner is returned.
    ///
    /// # Example
    ///
    /// ```
    /// let arena = multitude::Arena::new();
    /// let Ok(value) = arena.try_alloc_box_with(|| 15) else {
    ///     panic!("allocation failed");
    /// };
    /// assert_eq!(*value, 15);
    /// ```
    #[inline]
    pub fn try_alloc_box_with<T, F: FnOnce() -> T>(&self, f: F) -> Result<Box<T, A>, AllocError> {
        self.impl_alloc_box_with::<T, F>(f)
    }

    /// Allocate `value` in a pinned [`Box<T, A>`](crate::Box).
    ///
    /// # Panics
    ///
    /// Panics if the underlying allocator fails or if
    /// `align_of::<T>()` is at least 32 KiB.
    ///
    /// # Example
    ///
    /// ```
    /// let arena = multitude::Arena::new();
    /// let value = arena.alloc_box_pin(16);
    /// assert_eq!(*value, 16);
    /// ```
    #[must_use]
    #[inline]
    pub fn alloc_box_pin<T>(&self, value: T) -> Pin<Box<T, A>>
    where
        A: 'static,
    {
        Box::into_pin(self.alloc_box(value))
    }

    /// Fallible variant of [`Self::alloc_box_pin`].
    ///
    /// # Errors
    ///
    /// Returns [`AllocError`] if the backing allocator fails or if
    /// `align_of::<T>()` is at least 32 KiB. The supplied `value` is
    /// dropped on failure.
    ///
    /// # Example
    ///
    /// ```
    /// let arena = multitude::Arena::new();
    /// let Ok(value) = arena.try_alloc_box_pin(17) else {
    ///     panic!("allocation failed");
    /// };
    /// assert_eq!(*value, 17);
    /// ```
    #[inline]
    pub fn try_alloc_box_pin<T>(&self, value: T) -> Result<Pin<Box<T, A>>, AllocError>
    where
        A: 'static,
    {
        self.try_alloc_box(value).map(Box::into_pin)
    }

    /// Moves a closure-produced value into arena storage before pinning it.
    ///
    /// The closure returns an ordinary value, which is moved into its final
    /// allocation before the owner is pinned. This is not a pin-initialization
    /// protocol and cannot construct self-references to the final address.
    ///
    /// # Panics
    ///
    /// Panics if the underlying allocator fails or if
    /// `align_of::<T>()` is at least 32 KiB.
    ///
    /// # Example
    ///
    /// ```
    /// let arena = multitude::Arena::new();
    /// let value = arena.alloc_box_pin_with(|| 18);
    /// assert_eq!(*value, 18);
    /// ```
    #[must_use]
    #[inline]
    pub fn alloc_box_pin_with<T, F: FnOnce() -> T>(&self, f: F) -> Pin<Box<T, A>>
    where
        A: 'static,
    {
        Box::into_pin(self.alloc_box_with(f))
    }

    /// Fallible variant of [`Self::alloc_box_pin_with`].
    ///
    /// # Errors
    ///
    /// Returns [`AllocError`] if the backing allocator fails or if
    /// `align_of::<T>()` is at least 32 KiB.
    ///
    /// # Example
    ///
    /// ```
    /// let arena = multitude::Arena::new();
    /// let Ok(value) = arena.try_alloc_box_pin_with(|| 19) else {
    ///     panic!("allocation failed");
    /// };
    /// assert_eq!(*value, 19);
    /// ```
    #[inline]
    pub fn try_alloc_box_pin_with<T, F: FnOnce() -> T>(&self, f: F) -> Result<Pin<Box<T, A>>, AllocError>
    where
        A: 'static,
    {
        self.try_alloc_box_with(f).map(Box::into_pin)
    }

    /// Allocate `value` and return a pinned [`Arc<T, A>`](crate::Arc).
    /// Mirror of `std::sync::Arc::pin`. Pin is preserved across
    /// `Arc::clone` and is sound across threads.
    ///
    /// # Panics
    ///
    /// Panics if the underlying allocator fails or if
    /// `align_of::<T>()` is at least 32 KiB.
    ///
    /// # Example
    ///
    /// ```
    /// let arena = multitude::Arena::new();
    /// let value = arena.alloc_arc_pin(20);
    /// assert_eq!(*value, 20);
    /// ```
    #[must_use]
    #[inline]
    pub fn alloc_arc_pin<T: Send + Sync>(&self, value: T) -> Pin<Arc<T, A>>
    where
        A: Send + Sync + 'static,
    {
        // SAFETY: the new owner has not been exposed or cloned.
        unsafe { Arc::pin_fresh(self.alloc_arc(value)) }
    }

    /// Fallible variant of [`Self::alloc_arc_pin`].
    ///
    /// # Errors
    ///
    /// Returns [`AllocError`] if the backing allocator fails or if
    /// `align_of::<T>()` is at least 32 KiB. The supplied `value` is
    /// dropped on failure.
    ///
    /// # Example
    ///
    /// ```
    /// let arena = multitude::Arena::new();
    /// let Ok(value) = arena.try_alloc_arc_pin(21) else {
    ///     panic!("allocation failed");
    /// };
    /// assert_eq!(*value, 21);
    /// ```
    #[inline]
    pub fn try_alloc_arc_pin<T: Send + Sync>(&self, value: T) -> Result<Pin<Arc<T, A>>, AllocError>
    where
        A: Send + Sync + 'static,
    {
        self.try_alloc_arc(value).map(|owner| {
            // SAFETY: the new owner has not been exposed or cloned.
            unsafe { Arc::pin_fresh(owner) }
        })
    }

    /// Moves a closure-produced value into arena storage before pinning it.
    ///
    /// The closure result is moved into its final allocation before pinning;
    /// this is not a pin-initialization protocol.
    ///
    /// # Panics
    ///
    /// Panics if the underlying allocator fails or if
    /// `align_of::<T>()` is at least 32 KiB.
    ///
    /// # Example
    ///
    /// ```
    /// let arena = multitude::Arena::new();
    /// let value = arena.alloc_arc_pin_with(|| 22);
    /// assert_eq!(*value, 22);
    /// ```
    #[must_use]
    #[inline]
    pub fn alloc_arc_pin_with<T: Send + Sync, F: FnOnce() -> T>(&self, f: F) -> Pin<Arc<T, A>>
    where
        A: Send + Sync + 'static,
    {
        // SAFETY: the new owner has not been exposed or cloned.
        unsafe { Arc::pin_fresh(self.alloc_arc_with(f)) }
    }

    /// Fallible variant of [`Self::alloc_arc_pin_with`].
    ///
    /// # Errors
    ///
    /// Returns [`AllocError`] if the backing allocator fails or if
    /// `align_of::<T>()` is at least 32 KiB.
    ///
    /// # Example
    ///
    /// ```
    /// let arena = multitude::Arena::new();
    /// let Ok(value) = arena.try_alloc_arc_pin_with(|| 23) else {
    ///     panic!("allocation failed");
    /// };
    /// assert_eq!(*value, 23);
    /// ```
    #[inline]
    pub fn try_alloc_arc_pin_with<T: Send + Sync, F: FnOnce() -> T>(&self, f: F) -> Result<Pin<Arc<T, A>>, AllocError>
    where
        A: Send + Sync + 'static,
    {
        self.try_alloc_arc_with(f).map(|owner| {
            // SAFETY: the new owner has not been exposed or cloned.
            unsafe { Arc::pin_fresh(owner) }
        })
    }

    /// Allocate `value` and return a pinned [`Rc<T, A>`](crate::Rc).
    /// Mirror of `std::rc::Rc::pin`.
    ///
    /// # Panics
    ///
    /// Panics if the underlying allocator fails or if
    /// `align_of::<T>()` is at least 32 KiB.
    ///
    /// # Example
    ///
    /// ```
    /// let arena = multitude::Arena::new();
    /// let value = arena.alloc_rc_pin(24);
    /// assert_eq!(*value, 24);
    /// ```
    #[must_use]
    #[inline]
    pub fn alloc_rc_pin<T>(&self, value: T) -> Pin<Rc<T, A>>
    where
        A: 'static,
    {
        // SAFETY: the new owner has not been exposed or cloned.
        unsafe { Rc::pin_fresh(self.alloc_rc(value)) }
    }

    /// Fallible variant of [`Self::alloc_rc_pin`].
    ///
    /// # Errors
    ///
    /// Returns [`AllocError`] if the backing allocator fails or if
    /// `align_of::<T>()` is at least 32 KiB. The supplied `value` is
    /// dropped on failure.
    ///
    /// # Example
    ///
    /// ```
    /// let arena = multitude::Arena::new();
    /// let Ok(value) = arena.try_alloc_rc_pin(25) else {
    ///     panic!("allocation failed");
    /// };
    /// assert_eq!(*value, 25);
    /// ```
    #[inline]
    pub fn try_alloc_rc_pin<T>(&self, value: T) -> Result<Pin<Rc<T, A>>, AllocError>
    where
        A: 'static,
    {
        self.try_alloc_rc(value).map(|owner| {
            // SAFETY: the new owner has not been exposed or cloned.
            unsafe { Rc::pin_fresh(owner) }
        })
    }

    /// Moves a closure-produced value into arena storage before pinning it.
    ///
    /// The closure result is moved into its final allocation before pinning;
    /// this is not a pin-initialization protocol.
    ///
    /// # Panics
    ///
    /// Panics if the underlying allocator fails or if
    /// `align_of::<T>()` is at least 32 KiB.
    ///
    /// # Example
    ///
    /// ```
    /// let arena = multitude::Arena::new();
    /// let value = arena.alloc_rc_pin_with(|| 26);
    /// assert_eq!(*value, 26);
    /// ```
    #[must_use]
    #[inline]
    pub fn alloc_rc_pin_with<T, F: FnOnce() -> T>(&self, f: F) -> Pin<Rc<T, A>>
    where
        A: 'static,
    {
        // SAFETY: the new owner has not been exposed or cloned.
        unsafe { Rc::pin_fresh(self.alloc_rc_with(f)) }
    }

    /// Fallible variant of [`Self::alloc_rc_pin_with`].
    ///
    /// # Errors
    ///
    /// Returns [`AllocError`] if the backing allocator fails or if
    /// `align_of::<T>()` is at least 32 KiB.
    ///
    /// # Example
    ///
    /// ```
    /// let arena = multitude::Arena::new();
    /// let Ok(value) = arena.try_alloc_rc_pin_with(|| 27) else {
    ///     panic!("allocation failed");
    /// };
    /// assert_eq!(*value, 27);
    /// ```
    #[inline]
    pub fn try_alloc_rc_pin_with<T, F: FnOnce() -> T>(&self, f: F) -> Result<Pin<Rc<T, A>>, AllocError>
    where
        A: 'static,
    {
        self.try_alloc_rc_with(f).map(|owner| {
            // SAFETY: the new owner has not been exposed or cloned.
            unsafe { Rc::pin_fresh(owner) }
        })
    }

    /// Bump-allocate `value` in an arena-lifetime [`Alloc`] handle.
    ///
    /// This is the cheapest owning allocation multitude offers — no
    /// refcount, no per-pointer bookkeeping. The borrow checker bounds the
    /// returned handle to the arena's lifetime.
    ///
    /// The returned [`Alloc<T>`](Alloc) dereferences to `T` and runs `T`'s
    /// destructor when dropped. Forgetting the handle skips its destructor;
    /// reset and arena teardown do not run it. For an escapable, refcounted
    /// owner that can outlive the arena, use [`Self::alloc_box`] instead.
    ///
    /// The arena keeps the value's backing chunk alive until reset or drop.
    /// Other allocations in the same chunk follow normal per-chunk reclamation
    /// rules and may extend its life past the arena via escape-capable smart
    /// pointers. The value's memory is reclaimed in bulk at [`Self::reset`] or
    /// arena drop, regardless of when the [`Alloc`] handle is dropped.
    ///
    /// # Scalar alignment
    ///
    /// Scalar `Alloc` values and detached `Box`, `Rc`, and `Arc` owners reject
    /// alignments at or above the arena's smart-pointer alignment limit. The
    /// limit keeps a payload within the chunk region used to recover its
    /// header.
    ///
    /// # Panics
    ///
    /// Panics if the underlying allocator fails or if the `align_of::<T>()` is at least 32 KiB.
    /// Use [`Self::try_alloc`] for a fallible variant.
    ///
    /// # Example
    ///
    /// ```
    /// let arena = multitude::Arena::new();
    /// let mut x = arena.alloc(42);
    /// let mut y = arena.alloc(100);
    /// *x += 1;
    /// *y += 1;
    /// assert_eq!(*x, 43);
    /// assert_eq!(*y, 101);
    /// ```
    #[inline]
    pub fn alloc<T>(&self, value: T) -> Alloc<'_, T> {
        self.impl_alloc_value_with::<T, _>(move || value).expect_alloc()
    }

    /// Fallible variant of [`Self::alloc`].
    ///
    /// Returns [`AllocError`] instead of panicking if allocation fails. The
    /// supplied value is dropped on failure. See [`Self::alloc`] for the shared
    /// scalar alignment rule and full semantics.
    ///
    /// # Errors
    ///
    /// Returns [`AllocError`] if the backing allocator fails or the scalar
    /// alignment rule described by [`Self::alloc`] rejects the type.
    ///
    /// # Example
    ///
    /// ```
    /// let arena = multitude::Arena::new();
    /// let Ok(value) = arena.try_alloc(28) else {
    ///     panic!("allocation failed");
    /// };
    /// assert_eq!(*value, 28);
    /// ```
    #[inline]
    pub fn try_alloc<T>(&self, value: T) -> Result<Alloc<'_, T>, AllocError> {
        self.impl_alloc_value_with::<T, _>(move || value)
    }

    /// Bump-allocate the result of `f`.
    ///
    /// Storage is reserved before `f` runs, then its result is moved into that
    /// storage. The returned [`Alloc`] handle's lifetime is tied to `&self`.
    /// See [`Self::alloc`] for full semantics.
    ///
    /// # Panics
    ///
    /// Panics if the underlying allocator fails or if [`Self::alloc`]'s scalar
    /// alignment rule rejects `T`.
    /// Use [`Self::try_alloc_with`] for a fallible variant.
    ///
    /// Propagates a panic from `f`; no value is returned. The arena does not
    /// promise to undo storage reserved before the panic.
    ///
    /// # Example
    ///
    /// ```
    /// let arena = multitude::Arena::new();
    /// let value = arena.alloc_with(|| String::from("built by closure"));
    /// assert_eq!(&*value, "built by closure");
    /// ```
    #[inline]
    pub fn alloc_with<T, F: FnOnce() -> T>(&self, f: F) -> Alloc<'_, T> {
        self.impl_alloc_value_with::<T, F>(f).expect_alloc()
    }

    /// Fallible variant of [`Self::alloc_with`].
    ///
    /// Returns [`AllocError`] instead of panicking if the backing allocator
    /// fails. The closure is not called on allocator failure.
    ///
    /// # Errors
    ///
    /// Returns [`AllocError`] if the backing allocator fails or if the data alignment
    /// is at least 32 KiB.
    ///
    /// # Panics
    ///
    /// Propagates a panic from `f`; no value is returned.
    ///
    /// # Example
    ///
    /// ```
    /// let arena = multitude::Arena::new();
    /// let Ok(value) = arena.try_alloc_with(|| 29) else {
    ///     panic!("allocation failed");
    /// };
    /// assert_eq!(*value, 29);
    /// ```
    #[inline]
    pub fn try_alloc_with<T, F: FnOnce() -> T>(&self, f: F) -> Result<Alloc<'_, T>, AllocError> {
        self.impl_alloc_value_with::<T, F>(f)
    }

    /// Shared body for the scalar entry points (`alloc`, `try_alloc`,
    /// `alloc_with`, `try_alloc_with`): bump-allocate one `T`, write it, and
    /// adopt the slot into an owning [`Alloc`] handle.
    #[inline(always)]
    fn impl_alloc_value_with<T, F: FnOnce() -> T>(&self, f: F) -> Result<Alloc<'_, T>, AllocError> {
        let slot = self.alloc_value_with_raw::<T, F>(f)?;
        // SAFETY: `alloc_value_with_raw` returns the unique `&mut T` for a
        // freshly-written arena slot that the arena hands out exactly once and
        // never drops itself, so `Alloc` may take ownership and run its
        // destructor exactly once on drop.
        Ok(unsafe { Alloc::from_mut(slot) })
    }

    /// Raw scalar allocation returning the bare arena `&mut T` (before adoption
    /// into [`Alloc`]). Split out so the single `Alloc::from_mut` lives in
    /// [`Self::impl_alloc_value_with`].
    #[inline(always)]
    fn alloc_value_with_raw<T, F: FnOnce() -> T>(&self, f: F) -> Result<&mut T, AllocError> {
        if self.rejects_smart_ptr_align(mem::align_of::<T>()) {
            return Err(AllocError::ALIGNMENT_TOO_LARGE);
        }
        // `f` is moved into exactly one of the in-chunk or fallback paths.
        if let Some(u) = self.try_reserve_local::<T>() {
            return Ok(u.init(f()));
        }
        self.alloc_value_refill_with::<T, F>(f)
    }

    /// Cold continuation of [`Self::impl_alloc_value_with`]: refill the current
    /// chunk (or fall back to a dedicated oversized chunk) and retry until the
    /// reservation succeeds or the backing allocator fails.
    #[cold]
    #[inline(never)]
    fn alloc_value_refill_with<T, F: FnOnce() -> T>(&self, f: F) -> Result<&mut T, AllocError> {
        // `f` is only invoked on the success arms that `return`, so it
        // is never moved on the fall-through path.
        loop {
            if let Some(u) = self.try_reserve_local::<T>() {
                return Ok(u.init(f()));
            }
            let wcp = worst_case_payload::<T>();
            if self.is_oversized(wcp) {
                return self.alloc_oversized_value_with::<T, F>(wcp, f);
            }
            self.refill(wcp)?;
        }
    }

    /// Out-of-line oversized-value fallback for
    /// [`Self::impl_alloc_value_with`], retaining the chunk after direct
    /// initialization.
    #[cold]
    #[inline(never)]
    #[expect(
        clippy::mut_from_ref,
        reason = "internal helper hands out a fresh, disjoint arena slot per call; the returned &mut is wrapped in an owning Alloc at the public boundary"
    )]
    fn alloc_oversized_value_with<T, F: FnOnce() -> T>(&self, wcp: usize, f: F) -> Result<&mut T, AllocError> {
        let mutator = self.acquire_oversized_local_mutator(wcp)?;
        let ticket = mutator
            .try_alloc_uninit::<T>()
            .expect("dedicated oversized chunk sized to fit one value");
        let value_ptr = ticket.init_raw(f());
        self.retain_oversized_local_mutator(mutator);
        // SAFETY: the chunk is retained in `retired_local` for the
        // `&self` borrow, so `value_ptr` stays valid; the value is
        // freshly initialized and uniquely held.
        Ok(unsafe { &mut *value_ptr.as_ptr() })
    }

    /// Shared fast-path body for the `alloc_box` family.
    ///
    /// Delegates to [`Self::impl_alloc_smart_with`] and wraps the
    /// resulting value pointer in a [`Box`].
    #[inline(always)]
    fn impl_alloc_box_with<T, F: FnOnce() -> T>(&self, f: F) -> Result<Box<T, A>, AllocError> {
        // SAFETY: `impl_alloc_smart_with` returns a `NonNull<T>` to a
        // freshly-written `T` whose containing chunk has just been
        // bumped by +1 in the new `Box`'s name. `Box` runs `T::drop`
        // eagerly in its own `Drop` and adopts that +1 via
        // `Box::from_raw`.
        self.impl_alloc_smart_with::<T, F>(f)
            .map(|ptr| unsafe { Box::from_raw(ptr.cast::<u8>()) })
    }

    /// Shared fast-path body for the `alloc_arc` / `alloc_rc` families,
    /// parameterized by the [`Strong`] count policy.
    ///
    /// Unlike [`Box`], an [`Arc`]/[`Rc`](crate::Rc) reserves a shared strong
    /// reference count in the allocation prefix (initialized to `1`), takes one chunk
    /// refcount for the whole family, and runs `T::drop` eagerly when the strong
    /// count reaches zero.
    #[inline(always)]
    fn impl_alloc_smart_prefixed_with<S: Strong, T, F: FnOnce() -> T>(&self, f: F) -> Result<S::Ptr<T, A>, AllocError> {
        let thin = self.alloc_smart_prefixed_with_raw::<S, T, F>(f)?;
        // SAFETY: `alloc_smart_prefixed_with_raw` returns a thin pointer to a
        // freshly-written `T` whose allocation prefix holds a strong count of 1 and
        // whose hosting chunk it took a `+1` on; the pointer lies in the chunk's
        // first tile. That is exactly `S::adopt`'s contract.
        Ok(unsafe { S::adopt::<T, A>(thin) })
    }

    /// Raw scalar smart allocation returning the thin payload pointer (before
    /// adoption). Split out so the single `S::adopt` lives in
    /// [`Self::impl_alloc_smart_prefixed_with`].
    #[inline(always)]
    fn alloc_smart_prefixed_with_raw<S: Strong, T, F: FnOnce() -> T>(&self, f: F) -> Result<NonNull<u8>, AllocError> {
        if self.rejects_smart_ptr_align(mem::align_of::<T>()) {
            return Err(AllocError::ALIGNMENT_TOO_LARGE);
        }
        let mut f = Some(f);
        loop {
            if let Some(reservation) = self.try_reserve_strong_prefixed_value::<S, T>() {
                let f = f.take().expect("closure taken twice");
                let ptr = init_smart_slot::<T, A, _>(reservation, f);
                // The strong prefix was written (count = 1) and the chunk holds
                // a fresh +1 for this smart-pointer family.
                return Ok(ptr.cast::<u8>());
            }
            let wcp = worst_case_strong_payload::<S, T>();
            if self.is_oversized(wcp) {
                let f = f.take().expect("closure taken twice");
                return self.alloc_oversized_smart_prefixed_with::<S, T, F>(wcp, f);
            }
            self.refill(wcp)?;
        }
    }

    /// Normally, bump-allocates `T` in the current chunk for a [`Box`], takes a
    /// +1 refcount on that chunk, and writes the value into the reservation.
    /// [`Box`] runs `T::drop` eagerly in its own `Drop`.
    ///
    /// When a ZST tag or payload reservation cannot fit in the current chunk,
    /// and the alignment-derived payload bound exceeds `max_normal_alloc`, the
    /// helper uses a dedicated oversized chunk without replacing the current
    /// chunk.
    ///
    /// Rejects alignments at or above [`Arena::smart_ptr_align_cap`]: such
    /// values cannot live inside the first [`CHUNK_ALIGN`] bytes of a
    /// chunk, which would break the header-recovery mask used by the
    /// smart pointers' `Drop` impls.
    #[inline(always)]
    fn impl_alloc_smart_with<T, F: FnOnce() -> T>(&self, f: F) -> Result<NonNull<T>, AllocError> {
        if self.rejects_smart_ptr_align(mem::align_of::<T>()) {
            return Err(AllocError::ALIGNMENT_TOO_LARGE);
        }
        loop {
            // A non-drop ZST allocation does not advance the bump cursor
            // (`try_alloc(0, _)` is a no-op), so back-to-back handouts
            // would never refill the chunk. The per-allocation handout
            // count draws down the pre-credited ref surplus; an unbounded
            // run could exhaust it (use-after-free) or underflow the
            // surplus reconciliation at retire (double-free). Pre-reserve
            // a 1-byte tag so each such handout advances the cursor,
            // bounding per-chunk handouts to the chunk capacity.
            let can_reserve_payload = const { mem::size_of::<T>() != 0 } || self.current().try_alloc(1, 1).is_some();
            if can_reserve_payload && let Some(reservation) = self.try_reserve_shared::<T>() {
                return Ok(init_smart_slot::<T, A, F>(reservation, f));
            }
            let wcp = worst_case_payload::<T>();
            if self.is_oversized(wcp) {
                return self.alloc_oversized_smart_with::<T, F>(wcp, f);
            }
            self.refill(wcp)?;
        }
    }

    /// Cold oversized-`Box` fallback for [`Self::impl_alloc_smart_with`].
    #[cold]
    #[inline(never)]
    fn alloc_oversized_smart_with<T, F: FnOnce() -> T>(&self, wcp: usize, f: F) -> Result<NonNull<T>, AllocError> {
        let (mutator, _chunk_ptr) = self.acquire_oversized_shared_mutator(wcp)?;
        let ticket = mutator
            .try_alloc_uninit::<T>()
            .expect("dedicated oversized chunk sized to fit one value");
        let reservation = SmartReservation::from_oversized(ticket, &mutator);
        let ptr = init_smart_slot::<T, A, F>(reservation, f);
        // `mutator` drops here, releasing its `+1`. The smart-pointer
        // `chunk_ref` taken above owns the surviving `+1`.
        drop(mutator);
        Ok(ptr)
    }

    /// Cold oversized fallback for [`Self::impl_alloc_smart_prefixed_with`].
    #[cold]
    #[inline(never)]
    fn alloc_oversized_smart_prefixed_with<S: Strong, T, F: FnOnce() -> T>(&self, wcp: usize, f: F) -> Result<NonNull<u8>, AllocError> {
        let (mutator, _chunk_ptr) = self.acquire_oversized_shared_mutator(wcp)?;
        let (ticket, _chunk) = mutator
            .try_alloc_strong_prefixed_value::<S, T>()
            .expect("dedicated oversized chunk sized to fit one smart value + strong prefix");
        let reservation = SmartReservation::from_oversized(ticket, &mutator);
        let ptr = init_smart_slot::<T, A, F>(reservation, f);
        drop(mutator);
        // The strong prefix was written (count = 1) and the chunk holds a fresh
        // +1 for this smart-pointer family.
        Ok(ptr.cast::<u8>())
    }
}

/// Writes the value produced by `f` into a `Box`, `Arc`, or `Rc` reservation.
/// Factored out of the normal and oversized allocation paths so every
/// closure-panic path runs the chunk-reference release guard.
#[inline(always)]
fn init_smart_slot<T, A: Allocator + Clone, F: FnOnce() -> T>(reservation: SmartReservation<Uninit<'_, T>, A>, f: F) -> NonNull<T> {
    reservation.init_with(|uninit| {
        let value = f();
        uninit.init_raw(value)
    })
}

/// Acquires one strong reference on a caller-owned live chunk and guards it.
#[inline(always)]
pub(crate) fn acquire_chunk_ref_from_mutator<A: Allocator + Clone>(
    mutator: &crate::internal::chunk_mutator::ChunkMutator<A>,
) -> ChunkRef<A> {
    let chunk_ptr = mutator
        .chunk_ptr()
        .expect("an oversized smart-pointer reservation requires a live chunk owner");
    acquire_chunk_ref::<A>(chunk_ptr)
}

/// Acquires one strong reference on a pinned chunk identified by its pointer.
///
/// Prefer [`acquire_chunk_ref_from_mutator`] for allocations held by a
/// [`ChunkMutator`](crate::internal::chunk_mutator::ChunkMutator).
///
/// The caller must keep an owner of `chunk_ptr` live across the increment and
/// guard adoption. Existing raw-pointer users are confined to paths that prove
/// this owner requirement at their call sites.
#[inline(always)]
pub(crate) fn acquire_chunk_ref<A: Allocator + Clone>(chunk_ptr: NonNull<Chunk<A>>) -> ChunkRef<A> {
    // SAFETY: The caller keeps a live owner of this chunk, such as the
    // temporary mutator used by oversized allocation, across the increment.
    // This helper adopts that fresh reference into a guard. The guard releases
    // it if initialization unwinds and transfers it to the smart owner on
    // successful initialization.
    unsafe {
        chunk_ptr.as_ref().inc_ref();
        ChunkRef::<A, Chunk<A>>::adopt(chunk_ptr)
    }
}

#[cfg(test)]
mod allocation_tests {
    use super::*;

    #[test]
    fn box_exact_normal_limit_uses_normal_chunk() {
        #[repr(align(8192))]
        struct WideZst;

        let arena = Arena::builder().max_normal_alloc(8192).build();
        let before = arena.stats();
        let boxed = arena.try_alloc_box(WideZst).unwrap();
        let after = arena.stats();

        assert_eq!(after.normal_chunks_allocated, before.normal_chunks_allocated + 1);
        assert_eq!(after.normal_chunks_reused, before.normal_chunks_reused);
        assert_eq!(after.oversized_chunks_allocated, before.oversized_chunks_allocated);
        assert_eq!(boxed.as_ptr().addr() % mem::align_of::<WideZst>(), 0);
    }

    #[test]
    fn exhausted_zst_tag_oversized_routing_preserves_current_chunk() {
        const SEEDED_CHUNK_BYTES: usize = 512;

        #[repr(align(8192))]
        struct WideZst;

        let arena = Arena::builder().with_capacity(SEEDED_CHUNK_BYTES).max_normal_alloc(8191).build();
        drop(arena.alloc_box(()));

        let remaining = usize::try_from(arena.stats().wasted_tail_bytes).unwrap();
        // Leave one byte so the first WideZst reserves its tag in the current
        // chunk before its aligned payload requires an oversized chunk.
        drop(arena.alloc_slice_fill_with(remaining - 1, |_| 0_u8));
        assert_eq!(arena.stats().wasted_tail_bytes, 1);
        let before = arena.stats();

        let first = arena.alloc_box(WideZst);
        let after_first = arena.stats();
        assert_eq!(after_first.oversized_chunks_allocated, before.oversized_chunks_allocated + 1);
        assert_eq!(after_first.normal_chunks_allocated, before.normal_chunks_allocated);
        assert_eq!(after_first.normal_chunks_reused, before.normal_chunks_reused);
        assert_eq!(first.as_ptr().addr() % mem::align_of::<WideZst>(), 0);
        drop(first);
        assert_eq!(arena.stats().wasted_tail_bytes, 0);

        let second = arena.alloc_box(WideZst);
        let after_second = arena.stats();
        assert_eq!(after_second.oversized_chunks_allocated, after_first.oversized_chunks_allocated + 1);
        assert_eq!(after_second.normal_chunks_allocated, before.normal_chunks_allocated);
        assert_eq!(after_second.normal_chunks_reused, before.normal_chunks_reused);
        assert_eq!(second.as_ptr().addr() % mem::align_of::<WideZst>(), 0);
    }

    #[test]
    fn box_unit_tag_is_committed_before_first_handout() {
        let arena = Arena::builder().byte_budget(512).with_capacity(512).build();
        let first = arena.try_alloc_box(()).unwrap();
        let second = arena.try_alloc_box(()).unwrap();
        assert_eq!(second.as_ptr().addr(), first.as_ptr().addr() + 1);
        let word = mem::size_of::<usize>();
        let header = 5 * word
            + if cfg!(any(test, feature = "stats")) {
                mem::size_of::<u32>()
            } else {
                0
            };
        assert_eq!(first.as_ptr().addr() % word, (header + 1) % word);
        assert_eq!(arena.local_shared_count.get(), 2);
    }

    #[derive(Clone, Copy)]
    #[repr(align(32))]
    struct Align32([u8; 32]);

    #[derive(Clone, Copy)]
    #[repr(align(64))]
    struct Align64([u8; 64]);

    #[test]
    fn lowered_alignment_guards_with_nonzero_sized_values() {
        let arena = Arena::new();
        arena.set_align_cap(64);
        expect_error(arena.try_alloc(Align64([7; 64])));
        expect_error(arena.try_alloc_box(Align32([9; 32])));
        expect_error(arena.try_alloc_rc(Align32([9; 32])));
        expect_error(arena.try_alloc_arc(Align32([9; 32])));
        expect_error(arena.try_alloc_slice_copy([Align64([7; 64])]));
        expect_error(arena.try_alloc_slice_clone([Align64([7; 64])]));
        expect_error(arena.try_alloc_slice_fill_with(2, |_| Align64([7; 64])));
        expect_error(arena.try_alloc_slice_fill_iter([Align64([7; 64])]));
        expect_error(arena.try_alloc_slice_copy_box([Align32([9; 32])]));
        expect_error(arena.try_alloc_slice_fill_with_box(2, |_| Align32([9; 32])));
        expect_error(arena.try_alloc_slice_fill_with_rc(2, |_| Align32([9; 32])));
        expect_error(arena.try_alloc_slice_fill_with_arc(2, |_| Align32([9; 32])));
        let unrestricted = Arena::new();
        assert_eq!(unrestricted.alloc(Align64([7; 64])).0, [7; 64]);
        assert_eq!(unrestricted.alloc_box(Align32([9; 32])).0, [9; 32]);
    }

    fn check<T>() {
        let align = mem::align_of::<T>();
        let prefix = 4_usize.div_ceil(align) * align;
        let payload = mem::size_of::<T>().max(1);
        assert_eq!(worst_case_payload::<T>(), mem::size_of::<T>() + align);
        assert_eq!(worst_case_strong_payload::<AtomicStrong, T>(), prefix + payload + align.max(4));
        assert_eq!(worst_case_strong_payload::<LocalStrong, T>(), prefix + payload + align);
    }

    #[test]
    fn exact_scalar_strong_prefix_geometry() {
        check::<()>();
        check::<u8>();
        check::<u16>();
        check::<u32>();
        check::<u64>();
        check::<u128>();
        check::<[u8; 65]>();
    }

    fn expect_error<T, E>(result: Result<T, E>) {
        let Err(_) = result else {
            panic!("the lowered alignment cap must reject this nonzero-sized value");
        };
        drop(result);
    }
}
