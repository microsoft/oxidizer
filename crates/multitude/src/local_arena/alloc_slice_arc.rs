// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! `LocalRc<[T]>` slice allocation helpers on [`LocalArena`].
//!
//! Public docs live on [`LocalArena`] itself.

use core::mem;
use core::pin::Pin;
use core::ptr::NonNull;

use allocator_api2::alloc::Allocator;

use super::alloc_prefixed::worst_case_strong_slice_payload;
use super::alloc_value::acquire_chunk_ref;
use super::{ExpectAlloc, LocalArena};
use crate::AllocError;
use crate::internal::thin_dst::{LocalStrong, Strong};
use crate::local_rc::LocalRc;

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

    // ===== `LocalRc<[T]>` mirror (non-atomic, no Send/Sync bound) =====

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
        self.impl_alloc_slice_smart_copy::<LocalStrong, T>(slice.as_ref())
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
        let s = slice.as_ref();
        self.impl_alloc_slice_smart_with::<LocalStrong, T, _>(s.len(), |i| s[i].clone())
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
        self.impl_alloc_slice_smart_with::<LocalStrong, T, F>(len, f)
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
        let it = iter.into_iter();
        let len = it.len();
        self.impl_alloc_slice_smart_iter::<LocalStrong, T, _>(len, it)
    }

    // ===== shared generic implementations (return a thin payload pointer) =====

    /// Copy path: no element-drop runs, but we take the family's chunk
    /// refcount and reserve the strong-count prefix. Adopts the finished
    /// payload into `S`'s `LocalRc` smart pointer.
    fn impl_alloc_slice_smart_copy<S: Strong, T: Copy>(&self, src: &[T]) -> Result<LocalRc<[T], A>, AllocError> {
        let thin = self.alloc_slice_smart_copy_raw::<S, T>(src)?;
        // SAFETY: `alloc_slice_smart_copy_raw` returns a thin pointer to a
        // fully-initialized `[T]` whose chunk prefix holds a strong count of 1
        // and whose hosting chunk it took a `+1` on; the pointer lies in the
        // chunk's first tile. That is exactly `S::adopt`'s contract.
        Ok(unsafe { LocalRc::from_raw(crate::internal::thin_dst::LocalPayload::new(thin)) })
    }

    /// Raw copy path returning the thin payload pointer (before adoption into a
    /// smart pointer). Split out so the single `S::adopt` lives in
    /// [`Self::impl_alloc_slice_smart_copy`].
    fn alloc_slice_smart_copy_raw<S: Strong, T: Copy>(&self, src: &[T]) -> Result<NonNull<u8>, AllocError> {
        check_slice_arc_layout::<T, _>(self)?;
        let len = src.len();
        // `src` is a live `&[T]`, so `size_of_val(src)` is a valid `usize`.
        let payload_bytes = mem::size_of_val(src);
        // SAFETY: `payload_bytes == size_of_val(src) == size_of::<T>() * len`,
        // the exact byte count `try_reserve_arc_slice_with_size` requires.
        if let Some((uninit, chunk_ptr)) = unsafe { self.try_reserve_arc_slice_with_size::<S, T>(len, payload_bytes) } {
            let chunk_ref = self.acquire_current_chunk_ref(chunk_ptr);
            let slice_ptr = uninit.init_copy_from_slice_ptr(src);
            let _ = chunk_ref.forget();
            return Ok(slice_ptr.cast::<u8>());
        }
        self.alloc_slice_smart_copy_refill::<S, T>(src, len, payload_bytes)
    }

    /// Cold continuation of [`Self::impl_alloc_slice_smart_copy`]: compute the
    /// worst-case refill hint, then refill (or fall back to a dedicated
    /// oversized chunk) and retry until the reservation succeeds or fails.
    #[cold]
    fn alloc_slice_smart_copy_refill<S: Strong, T: Copy>(
        &self,
        src: &[T],
        len: usize,
        payload_bytes: usize,
    ) -> Result<NonNull<u8>, AllocError> {
        let bytes_needed = worst_case_strong_slice_payload::<S, T>(len);
        loop {
            // SAFETY: `payload_bytes == size_of_val(src) == size_of::<T>() * len`.
            let reserved = unsafe { self.try_reserve_arc_slice_with_size::<S, T>(len, payload_bytes) };
            if let Some((uninit, chunk_ptr)) = reserved {
                let chunk_ref = self.acquire_current_chunk_ref(chunk_ptr);
                let slice_ptr = uninit.init_copy_from_slice_ptr(src);
                let _ = chunk_ref.forget();
                return Ok(slice_ptr.cast::<u8>());
            }
            if self.is_oversized(bytes_needed) {
                return self.alloc_oversized_shared_with(bytes_needed, |mutator, chunk_ptr| {
                    let (ticket, _chunk) = mutator
                        .try_alloc_arc_slice::<S, T>(len)
                        .expect("dedicated oversized chunk sized to fit slice + strong prefix");
                    let chunk_ref = acquire_chunk_ref::<A>(chunk_ptr);
                    let slice_ptr = ticket.init_copy_from_slice_ptr(src);
                    let _ = chunk_ref.forget();
                    slice_ptr.cast::<u8>()
                });
            }
            self.refill(bytes_needed)?;
        }
    }

    /// Closure-fill path: `T::drop` (if any) runs eagerly via
    /// `drop_in_place::<[T]>` on the smart pointer's last reference. Adopts the
    /// finished payload into `S`'s `LocalRc` smart pointer.
    fn impl_alloc_slice_smart_with<S: Strong, T, F: FnMut(usize) -> T>(&self, len: usize, f: F) -> Result<LocalRc<[T], A>, AllocError> {
        let thin = self.alloc_slice_smart_with_raw::<S, T, F>(len, f)?;
        // SAFETY: `alloc_slice_smart_with_raw` returns a thin pointer to a
        // fully-initialized `[T]` whose chunk prefix holds a strong count of 1
        // and whose hosting chunk it took a `+1` on; the pointer lies in the
        // chunk's first tile. That is exactly `S::adopt`'s contract.
        Ok(unsafe { LocalRc::from_raw(crate::internal::thin_dst::LocalPayload::new(thin)) })
    }

    /// Raw closure-fill path returning the thin payload pointer (before
    /// adoption). Split out so the single `S::adopt` lives in
    /// [`Self::impl_alloc_slice_smart_with`].
    fn alloc_slice_smart_with_raw<S: Strong, T, F: FnMut(usize) -> T>(&self, len: usize, f: F) -> Result<NonNull<u8>, AllocError> {
        check_slice_arc_layout::<T, _>(self)?;
        if let Some((uninit, chunk_ptr)) = self.try_reserve_arc_slice::<S, T>(len) {
            let chunk_ref = self.acquire_current_chunk_ref(chunk_ptr);
            let slice_ptr = uninit.init_with_ptr(f);
            let _ = chunk_ref.forget();
            return Ok(slice_ptr.cast::<u8>());
        }
        self.alloc_slice_smart_with_refill::<S, T, F>(len, f)
    }

    /// Cold continuation of [`Self::impl_alloc_slice_smart_with`]: compute the
    /// worst-case refill hint, then refill (or fall back to a dedicated
    /// oversized chunk) and retry until the reservation succeeds or fails.
    #[cold]
    fn alloc_slice_smart_with_refill<S: Strong, T, F: FnMut(usize) -> T>(&self, len: usize, f: F) -> Result<NonNull<u8>, AllocError> {
        let bytes_needed = worst_case_strong_slice_payload::<S, T>(len);
        let mut f = Some(f);
        loop {
            if let Some((uninit, chunk_ptr)) = self.try_reserve_arc_slice::<S, T>(len) {
                let chunk_ref = self.acquire_current_chunk_ref(chunk_ptr);
                let f = f.take().expect("with closure taken twice");
                let slice_ptr = uninit.init_with_ptr(f);
                let _ = chunk_ref.forget();
                return Ok(slice_ptr.cast::<u8>());
            }
            if self.is_oversized(bytes_needed) {
                let fclosure = f.take().expect("with closure taken twice");
                return self.alloc_oversized_shared_with(bytes_needed, |mutator, chunk_ptr| {
                    let (ticket, _chunk) = mutator
                        .try_alloc_arc_slice::<S, T>(len)
                        .expect("dedicated oversized chunk sized to fit slice + strong prefix");
                    let chunk_ref = acquire_chunk_ref::<A>(chunk_ptr);
                    let slice_ptr = ticket.init_with_ptr(fclosure);
                    let _ = chunk_ref.forget();
                    slice_ptr.cast::<u8>()
                });
            }
            self.refill(bytes_needed)?;
        }
    }

    fn impl_alloc_slice_smart_iter<S: Strong, T, I: Iterator<Item = T>>(
        &self,
        len: usize,
        mut iter: I,
    ) -> Result<LocalRc<[T], A>, AllocError> {
        self.impl_alloc_slice_smart_with::<S, T, _>(len, move |_| {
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
fn check_slice_arc_layout<T, A: Allocator + Clone>(arena: &LocalArena<A>) -> Result<(), AllocError> {
    if arena.rejects_smart_ptr_align(mem::align_of::<T>()) {
        return Err(AllocError::ALIGNMENT_TOO_LARGE);
    }
    Ok(())
}
