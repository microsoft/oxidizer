// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! `LocalBox<[T]>` slice allocation helpers on [`LocalArena`].
//!
//! Public docs live on [`LocalArena`] itself.

use core::mem;
use core::pin::Pin;
use core::ptr::NonNull;

use allocator_api2::alloc::Allocator;

use crate::internal::uninit::Uninit;
use crate::local_arena::ExpectAlloc;
use crate::local_arena::alloc_prefixed::worst_case_thin_slice_payload;
use crate::local_arena::reserve::SmartReservation;
use crate::{AllocError, LocalArena, LocalBox};

impl<A: Allocator + Clone> LocalArena<A> {
    /// Copy `slice` into the arena and return a [`LocalBox<[T], A>`](crate::LocalBox).
    ///
    /// The returned smart pointer is owned and mutable; its `Drop` runs
    /// `T::drop` on each element immediately when the smart pointer is
    /// dropped.
    ///
    /// # Panics
    ///
    /// Panics if the underlying allocator fails or if the `align_of::<T>()` is at least 32 KiB.
    /// Use [`Self::try_alloc_slice_copy_box`] for a fallible variant.
    ///
    /// # Example
    ///
    /// ```
    /// let arena = multitude::LocalArena::new();
    /// let value = arena.alloc_slice_copy_box([1, 2, 3]);
    /// assert_eq!(&*value, &[1, 2, 3]);
    /// ```
    #[must_use]
    #[inline]
    pub fn alloc_slice_copy_box<T: Copy>(&self, slice: impl AsRef<[T]>) -> LocalBox<[T], A> {
        let slice = slice.as_ref();
        (self.impl_alloc_slice_box_copy::<T>(slice)).expect_alloc()
    }

    /// Fallible variant of [`Self::alloc_slice_copy_box`].
    ///
    /// # Errors
    ///
    /// Returns [`AllocError`] if the backing allocator fails or if the data alignment
    /// is at least 32 KiB.
    ///
    /// # Example
    ///
    /// ```
    /// let arena = multitude::LocalArena::new();
    /// let Ok(value) = arena.try_alloc_slice_copy_box([1, 2, 3]) else {
    ///     panic!("allocation failed");
    /// };
    /// assert_eq!(&*value, &[1, 2, 3]);
    /// ```
    #[inline]
    pub fn try_alloc_slice_copy_box<T: Copy>(&self, slice: impl AsRef<[T]>) -> Result<LocalBox<[T], A>, AllocError> {
        self.impl_alloc_slice_box_copy::<T>(slice.as_ref())
    }

    /// Clone `slice` into an arena-backed [`LocalBox<[T], A>`](crate::LocalBox).
    ///
    /// # Panics
    ///
    /// Panics if the underlying allocator fails or if the `align_of::<T>()` is at least 32 KiB.
    /// Use [`Self::try_alloc_slice_clone_box`] for a fallible variant.
    ///
    /// May panic if `T::clone` panics; already-cloned elements are dropped before the
    /// panic propagates.
    ///
    /// # Example
    ///
    /// ```
    /// let arena = multitude::LocalArena::new();
    /// let value = arena.alloc_slice_clone_box([String::from("a"), String::from("b")]);
    /// assert_eq!(&*value, &[String::from("a"), String::from("b")]);
    /// ```
    #[inline]
    pub fn alloc_slice_clone_box<T: Clone>(&self, slice: impl AsRef<[T]>) -> LocalBox<[T], A> {
        let slice = slice.as_ref();
        (self.impl_alloc_slice_box_with::<T, _>(slice.len(), |i| slice[i].clone())).expect_alloc()
    }

    /// Fallible variant of [`Self::alloc_slice_clone_box`].
    ///
    /// # Errors
    ///
    /// Returns [`AllocError`] if the backing allocator fails or if the data alignment
    /// is at least 32 KiB.
    ///
    /// # Panics
    ///
    /// May panic if `T::clone` panics; already-cloned elements are
    /// dropped before the panic propagates.
    ///
    /// # Example
    ///
    /// ```
    /// let arena = multitude::LocalArena::new();
    /// let Ok(value) = arena.try_alloc_slice_clone_box([String::from("a"), String::from("b")]) else {
    ///     panic!("allocation failed");
    /// };
    /// assert_eq!(&*value, &[String::from("a"), String::from("b")]);
    /// ```
    #[inline]
    pub fn try_alloc_slice_clone_box<T: Clone>(&self, slice: impl AsRef<[T]>) -> Result<LocalBox<[T], A>, AllocError> {
        let slice = slice.as_ref();
        self.impl_alloc_slice_box_with::<T, _>(slice.len(), |i| slice[i].clone())
    }

    /// Allocate a slice of `len` elements, with element `i` produced by `f(i)`.
    ///
    /// Returns an owned, mutable [`LocalBox<[T], A>`](crate::LocalBox).
    ///
    /// # Panics
    ///
    /// Panics if the underlying allocator fails or if the `align_of::<T>()` is at least 32 KiB.
    /// Use [`Self::try_alloc_slice_fill_with_box`] for a fallible variant.
    ///
    /// If `f` panics, already-initialized elements are dropped and the panic
    /// propagates.
    ///
    /// # Example
    ///
    /// ```
    /// let arena = multitude::LocalArena::new();
    /// let value = arena.alloc_slice_fill_with_box(3, |i| i + 1);
    /// assert_eq!(&*value, &[1, 2, 3]);
    /// ```
    #[inline]
    pub fn alloc_slice_fill_with_box<T, F: FnMut(usize) -> T>(&self, len: usize, f: F) -> LocalBox<[T], A> {
        (self.impl_alloc_slice_box_with::<T, F>(len, f)).expect_alloc()
    }

    /// Fallible variant of [`Self::alloc_slice_fill_with_box`].
    ///
    /// # Errors
    ///
    /// Returns [`AllocError`] if the backing allocator fails or if the data alignment
    /// is at least 32 KiB.
    ///
    /// # Panics
    ///
    /// If `f` panics, already-initialized elements are dropped and the
    /// panic propagates.
    ///
    /// # Example
    ///
    /// ```
    /// let arena = multitude::LocalArena::new();
    /// let Ok(value) = arena.try_alloc_slice_fill_with_box(3, |i| i + 1) else {
    ///     panic!("allocation failed");
    /// };
    /// assert_eq!(&*value, &[1, 2, 3]);
    /// ```
    #[inline]
    pub fn try_alloc_slice_fill_with_box<T, F: FnMut(usize) -> T>(&self, len: usize, f: F) -> Result<LocalBox<[T], A>, AllocError> {
        self.impl_alloc_slice_box_with::<T, F>(len, f)
    }

    /// Allocate a slice and fill it with values pulled from `iter`.
    ///
    /// Returns an owned, mutable [`LocalBox<[T], A>`](crate::LocalBox).
    ///
    /// # Panics
    ///
    /// Panics if the underlying allocator fails or if the `align_of::<T>()` is at least 32 KiB.
    /// Use [`Self::try_alloc_slice_fill_iter_box`] for a fallible variant.
    ///
    /// May also panic if the iterator yields fewer elements than its
    /// `ExactSizeIterator::len()` reported.
    ///
    /// # Example
    ///
    /// ```
    /// let arena = multitude::LocalArena::new();
    /// let value = arena.alloc_slice_fill_iter_box([3, 1, 4]);
    /// assert_eq!(&*value, &[3, 1, 4]);
    /// ```
    #[inline]
    pub fn alloc_slice_fill_iter_box<T, I>(&self, iter: I) -> LocalBox<[T], A>
    where
        I: IntoIterator<Item = T>,
        I::IntoIter: ExactSizeIterator,
    {
        let iter = iter.into_iter();
        let len = iter.len();
        (self.impl_alloc_slice_box_iter::<T, _>(len, iter)).expect_alloc()
    }

    /// Fallible variant of [`Self::alloc_slice_fill_iter_box`].
    ///
    /// # Errors
    ///
    /// Returns [`AllocError`] if the backing allocator fails or if the data alignment
    /// is at least 32 KiB.
    ///
    /// # Panics
    ///
    /// Panics if the iterator yields fewer elements than its
    /// `ExactSizeIterator::len()` reported.
    ///
    /// # Example
    ///
    /// ```
    /// let arena = multitude::LocalArena::new();
    /// let Ok(value) = arena.try_alloc_slice_fill_iter_box([3, 1, 4]) else {
    ///     panic!("allocation failed");
    /// };
    /// assert_eq!(&*value, &[3, 1, 4]);
    /// ```
    #[inline]
    pub fn try_alloc_slice_fill_iter_box<T, I>(&self, iter: I) -> Result<LocalBox<[T], A>, AllocError>
    where
        I: IntoIterator<Item = T>,
        I::IntoIter: ExactSizeIterator,
    {
        let iter = iter.into_iter();
        let len = iter.len();
        self.impl_alloc_slice_box_iter::<T, _>(len, iter)
    }

    /// Copies a slice into a boxed arena allocation.
    ///
    /// `LocalBox::drop` drops the slice eagerly.
    #[inline]
    fn impl_alloc_slice_box_copy<T: Copy>(&self, src: &[T]) -> Result<LocalBox<[T], A>, AllocError> {
        // #[gamma::skip(expr.decrement, expr.increment, reason = "The check intentionally ignores the length; alignment alone governs boxed-slice compatibility")]
        check_slice_box_layout::<T, _>(self, src.len())?;
        let len = src.len();
        // Precompute byte size so the reservation helper skips checked_mul.
        let payload_bytes = mem::size_of_val(src);
        let payload = self.reserve_slice_box::<T>(len, payload_bytes, |uninit| uninit.init_copy_from_slice_ptr(src))?;
        // SAFETY: `reserve_slice_box` wrote the length prefix, initialized the
        // payload from `src`, and retained a fresh reference on the hosting
        // local chunk. The smart-pointer alignment check places this
        // allocation in the chunk's first tile, so masking recovers that
        // chunk. `LocalBox::from_raw` adopts the fresh reference.
        Ok(unsafe { LocalBox::from_raw(payload) })
    }

    /// Fills a boxed arena allocation with a closure.
    ///
    /// The reservation ticket drops any initialized prefix if `f` panics.
    #[inline]
    fn impl_alloc_slice_box_with<T, F: FnMut(usize) -> T>(&self, len: usize, f: F) -> Result<LocalBox<[T], A>, AllocError> {
        check_slice_box_layout::<T, _>(self, len)?;
        // Check overflow before the refill loop.
        let payload_bytes = mem::size_of::<T>().checked_mul(len).ok_or(AllocError::CAPACITY_OVERFLOW)?;
        let payload = self.reserve_slice_box::<T>(len, payload_bytes, |uninit| uninit.init_with_ptr(f))?;
        // SAFETY: `reserve_slice_box` wrote the length prefix, initialized all
        // `len` elements, and retained a fresh reference on the hosting
        // `LocalChunk`. The smart-pointer alignment check places this
        // allocation in the chunk's first tile, so `LocalBox::from_raw` can
        // recover that chunk.
        Ok(unsafe { LocalBox::from_raw(payload) })
    }

    /// LocalBox: iter-fill path (delegates to `_with`).
    #[inline]
    fn impl_alloc_slice_box_iter<T, I: Iterator<Item = T>>(&self, len: usize, mut iter: I) -> Result<LocalBox<[T], A>, AllocError> {
        self.impl_alloc_slice_box_with::<T, _>(len, move |_| {
            iter.next()
                .expect("caller violated ExactSizeIterator contract: iterator yielded fewer elements than reported")
        })
    }

    /// Reserve and initialize storage for a boxed slice.
    ///
    /// `payload_bytes` must equal `size_of::<T>() * len`. A reservation miss
    /// in the current chunk triggers a refill and retry for normal allocations.
    /// Oversized allocations use a dedicated chunk. Backing allocation errors
    /// return to the caller.
    ///
    /// If initialization panics, the temporary chunk reference is released.
    /// Space reserved in the current chunk is not rolled back and remains
    /// managed with that chunk.
    #[inline]
    fn reserve_slice_box<T>(
        &self,
        len: usize,
        payload_bytes: usize,
        init: impl FnOnce(Uninit<'_, [T]>) -> NonNull<[T]>,
    ) -> Result<crate::internal::thin_dst::LocalPayload<A>, AllocError> {
        debug_assert_eq!(payload_bytes, mem::size_of::<T>().wrapping_mul(len));
        // Width budget includes prefix + payload alignment slack +
        // payload bytes.
        // #[gamma::skip(expr.increment, reason = "One extra byte is conservative hint slack and does not affect the exact boxed-slice reservation or exposed length")]
        let bytes_needed = worst_case_thin_slice_payload::<T>(len);
        loop {
            // SAFETY: `payload_bytes == size_of::<T>() * len` per caller contract.
            let reserved = unsafe { self.try_reserve_shared_slice_with_size::<T>(len, payload_bytes) };
            if let Some(reservation) = reserved {
                return Ok(reservation.init_payload(init));
            }
            // #[gamma::skip(cond.always_true, reason = "A dedicated oversized chunk and a normal chunk produce the same boxed-slice layout and ownership")]
            if self.is_oversized(bytes_needed) {
                return self.alloc_oversized_shared_with(bytes_needed, |mutator, _chunk_ptr| {
                    let ticket = mutator
                        .try_alloc_uninit_slice_prefixed::<T>(len)
                        .expect("dedicated oversized chunk sized to fit slice");
                    let reservation = SmartReservation::from_oversized(ticket, mutator);
                    reservation.init_payload(init)
                });
            }
            self.refill(bytes_needed)?;
        }
    }
}

impl<A: Allocator + Clone> LocalArena<A> {
    /// Allocate a pinned [`LocalBox`] slice of `len` elements initialized by `f(i)`.
    ///
    /// Each element is pinned
    /// to its slot.
    ///
    /// # Panics
    ///
    /// See [`Self::alloc_slice_fill_with_box`].
    ///
    /// # Example
    ///
    /// ```
    /// let arena = multitude::LocalArena::new();
    /// let value = arena.alloc_slice_fill_with_box_pin(3, |i| i + 1);
    /// assert_eq!(&*value, &[1, 2, 3]);
    /// ```
    #[must_use]
    #[inline]
    pub fn alloc_slice_fill_with_box_pin<T, F: FnMut(usize) -> T>(&self, len: usize, f: F) -> Pin<LocalBox<[T], A>>
    where
        A: 'static,
    {
        LocalBox::into_pin(self.alloc_slice_fill_with_box::<T, F>(len, f))
    }

    /// Fallible variant of [`Self::alloc_slice_fill_with_box_pin`].
    ///
    /// # Errors
    ///
    /// See [`Self::try_alloc_slice_fill_with_box`].
    ///
    /// # Example
    ///
    /// ```
    /// let arena = multitude::LocalArena::new();
    /// let Ok(value) = arena.try_alloc_slice_fill_with_box_pin(3, |i| i + 1) else {
    ///     panic!("allocation failed");
    /// };
    /// assert_eq!(&*value, &[1, 2, 3]);
    /// ```
    #[inline]
    pub fn try_alloc_slice_fill_with_box_pin<T, F: FnMut(usize) -> T>(&self, len: usize, f: F) -> Result<Pin<LocalBox<[T], A>>, AllocError>
    where
        A: 'static,
    {
        self.try_alloc_slice_fill_with_box::<T, F>(len, f).map(LocalBox::into_pin)
    }
}

/// Checks the boxed-slice alignment.
///
/// The slice length uses a full-width prefix and over-alignment would prevent
/// smart-pointer header recovery.
#[inline]
fn check_slice_box_layout<T, A: Allocator + Clone>(arena: &LocalArena<A>, _len: usize) -> Result<(), AllocError> {
    if arena.rejects_smart_ptr_align(mem::align_of::<T>()) {
        return Err(AllocError::ALIGNMENT_TOO_LARGE);
    }
    Ok(())
}
