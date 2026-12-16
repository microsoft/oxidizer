// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! `LocalRc<[T]>` slice allocation helpers on [`LocalArena`].
//!
//! Public docs live on [`LocalArena`] itself.

use core::mem;
use core::pin::Pin;

use allocator_api2::alloc::Allocator;

use crate::internal::thin_dst::LocalStrong;
use crate::local_arena::ExpectAlloc;
use crate::local_arena::alloc_prefixed::worst_case_strong_slice_payload;
use crate::local_arena::reserve::SmartReservation;
use crate::{AllocError, LocalArena, LocalRc};

impl<A: Allocator + Clone> LocalArena<A> {
    /// Copy `slice` into a chunk and return an [`LocalRc`].
    ///
    /// # Panics
    ///
    /// Panics if the underlying allocator fails or if the `align_of::<T>()` is at least 32 KiB.
    /// Use [`Self::try_alloc_slice_copy_rc`] for a fallible variant.
    ///
    /// # Example
    ///
    /// ```
    /// let arena = multitude::LocalArena::new();
    /// let value = arena.alloc_slice_copy_rc([1, 2, 3]);
    /// assert_eq!(&*value, &[1, 2, 3]);
    /// ```

    /// Fallible variant of [`Self::alloc_slice_copy_rc`].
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
    /// let Ok(value) = arena.try_alloc_slice_copy_rc([1, 2, 3]) else {
    ///     panic!("allocation failed");
    /// };
    /// assert_eq!(&*value, &[1, 2, 3]);
    /// ```

    /// Clone every element of `slice` into a chunk and return an [`LocalRc`].
    ///
    /// # Panics
    ///
    /// Panics if the underlying allocator fails or if the `align_of::<T>()` is at least 32 KiB.
    /// May panic if `T::clone` panics; already-cloned elements are dropped before the
    /// panic propagates.
    ///
    /// # Example
    ///
    /// ```
    /// let arena = multitude::LocalArena::new();
    /// let value = arena.alloc_slice_clone_rc([String::from("a"), String::from("b")]);
    /// assert_eq!(&*value, &[String::from("a"), String::from("b")]);
    /// ```

    /// Fallible variant of [`Self::alloc_slice_clone_rc`].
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
    /// let Ok(value) = arena.try_alloc_slice_clone_rc([String::from("a"), String::from("b")]) else {
    ///     panic!("allocation failed");
    /// };
    /// assert_eq!(&*value, &[String::from("a"), String::from("b")]);
    /// ```

    /// Allocate a slice of `len` elements in a chunk via `f(i)`.
    ///
    /// # Panics
    ///
    /// Panics if the underlying allocator fails or if the `align_of::<T>()` is at least 32 KiB.
    /// If `f` panics, already-initialized elements are dropped (drop guard) and the
    /// panic propagates.
    ///
    /// # Example
    ///
    /// ```
    /// let arena = multitude::LocalArena::new();
    /// let value = arena.alloc_slice_fill_with_rc(3, |i| i + 1);
    /// assert_eq!(&*value, &[1, 2, 3]);
    /// ```

    /// Fallible variant of [`Self::alloc_slice_fill_with_rc`].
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
    /// let Ok(value) = arena.try_alloc_slice_fill_with_rc(3, |i| i + 1) else {
    ///     panic!("allocation failed");
    /// };
    /// assert_eq!(&*value, &[1, 2, 3]);
    /// ```

    /// Allocate a slice in a chunk and fill it from `iter`.
    ///
    /// # Panics
    ///
    /// Panics if the backing allocator fails or if the data alignment is at least 32 KiB.
    /// May also panic if the iterator yields fewer elements than its
    /// `ExactSizeIterator::len()` reported.
    ///
    /// # Example
    ///
    /// ```
    /// let arena = multitude::LocalArena::new();
    /// let value = arena.alloc_slice_fill_iter_rc([3, 1, 4]);
    /// assert_eq!(&*value, &[3, 1, 4]);
    /// ```

    /// Fallible variant of [`Self::alloc_slice_fill_iter_rc`].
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
    /// let Ok(value) = arena.try_alloc_slice_fill_iter_rc([3, 1, 4]) else {
    ///     panic!("allocation failed");
    /// };
    /// assert_eq!(&*value, &[3, 1, 4]);
    /// ```

    /// Copy `slice` into a chunk and return an [`LocalRc`].
    ///
    /// # Panics
    ///
    /// Panics if the underlying allocator fails or if `align_of::<T>()` is at least 32 KiB.
    /// Use [`Self::try_alloc_slice_copy_rc`] for a fallible variant.
    ///
    /// # Example
    ///
    /// ```
    /// let arena = multitude::LocalArena::new();
    /// let value = arena.alloc_slice_copy_rc([1, 2, 3]);
    /// assert_eq!(&*value, &[1, 2, 3]);
    /// ```
    pub fn alloc_slice_copy_rc<T: Copy>(&self, slice: impl AsRef<[T]>) -> LocalRc<[T], A> {
        self.try_alloc_slice_copy_rc::<T>(slice).expect_alloc()
    }

    /// Fallible variant of [`Self::alloc_slice_copy_rc`].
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
    /// let Ok(value) = arena.try_alloc_slice_copy_rc([1, 2, 3]) else {
    ///     panic!("allocation failed");
    /// };
    /// assert_eq!(&*value, &[1, 2, 3]);
    /// ```
    pub fn try_alloc_slice_copy_rc<T: Copy>(&self, slice: impl AsRef<[T]>) -> Result<LocalRc<[T], A>, AllocError> {
        self.impl_alloc_slice_smart_copy::<T>(slice.as_ref())
    }

    /// Clone every element of `slice` into a chunk and return an [`LocalRc`].
    ///
    /// # Panics
    ///
    /// Panics if the underlying allocator fails or if `align_of::<T>()` is at least 32 KiB.
    /// May panic if `T::clone` panics; already-cloned elements are dropped first.
    ///
    /// # Example
    ///
    /// ```
    /// let arena = multitude::LocalArena::new();
    /// let value = arena.alloc_slice_clone_rc([String::from("a"), String::from("b")]);
    /// assert_eq!(&*value, &[String::from("a"), String::from("b")]);
    /// ```
    pub fn alloc_slice_clone_rc<T: Clone>(&self, slice: impl AsRef<[T]>) -> LocalRc<[T], A> {
        self.try_alloc_slice_clone_rc::<T>(slice).expect_alloc()
    }

    /// Fallible variant of [`Self::alloc_slice_clone_rc`].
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
    /// let Ok(value) = arena.try_alloc_slice_clone_rc([String::from("a"), String::from("b")]) else {
    ///     panic!("allocation failed");
    /// };
    /// assert_eq!(&*value, &[String::from("a"), String::from("b")]);
    /// ```
    pub fn try_alloc_slice_clone_rc<T: Clone>(&self, slice: impl AsRef<[T]>) -> Result<LocalRc<[T], A>, AllocError> {
        let slice = slice.as_ref();
        self.impl_alloc_slice_smart_with::<T, _>(slice.len(), |i| slice[i].clone())
    }

    /// Allocate an [`LocalRc`] slice of `len` elements initialized by `f(i)`.
    ///
    /// # Panics
    ///
    /// Panics if the underlying allocator fails or if `align_of::<T>()` is at least 32 KiB.
    /// If `f` panics, already-initialized elements are dropped.
    ///
    /// # Example
    ///
    /// ```
    /// let arena = multitude::LocalArena::new();
    /// let value = arena.alloc_slice_fill_with_rc(3, |i| i + 1);
    /// assert_eq!(&*value, &[1, 2, 3]);
    /// ```
    pub fn alloc_slice_fill_with_rc<T, F>(&self, len: usize, f: F) -> LocalRc<[T], A>
    where
        F: FnMut(usize) -> T,
    {
        self.try_alloc_slice_fill_with_rc::<T, F>(len, f).expect_alloc()
    }

    /// Fallible variant of [`Self::alloc_slice_fill_with_rc`].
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
    /// let Ok(value) = arena.try_alloc_slice_fill_with_rc(3, |i| i + 1) else {
    ///     panic!("allocation failed");
    /// };
    /// assert_eq!(&*value, &[1, 2, 3]);
    /// ```
    pub fn try_alloc_slice_fill_with_rc<T, F>(&self, len: usize, f: F) -> Result<LocalRc<[T], A>, AllocError>
    where
        F: FnMut(usize) -> T,
    {
        self.impl_alloc_slice_smart_with::<T, F>(len, f)
    }

    /// Allocate a slice in a chunk and fill it from `iter`, returning an [`LocalRc`].
    ///
    /// # Panics
    ///
    /// Panics if the backing allocator fails or if the data alignment is at least 32 KiB.
    /// May also panic if the iterator yields fewer elements than reported.
    ///
    /// # Example
    ///
    /// ```
    /// let arena = multitude::LocalArena::new();
    /// let value = arena.alloc_slice_fill_iter_rc([3, 1, 4]);
    /// assert_eq!(&*value, &[3, 1, 4]);
    /// ```
    pub fn alloc_slice_fill_iter_rc<T, I>(&self, iter: I) -> LocalRc<[T], A>
    where
        I: IntoIterator<Item = T>,
        I::IntoIter: ExactSizeIterator,
    {
        self.try_alloc_slice_fill_iter_rc::<T, I>(iter).expect_alloc()
    }

    /// Fallible variant of [`Self::alloc_slice_fill_iter_rc`].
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
    /// let Ok(value) = arena.try_alloc_slice_fill_iter_rc([3, 1, 4]) else {
    ///     panic!("allocation failed");
    /// };
    /// assert_eq!(&*value, &[3, 1, 4]);
    /// ```
    pub fn try_alloc_slice_fill_iter_rc<T, I>(&self, iter: I) -> Result<LocalRc<[T], A>, AllocError>
    where
        I: IntoIterator<Item = T>,
        I::IntoIter: ExactSizeIterator,
    {
        let iter = iter.into_iter();
        let len = iter.len();
        self.impl_alloc_slice_smart_iter::<T, _>(len, iter)
    }

    /// Copies a slice into a `LocalRc`.
    ///
    /// No element drops run during initialization. The allocation prefix
    /// holds the initial strong count, and a separate guard retains the
    /// hosting local chunk.
    #[inline]
    fn impl_alloc_slice_smart_copy<T: Copy>(&self, src: &[T]) -> Result<LocalRc<[T], A>, AllocError> {
        let payload = self.alloc_slice_smart_copy_raw::<T>(src)?;
        // SAFETY: `alloc_slice_smart_copy_raw` fully initializes the slice.
        // The allocation prefix holds an initial strong count of one, and the
        // hosting local chunk received a separate reference. The pointer lies
        // in the chunk's first tile, satisfying `LocalRc::from_raw`.
        Ok(unsafe { LocalRc::from_raw(payload) })
    }

    /// Copies a slice and returns its thin payload pointer.
    ///
    /// The caller adopts the pointer. This keeps the sole `LocalRc::from_raw`
    /// call in [`Self::impl_alloc_slice_smart_copy`].
    #[inline]
    fn alloc_slice_smart_copy_raw<T: Copy>(&self, src: &[T]) -> Result<crate::internal::thin_dst::LocalPayload<A>, AllocError> {
        check_slice_rc_layout::<T, _>(self)?;
        self.alloc_strong_prefixed_copy::<T>(src)
    }

    /// Fills a `LocalRc` slice.
    ///
    /// The last owner drops `T` values before adopting the payload.
    #[inline]
    fn impl_alloc_slice_smart_with<T, F: FnMut(usize) -> T>(&self, len: usize, f: F) -> Result<LocalRc<[T], A>, AllocError> {
        let payload = self.alloc_slice_smart_with_raw::<T, F>(len, f)?;
        // SAFETY: `alloc_slice_smart_with_raw` fully initializes the slice.
        // The allocation prefix holds an initial strong count of one, and the
        // hosting local chunk received a separate reference. The pointer lies
        // in the chunk's first tile, satisfying `LocalRc::from_raw`.
        Ok(unsafe { LocalRc::from_raw(payload) })
    }

    /// Fills a slice and returns its thin payload pointer.
    ///
    /// The caller adopts the pointer. This keeps the sole `LocalRc::from_raw`
    /// call in [`Self::impl_alloc_slice_smart_with`].
    #[inline]
    fn alloc_slice_smart_with_raw<T, F: FnMut(usize) -> T>(
        &self,
        len: usize,
        f: F,
    ) -> Result<crate::internal::thin_dst::LocalPayload<A>, AllocError> {
        check_slice_rc_layout::<T, _>(self)?;
        if let Some(reservation) = self.try_reserve_strong_prefixed_slice::<T>(len) {
            return Ok(reservation.init_payload(|ticket| ticket.init_with_ptr(f)));
        }
        self.alloc_slice_smart_with_refill::<T, F>(len, f)
    }

    /// Refills or allocates oversized storage for closure-filled smart slices.
    #[cold]
    #[inline(never)]
    fn alloc_slice_smart_with_refill<T, F: FnMut(usize) -> T>(
        &self,
        len: usize,
        f: F,
    ) -> Result<crate::internal::thin_dst::LocalPayload<A>, AllocError> {
        let bytes_needed = worst_case_strong_slice_payload::<LocalStrong, T>(len);
        debug_assert!(
            bytes_needed >= core::mem::size_of::<T>().saturating_mul(len),
            "strong-prefixed slice refill hint omitted payload bytes"
        );
        loop {
            if let Some(reservation) = self.try_reserve_strong_prefixed_slice::<T>(len) {
                return Ok(reservation.init_payload(|ticket| ticket.init_with_ptr(f)));
            }
            // #[gamma::skip(cond.always_true, reason = "A dedicated oversized chunk and a normal chunk produce the same LocalRc slice layout and ownership")]
            if self.is_oversized(bytes_needed) {
                return self.alloc_oversized_shared_with(bytes_needed, |mutator, _chunk_ptr| {
                    let (ticket, _chunk) = mutator
                        .try_alloc_strong_prefixed_slice::<LocalStrong, T>(len)
                        .expect("dedicated oversized chunk sized to fit slice + strong prefix");
                    let reservation = SmartReservation::from_oversized(ticket, mutator);
                    reservation.init_payload(|ticket| ticket.init_with_ptr(f))
                });
            }
            self.refill(bytes_needed)?;
        }
    }

    #[inline]
    fn impl_alloc_slice_smart_iter<T, I: Iterator<Item = T>>(&self, len: usize, mut iter: I) -> Result<LocalRc<[T], A>, AllocError> {
        self.impl_alloc_slice_smart_with::<T, _>(len, move |_| {
            iter.next()
                .expect("caller violated ExactSizeIterator contract: iterator yielded fewer elements than reported")
        })
    }
}

impl<A: Allocator + Clone> LocalArena<A> {
    /// Allocate a pinned [`LocalRc`] slice of `len` elements initialized by `f(i)`.
    ///
    /// # Example
    ///
    /// ```
    /// let arena = multitude::LocalArena::new();
    /// let value = arena.alloc_slice_fill_with_rc_pin(3, |i| i + 1);
    /// assert_eq!(&*value, &[1, 2, 3]);
    /// ```
    pub fn alloc_slice_fill_with_rc_pin<T, F>(&self, len: usize, f: F) -> Pin<LocalRc<[T], A>>
    where
        F: FnMut(usize) -> T,
        A: 'static,
    {
        // SAFETY: the new owner has not been exposed or cloned.
        unsafe { LocalRc::pin_fresh(self.alloc_slice_fill_with_rc::<T, F>(len, f)) }
    }

    /// Fallible variant of [`Self::alloc_slice_fill_with_rc_pin`].
    ///
    /// # Errors
    ///
    /// See [`Self::try_alloc_slice_fill_with_rc`].
    ///
    /// # Example
    ///
    /// ```
    /// let arena = multitude::LocalArena::new();
    /// let Ok(value) = arena.try_alloc_slice_fill_with_rc_pin(3, |i| i + 1) else {
    ///     panic!("allocation failed");
    /// };
    /// assert_eq!(&*value, &[1, 2, 3]);
    /// ```
    pub fn try_alloc_slice_fill_with_rc_pin<T, F>(&self, len: usize, f: F) -> Result<Pin<LocalRc<[T], A>>, AllocError>
    where
        F: FnMut(usize) -> T,
        A: 'static,
    {
        self.try_alloc_slice_fill_with_rc::<T, F>(len, f).map(|owner| {
            // SAFETY: the new owner has not been exposed or cloned.
            unsafe { LocalRc::pin_fresh(owner) }
        })
    }
}

/// Up-front check for the `LocalRc<[T]>` slice family. Rejects
/// over-aligned `T` (would break the smart-pointer header recovery).
fn check_slice_rc_layout<T, A: Allocator + Clone>(arena: &LocalArena<A>) -> Result<(), AllocError> {
    if arena.rejects_smart_ptr_align(mem::align_of::<T>()) {
        return Err(AllocError::ALIGNMENT_TOO_LARGE);
    }
    Ok(())
}
