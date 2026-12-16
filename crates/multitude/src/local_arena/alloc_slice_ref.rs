// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! `&mut [T]` slice allocation helpers on [`LocalArena`].
//!
//! Public docs live on [`LocalArena`] itself.
//!
//! Shared `Result`-returning helpers keep ordinary reservation paths inline.
//! Cold refill and oversized allocation continuations stay out of line.

use core::mem;
use core::num::NonZero;
use core::ptr::NonNull;

use allocator_api2::alloc::Allocator;

use crate::local_arena::ExpectAlloc;
use crate::{Alloc, AllocError, LocalArena};

/// Rejects element alignments that no arena chunk can satisfy.
///
/// Borrowed slices do not need smart-pointer header recovery, so they allow
/// the full chunk alignment range.
#[inline(always)]
fn reject_over_aligned<T, A: Allocator + Clone>(arena: &LocalArena<A>) -> Result<(), AllocError> {
    if arena.rejects_chunk_align(mem::align_of::<T>()) {
        return Err(AllocError::ALIGNMENT_TOO_LARGE);
    }
    Ok(())
}

/// Computes the worst-case payload size for a borrowed slice.
///
/// The result includes value bytes and alignment padding. Overflow saturates
/// so the allocator reports the impossibly large request.
#[inline]
fn worst_case_slice_payload<T>(len: usize) -> usize {
    let value_bytes = mem::size_of::<T>().saturating_mul(len);
    value_bytes.saturating_add(mem::align_of::<T>())
}

/// Empty `&mut [T]` backed by a well-aligned dangling pointer.
///
/// Used by the `impl_alloc_slice_*` fast paths to bypass the reservation
/// machinery on `len == 0`: a length-0 reservation would otherwise trip
/// the zero-size probe-byte guard in `try_alloc` (which exists to keep
/// smart-pointer value pointers strictly inside the chunk for header
/// recovery). For a plain `&mut [T]` there is no header recovery, and
/// Rust permits a zero-length slice to alias a well-aligned dangling
/// pointer.
#[inline(always)]
fn empty_slice<'a, T>() -> &'a mut [T] {
    // SAFETY: `NonNull::<T>::dangling()` is well-aligned and non-null;
    // an empty `&mut [T]` is well-defined regardless of the pointer
    // value as long as alignment is correct.
    unsafe { core::slice::from_raw_parts_mut(NonNull::<T>::dangling().as_ptr(), 0) }
}

/// Adopts a fully initialized slice while preserving a length already known by
/// the caller.
///
/// # Safety
///
/// `slot` must contain exactly `len` initialized elements that the returned
/// [`Alloc`] may exclusively own.
unsafe fn adopt_slice_with_len<T>(slot: &mut [T], len: usize) -> Alloc<'_, [T]> {
    debug_assert_eq!(slot.len(), len);
    let ptr = slot.as_mut_ptr();
    // SAFETY: guaranteed by the caller.
    unsafe { Alloc::from_mut(core::slice::from_raw_parts_mut(ptr, len)) }
}

impl<A: Allocator + Clone> LocalArena<A> {
    /// Bump-allocate a copy of `slice` (element-by-element `Copy`) into the arena.
    ///
    /// Returns an owning [`Alloc<[T]>`](Alloc). Like [`Self::alloc`] but for
    /// slices of `T: Copy`.
    ///
    /// # Panics
    ///
    /// Panics if the underlying allocator fails or if `align_of::<T>()` is at least 64 KiB.
    /// Use [`Self::try_alloc_slice_copy`] for a fallible variant.
    ///
    /// # Example
    ///
    /// ```
    /// let arena = multitude::LocalArena::new();
    /// let value = arena.alloc_slice_copy([1, 2, 3]);
    /// assert_eq!(&*value, &[1, 2, 3]);
    /// ```
    #[must_use]
    #[inline]
    pub fn alloc_slice_copy<T: Copy>(&self, slice: impl AsRef<[T]>) -> Alloc<'_, [T]> {
        self.impl_alloc_slice_copy::<T>(slice.as_ref()).expect_alloc()
    }

    /// Fallible variant of [`Self::alloc_slice_copy`].
    ///
    /// # Errors
    ///
    /// Returns [`AllocError`] if the backing allocator fails or if the data alignment
    /// is at least 64 KiB.
    ///
    /// # Example
    ///
    /// ```
    /// let arena = multitude::LocalArena::new();
    /// let Ok(value) = arena.try_alloc_slice_copy([2, 4]) else {
    ///     panic!("allocation failed");
    /// };
    /// assert_eq!(&*value, &[2, 4]);
    /// ```
    #[inline]
    pub fn try_alloc_slice_copy<T: Copy>(&self, slice: impl AsRef<[T]>) -> Result<Alloc<'_, [T]>, AllocError> {
        self.impl_alloc_slice_copy::<T>(slice.as_ref())
    }

    /// Bump-allocate a slice and fill it with values pulled from `f`.
    ///
    /// Returns an owning [`Alloc<[T]>`](Alloc). The slice's elements are
    /// dropped when the [`Alloc`] is dropped.
    ///
    /// # Panics
    ///
    /// Panics if the underlying allocator fails or if `align_of::<T>()` is at least 64 KiB.
    /// Use [`Self::try_alloc_slice_fill_with`] for a fallible variant.
    ///
    /// If `f` panics, already-initialized elements are dropped and the panic
    /// propagates.
    ///
    /// # Example
    ///
    /// ```
    /// let arena = multitude::LocalArena::new();
    /// let value = arena.alloc_slice_fill_with(3, |i| i * 2);
    /// assert_eq!(&*value, &[0, 2, 4]);
    /// ```
    #[must_use]
    #[inline]
    pub fn alloc_slice_fill_with<T, F: FnMut(usize) -> T>(&self, len: usize, f: F) -> Alloc<'_, [T]> {
        self.impl_alloc_slice_fill_with::<T, F>(len, f).expect_alloc()
    }

    /// Fallible variant of [`Self::alloc_slice_fill_with`].
    ///
    /// # Errors
    ///
    /// Returns [`AllocError`] if the backing allocator fails or if the data alignment
    /// is at least 64 KiB.
    ///
    /// # Panics
    ///
    /// If `f` panics, already-initialized elements are dropped.
    ///
    /// # Example
    ///
    /// ```
    /// let arena = multitude::LocalArena::new();
    /// let Ok(value) = arena.try_alloc_slice_fill_with(3, |i| i + 1) else {
    ///     panic!("allocation failed");
    /// };
    /// assert_eq!(&*value, &[1, 2, 3]);
    /// ```
    #[inline]
    pub fn try_alloc_slice_fill_with<T, F: FnMut(usize) -> T>(&self, len: usize, f: F) -> Result<Alloc<'_, [T]>, AllocError> {
        self.impl_alloc_slice_fill_with::<T, F>(len, f)
    }

    /// Bump-allocate a slice by cloning each element of `slice` into the arena.
    ///
    /// Returns an owning [`Alloc<[T]>`](Alloc).
    ///
    /// # Panics
    ///
    /// Panics if the underlying allocator fails or if `align_of::<T>()` is at least 64 KiB.
    /// Use [`Self::try_alloc_slice_clone`] for a fallible variant.
    ///
    /// May panic if `T::clone` panics; already-cloned elements are dropped before the
    /// panic propagates.
    ///
    /// # Example
    ///
    /// ```
    /// let arena = multitude::LocalArena::new();
    /// let value = arena.alloc_slice_clone([String::from("a"), String::from("b")]);
    /// assert_eq!(value[1], "b");
    /// ```
    #[must_use]
    #[inline]
    pub fn alloc_slice_clone<T: Clone>(&self, slice: impl AsRef<[T]>) -> Alloc<'_, [T]> {
        self.impl_alloc_slice_clone::<T>(slice.as_ref()).expect_alloc()
    }

    /// Fallible variant of [`Self::alloc_slice_clone`].
    ///
    /// # Errors
    ///
    /// Returns [`AllocError`] if the backing allocator fails or if the data alignment
    /// is at least 64 KiB.
    ///
    /// # Panics
    ///
    /// May panic if a `T::clone` impl panics; already-cloned elements
    /// are dropped before the panic propagates.
    ///
    /// # Example
    ///
    /// ```
    /// let arena = multitude::LocalArena::new();
    /// let Ok(value) = arena.try_alloc_slice_clone([String::from("x")]) else {
    ///     panic!("allocation failed");
    /// };
    /// assert_eq!(value[0], "x");
    /// ```
    #[inline]
    pub fn try_alloc_slice_clone<T: Clone>(&self, slice: impl AsRef<[T]>) -> Result<Alloc<'_, [T]>, AllocError> {
        self.impl_alloc_slice_clone::<T>(slice.as_ref())
    }

    /// Bump-allocate a slice and fill it with values pulled from `iter`.
    ///
    /// Returns an owning [`Alloc<[T]>`](Alloc). The slice's elements are
    /// dropped when the [`Alloc`] is dropped.
    ///
    /// # Panics
    ///
    /// Panics if the underlying allocator fails or if `align_of::<T>()` is at least 64 KiB.
    /// Use [`Self::try_alloc_slice_fill_iter`] for a fallible variant.
    ///
    /// May also panic if the iterator yields fewer elements than its
    /// `ExactSizeIterator::len()` reported.
    ///
    /// # Example
    ///
    /// ```
    /// let arena = multitude::LocalArena::new();
    /// let value = arena.alloc_slice_fill_iter([1, 2, 3]);
    /// assert_eq!(&*value, &[1, 2, 3]);
    /// ```
    #[must_use]
    #[inline]
    pub fn alloc_slice_fill_iter<T, I>(&self, iter: I) -> Alloc<'_, [T]>
    where
        I: IntoIterator<Item = T>,
        I::IntoIter: ExactSizeIterator,
    {
        self.impl_alloc_slice_fill_iter::<T, I::IntoIter>(iter.into_iter()).expect_alloc()
    }

    /// Fallible variant of [`Self::alloc_slice_fill_iter`].
    ///
    /// # Errors
    ///
    /// Returns [`AllocError`] if the backing allocator fails or if the data alignment
    /// is at least 64 KiB.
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
    /// let Ok(value) = arena.try_alloc_slice_fill_iter([3, 2, 1]) else {
    ///     panic!("allocation failed");
    /// };
    /// assert_eq!(&*value, &[3, 2, 1]);
    /// ```
    #[inline]
    pub fn try_alloc_slice_fill_iter<T, I>(&self, iter: I) -> Result<Alloc<'_, [T]>, AllocError>
    where
        I: IntoIterator<Item = T>,
        I::IntoIter: ExactSizeIterator,
    {
        self.impl_alloc_slice_fill_iter::<T, I::IntoIter>(iter.into_iter())
    }

    /// Copies a slice and adopts it into an [`Alloc`].
    ///
    /// The raw helper writes a fresh arena slot before this wrapper takes
    /// ownership.
    #[inline(always)]
    fn impl_alloc_slice_copy<T: Copy>(&self, src: &[T]) -> Result<Alloc<'_, [T]>, AllocError> {
        let len = src.len();
        let slot = self.alloc_slice_copy_raw::<T>(src)?;
        // SAFETY: `alloc_slice_copy_raw` initialized exactly `src.len()`
        // elements in the unique arena slot returned.
        Ok(unsafe { adopt_slice_with_len(slot, len) })
    }

    /// Allocates a copied borrowed slice.
    ///
    /// The fallible public wrappers share this fast path. `T: Copy` requires
    /// no drop entry; refill failures return as [`AllocError`].
    #[inline(always)]
    fn alloc_slice_copy_raw<T: Copy>(&self, src: &[T]) -> Result<&mut [T], AllocError> {
        reject_over_aligned::<T, _>(self)?;
        let Some(len) = NonZero::new(src.len()) else {
            return Ok(empty_slice::<T>());
        };
        // A live slice has a representable byte size.
        let size = mem::size_of_val(src);
        let mut refilled = false;
        loop {
            if let Some(u) = self.try_reserve_local_slice_with_size::<T>(len.get(), size) {
                return Ok(u.init_copy_from_slice(src));
            }
            debug_assert!(!refilled, "the requested slice refill did not provide enough space for a retry");
            if let Some(slice) = self.refill_or_alloc_oversized_slice_copy::<T>(src, len)? {
                return Ok(slice);
            }
            // #[gamma::skip(stmt.delete_assign, assign_value.default, literal.bool_flip, reason = "Debug-only progress tracking flag read solely by debug_assert! to detect infinite refill loops")]
            refilled = true;
        }
    }

    /// Refills or allocates oversized storage for a slice copy.
    ///
    /// A normal refill returns `Ok(None)` for a caller retry. Oversized input
    /// returns the dedicated allocation immediately.
    #[cold]
    #[inline(never)]
    // Skipped because removing the refill side effect makes the caller's retry
    // loop infinite.
    fn refill_or_alloc_oversized_slice_copy<T: Copy>(&self, src: &[T], len: NonZero<usize>) -> Result<Option<&mut [T]>, AllocError> {
        debug_assert_eq!(src.len(), len.get());
        let refill_hint = worst_case_slice_payload::<T>(len.get());
        if self.is_oversized(refill_hint) {
            return Ok(
                // #[gamma::skip(option.some_to_none, expr.decrement, expr.increment, tag = "timeout", reason = "Adjacent conservative hints preserve the allocation. Returning None discards the completed dedicated allocation and makes the caller retry without making progress.")]
                Some(self.alloc_oversized_slice_copy::<T>(refill_hint, src)?),
            );
        }
        // #[gamma::skip(expr.decrement, expr.increment, reason = "The normal refill hint is a conservative placement request, so adjacent values preserve the allocation result.")]
        self.refill(refill_hint)?;
        Ok(None)
    }

    /// Allocates a copied slice in a dedicated oversized chunk.
    #[cold]
    #[inline(never)]
    #[expect(
        clippy::mut_from_ref,
        reason = "internal helper hands out a fresh, disjoint arena slot per call; the returned &mut is wrapped in an owning Alloc at the public boundary"
    )]
    fn alloc_oversized_slice_copy<T: Copy>(&self, refill_hint: usize, src: &[T]) -> Result<&mut [T], AllocError> {
        // #[gamma::skip(expr.decrement, expr.increment, reason = "Adjacent conservative hints preserve the dedicated slice allocation and its initialized length")]
        let mutator = self.acquire_oversized_local_mutator(refill_hint)?;
        let ticket = mutator
            .try_alloc_uninit_slice::<T>(src.len())
            .expect("dedicated oversized chunk sized to fit slice");
        let mut ptr = ticket.init_copy_from_slice_ptr(src);
        self.retain_oversized_local_mutator(mutator);
        // SAFETY: chunk retained in `retired_local` for `&self`.
        Ok(unsafe { ptr.as_mut() })
    }

    /// Clones a slice and adopts it into an [`Alloc`].
    #[inline(always)]
    fn impl_alloc_slice_clone<T: Clone>(&self, src: &[T]) -> Result<Alloc<'_, [T]>, AllocError> {
        let len = src.len();
        let slot = self.alloc_slice_clone_raw::<T>(src)?;
        // SAFETY: `alloc_slice_clone_raw` initialized exactly `src.len()`
        // elements in the unique arena slot returned.
        Ok(unsafe { adopt_slice_with_len(slot, len) })
    }

    /// Allocates a cloned borrowed slice.
    ///
    /// The fallible public wrappers share this `Result`-returning fast path.
    /// Reservation misses continue through the cold refill helper.
    #[inline(always)]
    fn alloc_slice_clone_raw<T: Clone>(&self, src: &[T]) -> Result<&mut [T], AllocError> {
        reject_over_aligned::<T, _>(self)?;
        let Some(len) = NonZero::new(src.len()) else {
            return Ok(empty_slice::<T>());
        };
        // See `alloc_slice_copy_raw`. Hoisted byte size lets the reservation
        // skip the `checked_mul` overflow guard.
        let size = mem::size_of_val(src);
        let mut refilled = false;
        loop {
            if let Some(u) = self.try_reserve_local_slice_with_size::<T>(len.get(), size) {
                return Ok(u.init_clone_from_slice(src));
            }
            debug_assert!(!refilled, "the requested slice refill did not provide enough space for a retry");
            if let Some(slice) = self.refill_or_alloc_oversized_slice_clone::<T>(src, len)? {
                return Ok(slice);
            }
            // #[gamma::skip(stmt.delete_assign, assign_value.default, literal.bool_flip, reason = "Debug-only progress tracking flag read solely by debug_assert! to detect infinite refill loops")]
            refilled = true;
        }
    }

    /// Refills or allocates oversized storage for a slice clone.
    ///
    /// See [`Self::refill_or_alloc_oversized_slice_copy`] for the split
    /// between normal refill and dedicated oversized allocation.
    #[cold]
    #[inline(never)]
    #[expect(
        clippy::mut_from_ref,
        reason = "internal helper hands out a fresh, disjoint arena slot per call; the returned &mut is wrapped in an owning Alloc at the public boundary"
    )]
    // Skipped because returning without refilling makes the retry loop infinite.
    fn refill_or_alloc_oversized_slice_clone<T: Clone>(&self, src: &[T], len: NonZero<usize>) -> Result<Option<&mut [T]>, AllocError> {
        debug_assert_eq!(src.len(), len.get());
        let refill_hint = worst_case_slice_payload::<T>(len.get());
        // #[gamma::skip(expr.decrement, expr.increment, reason = "Adjacent conservative hints preserve the dedicated-or-normal slice allocation and its initialized length")]
        if self.is_oversized(refill_hint) {
            // #[gamma::skip(expr.decrement, expr.increment, reason = "Adjacent conservative hints still provide the same slice.")]
            let mut ptr = self.alloc_oversized_local_with(refill_hint, |mutator| {
                let ticket = mutator
                    .try_alloc_uninit_slice::<T>(len.get())
                    .expect("dedicated oversized chunk sized to fit slice");
                ticket.init_with_ptr(|i| src[i].clone())
            })?;
            // SAFETY: chunk retained in `retired_local` for `&self`.
            return Ok(Some(unsafe { ptr.as_mut() }));
        }
        // #[gamma::skip(expr.decrement, expr.increment, reason = "The normal refill hint is a conservative placement request, so adjacent values preserve the allocation result.")]
        self.refill(refill_hint)?;
        Ok(None)
    }

    /// Fills a slice and adopts it into an [`Alloc`].
    #[inline(always)]
    fn impl_alloc_slice_fill_with<T, F: FnMut(usize) -> T>(&self, len: usize, f: F) -> Result<Alloc<'_, [T]>, AllocError> {
        let slot = self.alloc_slice_fill_with_raw::<T, F>(len, f)?;
        // SAFETY: `alloc_slice_fill_with_raw` initialized exactly `len`
        // elements in the unique arena slot returned.
        Ok(unsafe { adopt_slice_with_len(slot, len) })
    }

    /// Allocates a closure-filled borrowed slice.
    ///
    /// The refill continuation stays out of line so the common path does not
    /// materialize closure state.
    #[inline(always)]
    fn alloc_slice_fill_with_raw<T, F: FnMut(usize) -> T>(&self, len: usize, f: F) -> Result<&mut [T], AllocError> {
        reject_over_aligned::<T, _>(self)?;
        let Some(len) = NonZero::new(len) else {
            return Ok(empty_slice::<T>());
        };
        let refill_hint = worst_case_slice_payload::<T>(len.get());
        if let Some(u) = self.try_reserve_local_slice::<T>(len.get()) {
            return Ok(u.init_with(f));
        }
        self.alloc_slice_fill_with_refill(len, refill_hint, f)
    }

    /// Refills storage for a closure-filled borrowed slice.
    #[cold]
    #[inline(never)]
    #[expect(
        clippy::mut_from_ref,
        reason = "internal helper hands out a fresh, disjoint arena slot per call; the returned &mut is wrapped in an owning Alloc by impl_alloc_slice_fill_with"
    )]
    // Skipped because removing the refill side effect makes the retry loop
    // infinite.
    // #[gamma::skip(parameter.default_shadow, tag = "timeout", reason = "November 4 campaign: this mutation exceeded the test timeout")]
    fn alloc_slice_fill_with_refill<T, F: FnMut(usize) -> T>(
        &self,
        len: NonZero<usize>,
        refill_hint: usize,
        f: F,
    ) -> Result<&mut [T], AllocError> {
        let mut refilled = false;
        loop {
            if let Some(u) = self.try_reserve_local_slice::<T>(len.get()) {
                return Ok(u.init_with(f));
            }
            debug_assert!(
                !refilled,
                "the requested closure-filled slice refill did not provide enough space for a retry"
            );
            // #[gamma::skip(cond.always_true, expr.decrement, expr.increment, reason = "Dedicated and normal chunks are interchangeable for a successful allocation; selecting the adjacent route only changes internal chunk accounting.")]
            if self.is_oversized(refill_hint) {
                // #[gamma::skip(expr.decrement, expr.increment, reason = "Adjacent refill hints are conservative and do not change the initialized slice.")]
                let mut ptr = self.alloc_oversized_local_with(refill_hint, |mutator| {
                    let ticket = mutator
                        .try_alloc_uninit_slice::<T>(len.get())
                        .expect("dedicated oversized chunk sized to fit slice");
                    ticket.init_with_ptr(f)
                })?;
                // SAFETY: chunk retained in `retired_local` for `&self`.
                return Ok(unsafe { ptr.as_mut() });
            }
            // #[gamma::skip(expr.decrement, expr.increment, reason = "The normal refill hint is a conservative placement request, so adjacent values preserve the allocation result.")]
            self.refill(refill_hint)?;
            // #[gamma::skip(stmt.delete_assign, assign_value.default, literal.bool_flip, reason = "Debug-only progress tracking flag read solely by debug_assert! to detect infinite refill loops")]
            refilled = true;
        }
    }

    /// Fills a slice from an iterator and adopts it into an [`Alloc`].
    #[inline(always)]
    fn impl_alloc_slice_fill_iter<T, I: ExactSizeIterator<Item = T>>(&self, iter: I) -> Result<Alloc<'_, [T]>, AllocError> {
        reject_over_aligned::<T, _>(self)?;
        let len = iter.len();
        let slot = self.alloc_slice_fill_iter_raw::<T, I>(len, iter)?;
        // SAFETY: `alloc_slice_fill_iter_raw` initialized exactly `len`
        // elements in the unique arena slot returned.
        Ok(unsafe { adopt_slice_with_len(slot, len) })
    }

    /// Allocates an iterator-filled borrowed slice.
    ///
    /// The caller samples the iterator length once before this helper. The
    /// refill continuation stays out of line, and the iterator is consumed
    /// only on successful arms that return.
    #[inline(always)]
    fn alloc_slice_fill_iter_raw<T, I: Iterator<Item = T>>(&self, len: usize, iter: I) -> Result<&mut [T], AllocError> {
        let Some(len) = NonZero::new(len) else {
            // Drop the iterator without consuming it: the contract is
            // "fill `len` slots from the iterator", so a zero-length
            // fill consumes nothing.
            drop(iter);
            return Ok(empty_slice::<T>());
        };
        let refill_hint = worst_case_slice_payload::<T>(len.get());
        if let Some(u) = self.try_reserve_local_slice::<T>(len.get()) {
            return Ok(u.init_from_iter(iter));
        }
        self.alloc_slice_fill_iter_refill(len, refill_hint, iter)
    }

    /// Refills storage for an iterator-filled borrowed slice.
    #[cold]
    #[inline(never)]
    #[expect(
        clippy::mut_from_ref,
        reason = "internal helper hands out a fresh, disjoint arena slot per call; the returned &mut is wrapped in an owning Alloc by impl_alloc_slice_fill_iter"
    )]
    // Skipped because removing the refill side effect makes the retry loop
    // infinite.
    // #[gamma::skip(parameter.default_shadow, tag = "timeout", reason = "November 4 campaign: this mutation exceeded the test timeout")]
    fn alloc_slice_fill_iter_refill<T, I: Iterator<Item = T>>(
        &self,
        len: NonZero<usize>,
        refill_hint: usize,
        iter: I,
    ) -> Result<&mut [T], AllocError> {
        let mut refilled = false;
        loop {
            if let Some(u) = self.try_reserve_local_slice::<T>(len.get()) {
                return Ok(u.init_from_iter(iter));
            }
            debug_assert!(
                !refilled,
                "the requested iterator-filled slice refill did not provide enough space for a retry"
            );
            // #[gamma::skip(cond.always_true, expr.decrement, expr.increment, reason = "Dedicated and normal chunks are interchangeable for a successful allocation; selecting the adjacent route only changes internal chunk accounting.")]
            if self.is_oversized(refill_hint) {
                // #[gamma::skip(expr.decrement, expr.increment, reason = "Adjacent refill hints are conservative and do not change the initialized slice.")]
                let mut ptr = self.alloc_oversized_local_with(refill_hint, |mutator| {
                    let ticket = mutator
                        .try_alloc_uninit_slice::<T>(len.get())
                        .expect("dedicated oversized chunk sized to fit slice");
                    ticket.init_from_iter_ptr(iter)
                })?;
                // SAFETY: chunk retained in `retired_local` for `&self`.
                return Ok(unsafe { ptr.as_mut() });
            }
            // #[gamma::skip(expr.decrement, expr.increment, reason = "The normal refill hint is a conservative placement request, so adjacent values preserve the allocation result.")]
            self.refill(refill_hint)?;
            // #[gamma::skip(stmt.delete_assign, assign_value.default, literal.bool_flip, reason = "Debug-only progress tracking flag read solely by debug_assert! to detect infinite refill loops")]
            refilled = true;
        }
    }
}

#[cfg(test)]
mod tests {
    use core::num::NonZero;

    use super::{Alloc, LocalArena};

    #[test]
    fn fill_iter_raw_preserves_order_in_a_primed_arena() {
        let arena = LocalArena::new();
        let _prime = arena.alloc(0_u8);

        let slice = arena.alloc_slice_fill_iter_raw(3, [1_u8, 2, 3].into_iter()).unwrap();

        assert_eq!(slice, [1, 2, 3]);
    }

    #[test]
    fn oversized_clone_returns_the_initialized_slice_in_one_attempt() {
        // The inline String headers alone exceed this normal-allocation limit,
        // regardless of the separately owned string contents.
        let arena = LocalArena::builder().max_normal_alloc(4096).build();
        let input = alloc::vec![alloc::string::String::from("first"); 512];

        let slice = arena
            .refill_or_alloc_oversized_slice_clone(&input, NonZero::new(input.len()).unwrap())
            .unwrap()
            .unwrap();
        // SAFETY: the helper returns a fresh slice of initialized elements with no other owner.
        let slice = unsafe { Alloc::from_mut(slice) };

        assert_eq!(&*slice, input.as_slice());
    }

    #[test]
    fn oversized_copy_returns_the_initialized_slice_in_one_attempt() {
        // The payload and alignment padding exceed the smallest supported
        // normal-allocation limit.
        let arena = LocalArena::builder().max_normal_alloc(4096).build();
        let input = alloc::vec![7_u8; 4096];

        let slice = arena
            .refill_or_alloc_oversized_slice_copy(&input, NonZero::new(input.len()).unwrap())
            .unwrap()
            .unwrap();
        // SAFETY: the helper returns a fresh slice of initialized elements with no other owner.
        let slice = unsafe { Alloc::from_mut(slice) };

        assert_eq!(&*slice, input.as_slice());
    }
}

#[cfg(test)]
mod allocation_boundary_tests {
    use super::*;

    #[test]
    fn slice_cold_helpers_refill_before_returning_none() {
        let copy = LocalArena::new();
        let copy_input = [1_u8, 2, 3];
        assert!(
            copy.refill_or_alloc_oversized_slice_copy(&copy_input, NonZero::new(copy_input.len()).unwrap())
                .unwrap()
                .is_none()
        );
        assert!(copy.current().try_alloc_bytes(1).is_some());
        let clone = LocalArena::new();
        let clone_input = [1_u8, 2, 3];
        assert!(
            clone
                .refill_or_alloc_oversized_slice_clone(&clone_input, NonZero::new(clone_input.len()).unwrap())
                .unwrap()
                .is_none()
        );
        assert!(clone.current().try_alloc_bytes(1).is_some());
    }

    fn check<T>() {
        for len in [0, 1, 2, 7, 64, usize::MAX / mem::size_of::<T>().max(1), usize::MAX] {
            let expected = (mem::size_of::<T>() as u128) * (len as u128) + (mem::align_of::<T>() as u128);
            assert_eq!(worst_case_slice_payload::<T>(len), usize::try_from(expected).unwrap_or(usize::MAX));
        }
    }

    #[test]
    fn exact_reference_slice_hint_boundaries() {
        check::<()>();
        check::<u8>();
        check::<u16>();
        check::<u64>();
        check::<u128>();
        check::<[u8; 65]>();
    }

    #[test]
    fn fallible_maximum_byte_slice_reports_capacity_overflow() {
        let arena = LocalArena::new();
        let error = arena.try_alloc_slice_fill_with::<u8, _>(usize::MAX, |_| 0).unwrap_err();
        assert_eq!(error, AllocError::CAPACITY_OVERFLOW);
    }
}
