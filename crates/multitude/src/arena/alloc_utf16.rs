// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! UTF-16 string allocation helpers on [`Arena`].
//!
//! Public docs live on [`Arena`] itself. `Box<Utf16Str>`, `Rc<Utf16Str>`, and
//! `Arc<Utf16Str>` use a length-prefixed payload
//! (`[usize u16-count][u16 elements]`, prefix unaligned) and have thin 8-byte
//! handles on 64-bit targets. `Rc` and `Arc` additionally place a shared
//! strong count before the length.

use core::mem;
use core::ptr::{self, NonNull};

use allocator_api2::alloc::Allocator;

use super::alloc_prefixed::PREFIX_BYTES;
use super::alloc_value::acquire_chunk_ref;
use super::{Arena, ExpectAlloc};
use crate::internal::thin_dst::{AtomicStrong, LocalStrong, Strong};
use crate::strings::{Utf16Str, Utf16String};
use crate::{AllocError, Arc, Box, Rc};

/// Computes the checked length-prefixed UTF-16 payload layout.
///
/// The first result value is the full reservation size. The second is the
/// alignment required for the payload.
fn prefixed_utf16_layout(exact: usize) -> Result<(usize, usize), AllocError> {
    let elem_size = mem::size_of::<u16>();
    let elem_align = mem::align_of::<u16>();
    // At least `elem_align` payload bytes so the returned pointer
    // is strictly inside the chunk (smart-pointer recovery
    // invariant).
    let payload_bytes = exact.checked_mul(elem_size).ok_or(AllocError::CAPACITY_OVERFLOW)?.max(elem_align);
    let total = PREFIX_BYTES.checked_add(payload_bytes).ok_or(AllocError::CAPACITY_OVERFLOW)?;
    Ok((total, elem_align))
}

/// Runs an allocation callback after UTF-16 layout sizing succeeds.
///
/// The callback receives the complete reservation size and payload alignment.
fn with_prefixed_utf16_layout<T>(exact: usize, allocate: impl FnOnce(usize, usize) -> Result<T, AllocError>) -> Result<T, AllocError> {
    let (total, elem_align) = prefixed_utf16_layout(exact)?;
    allocate(total, elem_align)
}

#[test]
fn utf16_count_overflow_is_propagated_before_dispatching_any_allocation() {
    // This first value overflows unit-to-byte multiplication. The second fits
    // multiplication but overflows when the length prefix is added.
    for exact in [usize::MAX, usize::MAX / 2] {
        assert_eq!(
            with_prefixed_utf16_layout::<()>(exact, |_, _| panic!("overflow cannot dispatch an allocation")),
            Err(AllocError::CAPACITY_OVERFLOW)
        );
    }
}

#[test]
fn valid_utf16_layout_is_dispatched() {
    assert_eq!(
        with_prefixed_utf16_layout(7, |total, alignment| Ok((total, alignment))).unwrap(),
        (PREFIX_BYTES + 14, 2)
    );
}

#[test]
fn utf16_layout_callback_errors_are_forwarded() {
    let error = AllocError::ALIGNMENT_TOO_LARGE;
    assert_eq!(with_prefixed_utf16_layout::<()>(7, |_, _| Err(error)), Err(error));
}

#[test]
fn utf16_prefix_size_overflow_is_a_recoverable_plan_error() {
    assert_eq!(prefixed_utf16_layout(0).unwrap(), (PREFIX_BYTES + 2, 2));
    assert_eq!(prefixed_utf16_layout(7).unwrap(), (PREFIX_BYTES + 14, 2));
    prefixed_utf16_layout(usize::MAX / 2).unwrap_err();
    prefixed_utf16_layout(usize::MAX).unwrap_err();
}

#[cfg_attr(docsrs, doc(cfg(feature = "utf16")))]
impl<A: Allocator + Clone> Arena<A> {
    /// Copy `s` into a chunk and return an `Arc<Utf16Str>`.
    ///
    /// # Panics
    ///
    /// Panics if layout sizing or allocation fails. Use
    /// [`Self::try_alloc_utf16_str_arc`] for a fallible variant.
    ///
    /// # Example
    ///
    /// ```
    /// # #[cfg(feature = "utf16")]
    /// # {
    /// let arena = multitude::Arena::new();
    /// let value = arena.alloc_utf16_str_arc(widestring::utf16str!("wide"));
    /// assert_eq!(value.to_string(), "wide");
    /// # }
    /// ```
    #[must_use]
    #[inline]
    pub fn alloc_utf16_str_arc(&self, s: impl AsRef<widestring::Utf16Str>) -> Arc<Utf16Str, A>
    where
        A: Send + Sync,
    {
        self.try_alloc_utf16_str_arc(s).expect_alloc()
    }

    /// Fallible variant of [`Self::alloc_utf16_str_arc`].
    ///
    /// # Errors
    ///
    /// Returns [`AllocError`] if the backing allocator fails or if the source
    /// string is too large to allocate.
    ///
    /// # Example
    ///
    /// ```
    /// # #[cfg(feature = "utf16")]
    /// # {
    /// let arena = multitude::Arena::new();
    /// let Ok(value) = arena.try_alloc_utf16_str_arc(widestring::utf16str!("wide")) else {
    ///     panic!("allocation failed");
    /// };
    /// assert_eq!(value.to_string(), "wide");
    /// # }
    /// ```
    #[inline]
    pub fn try_alloc_utf16_str_arc(&self, s: impl AsRef<widestring::Utf16Str>) -> Result<Arc<Utf16Str, A>, AllocError>
    where
        A: Send + Sync,
    {
        self.impl_alloc_utf16_str_smart::<AtomicStrong>(s.as_ref())
    }

    /// Copy `s` into a chunk and return an `Rc<Utf16Str>` (non-atomic).
    ///
    /// # Panics
    ///
    /// Panics if layout sizing or allocation fails. Use
    /// [`Self::try_alloc_utf16_str_rc`] for a fallible variant.
    ///
    /// # Example
    ///
    /// ```
    /// # #[cfg(feature = "utf16")]
    /// # {
    /// let arena = multitude::Arena::new();
    /// let value = arena.alloc_utf16_str_rc(widestring::utf16str!("wide"));
    /// assert_eq!(value.to_string(), "wide");
    /// # }
    /// ```
    #[must_use]
    #[inline]
    pub fn alloc_utf16_str_rc(&self, s: impl AsRef<widestring::Utf16Str>) -> Rc<Utf16Str, A> {
        self.try_alloc_utf16_str_rc(s).expect_alloc()
    }

    /// Fallible variant of [`Self::alloc_utf16_str_rc`].
    ///
    /// # Errors
    ///
    /// Returns [`AllocError`] if the backing allocator fails or if the source
    /// string is too large to allocate.
    ///
    /// # Example
    ///
    /// ```
    /// # #[cfg(feature = "utf16")]
    /// # {
    /// let arena = multitude::Arena::new();
    /// let Ok(value) = arena.try_alloc_utf16_str_rc(widestring::utf16str!("wide")) else {
    ///     panic!("allocation failed");
    /// };
    /// assert_eq!(value.to_string(), "wide");
    /// # }
    /// ```
    #[inline]
    pub fn try_alloc_utf16_str_rc(&self, s: impl AsRef<widestring::Utf16Str>) -> Result<Rc<Utf16Str, A>, AllocError> {
        self.impl_alloc_utf16_str_smart::<LocalStrong>(s.as_ref())
    }

    /// Copy a `u16` code-unit slice into a strong-prefixed chunk allocation and
    /// adopt it into `S`'s thin UTF-16 string smart pointer ([`Arc<Utf16Str>`]
    /// or [`Rc<Utf16Str>`]). The payload is laid out like a `[u16]` slice;
    /// `Utf16Str` reinterprets it (its metadata is the `u16` length).
    #[inline]
    fn impl_alloc_utf16_str_smart<S: Strong>(&self, units: &widestring::Utf16Str) -> Result<S::Ptr<Utf16Str, A>, AllocError> {
        let thin = self.impl_alloc_prefixed_shared_arc::<S, u16>(units.as_slice())?;
        // SAFETY: `impl_alloc_prefixed_shared_arc` returns a thin pointer to a
        // `len`-prefixed `[u16]` payload whose chunk prefix holds a strong count
        // of 1 and whose chunk it took a `+1` on, all within the chunk's first
        // tile. `Utf16Str` and `[u16]` share that storage layout, so adopting it
        // as `S::Ptr<Utf16Str, A>` is sound — exactly `S::adopt`'s contract.
        Ok(unsafe { S::adopt::<Utf16Str, A>(thin.cast::<u8>()) })
    }

    /// Copy `s` into the arena and return a `Box<Utf16Str>`.
    ///
    /// # Panics
    ///
    /// Panics if layout sizing or allocation fails. Use
    /// [`Self::try_alloc_utf16_str_box`] for a fallible variant.
    ///
    /// # Example
    ///
    /// ```
    /// # #[cfg(feature = "utf16")]
    /// # {
    /// let arena = multitude::Arena::new();
    /// let value = arena.alloc_utf16_str_box(widestring::utf16str!("wide"));
    /// assert_eq!(value.to_string(), "wide");
    /// # }
    /// ```
    #[must_use]
    #[inline]
    pub fn alloc_utf16_str_box(&self, s: impl AsRef<widestring::Utf16Str>) -> Box<Utf16Str, A> {
        self.try_alloc_utf16_str_box(s).expect_alloc()
    }

    /// Fallible variant of [`Self::alloc_utf16_str_box`].
    ///
    /// # Errors
    ///
    /// Returns [`AllocError`] if the backing allocator fails or if the source
    /// string is too large to allocate.
    ///
    /// # Example
    ///
    /// ```
    /// # #[cfg(feature = "utf16")]
    /// # {
    /// let arena = multitude::Arena::new();
    /// let Ok(value) = arena.try_alloc_utf16_str_box(widestring::utf16str!("wide")) else {
    ///     panic!("allocation failed");
    /// };
    /// assert_eq!(value.to_string(), "wide");
    /// # }
    /// ```
    #[inline]
    pub fn try_alloc_utf16_str_box(&self, s: impl AsRef<widestring::Utf16Str>) -> Result<Box<Utf16Str, A>, AllocError> {
        self.impl_alloc_prefixed_shared::<u16>(s.as_ref().as_slice()).map(|ptr|
            // SAFETY: `impl_alloc_prefixed_shared::<u16>` returns a thin payload
            // pointer to UTF-16 units copied into the arena, with the element
            // count written into the metadata prefix and a fresh chunk `+1`
            // adopted. `Utf16Str` and `[u16]` share that length-prefixed layout,
            // so `Box::from_raw` reconstructs an owning `Box<Utf16Str>`.
            unsafe { Box::<Utf16Str, A>::from_raw(ptr.cast::<u8>()) })
    }

    /// Transcode `s` from UTF-8 to UTF-16 and return an `Arc<Utf16Str>`.
    ///
    /// # Panics
    ///
    /// Panics if layout sizing or allocation fails. Use
    /// [`Self::try_alloc_utf16_str_arc_from_str`] for a fallible variant.
    ///
    /// # Example
    ///
    /// ```
    /// # #[cfg(feature = "utf16")]
    /// # {
    /// let arena = multitude::Arena::new();
    /// let value = arena.alloc_utf16_str_arc_from_str("AΩ");
    /// assert_eq!(value.to_string(), "AΩ");
    /// # }
    /// ```
    #[must_use]
    #[inline]
    pub fn alloc_utf16_str_arc_from_str(&self, s: impl AsRef<str>) -> Arc<Utf16Str, A>
    where
        A: Send + Sync,
    {
        self.try_alloc_utf16_str_arc_from_str(s).expect_alloc()
    }

    /// Fallible variant of [`Self::alloc_utf16_str_arc_from_str`].
    ///
    /// # Errors
    ///
    /// Returns [`AllocError`] if the backing allocator fails or if the source
    /// string is too large to allocate.
    ///
    /// # Example
    ///
    /// ```
    /// # #[cfg(feature = "utf16")]
    /// # {
    /// let arena = multitude::Arena::new();
    /// let Ok(value) = arena.try_alloc_utf16_str_arc_from_str("AΩ") else {
    ///     panic!("allocation failed");
    /// };
    /// assert_eq!(value.to_string(), "AΩ");
    /// # }
    /// ```
    #[inline]
    pub fn try_alloc_utf16_str_arc_from_str(&self, s: impl AsRef<str>) -> Result<Arc<Utf16Str, A>, AllocError>
    where
        A: Send + Sync,
    {
        self.impl_alloc_utf16_prefixed_from_str_arc::<AtomicStrong>(s.as_ref())
    }

    /// Transcode `s` from UTF-8 to UTF-16 and return an `Rc<Utf16Str>` (non-atomic).
    ///
    /// # Panics
    ///
    /// Panics if layout sizing or allocation fails. Use
    /// [`Self::try_alloc_utf16_str_rc_from_str`] for a fallible variant.
    ///
    /// # Example
    ///
    /// ```
    /// # #[cfg(feature = "utf16")]
    /// # {
    /// let arena = multitude::Arena::new();
    /// let value = arena.alloc_utf16_str_rc_from_str("AΩ");
    /// assert_eq!(value.to_string(), "AΩ");
    /// # }
    /// ```
    #[must_use]
    #[inline]
    pub fn alloc_utf16_str_rc_from_str(&self, s: impl AsRef<str>) -> Rc<Utf16Str, A> {
        self.try_alloc_utf16_str_rc_from_str(s).expect_alloc()
    }

    /// Fallible variant of [`Self::alloc_utf16_str_rc_from_str`].
    ///
    /// # Errors
    ///
    /// Returns [`AllocError`] if the backing allocator fails or if the source
    /// string is too large to allocate.
    ///
    /// # Example
    ///
    /// ```
    /// # #[cfg(feature = "utf16")]
    /// # {
    /// let arena = multitude::Arena::new();
    /// let Ok(value) = arena.try_alloc_utf16_str_rc_from_str("AΩ") else {
    ///     panic!("allocation failed");
    /// };
    /// assert_eq!(value.to_string(), "AΩ");
    /// # }
    /// ```
    #[inline]
    pub fn try_alloc_utf16_str_rc_from_str(&self, s: impl AsRef<str>) -> Result<Rc<Utf16Str, A>, AllocError> {
        self.impl_alloc_utf16_prefixed_from_str_arc::<LocalStrong>(s.as_ref())
    }

    /// Transcode `s` from UTF-8 to UTF-16 and return a `Box<Utf16Str>`.
    ///
    /// # Panics
    ///
    /// Panics if layout sizing or allocation fails. Use
    /// [`Self::try_alloc_utf16_str_box_from_str`] for a fallible variant.
    ///
    /// # Example
    ///
    /// ```
    /// # #[cfg(feature = "utf16")]
    /// # {
    /// let arena = multitude::Arena::new();
    /// let value = arena.alloc_utf16_str_box_from_str("AΩ");
    /// assert_eq!(value.to_string(), "AΩ");
    /// # }
    /// ```
    #[must_use]
    #[inline]
    pub fn alloc_utf16_str_box_from_str(&self, s: impl AsRef<str>) -> Box<Utf16Str, A> {
        self.try_alloc_utf16_str_box_from_str(s).expect_alloc()
    }

    /// Fallible variant of [`Self::alloc_utf16_str_box_from_str`].
    ///
    /// # Errors
    ///
    /// Returns [`AllocError`] if the backing allocator fails or if the source
    /// string is too large to represent.
    ///
    /// # Example
    ///
    /// ```
    /// # #[cfg(feature = "utf16")]
    /// # {
    /// let arena = multitude::Arena::new();
    /// let Ok(value) = arena.try_alloc_utf16_str_box_from_str("AΩ") else {
    ///     panic!("allocation failed");
    /// };
    /// assert_eq!(value.to_string(), "AΩ");
    /// # }
    /// ```
    #[inline]
    pub fn try_alloc_utf16_str_box_from_str(&self, s: impl AsRef<str>) -> Result<Box<Utf16Str, A>, AllocError> {
        self.impl_alloc_utf16_prefixed_from_str(s.as_ref()).map(|ptr|
            // SAFETY: `impl_alloc_utf16_prefixed_from_str` transcodes `s` into
            // UTF-16 units in the arena, writes the element count into the
            // metadata prefix and adopts a fresh chunk `+1`. `Utf16Str` and
            // `[u16]` share that length-prefixed layout, so `Box::from_raw`
            // reconstructs an owning `Box<Utf16Str>`.
            unsafe { Box::<Utf16Str, A>::from_raw(ptr.cast::<u8>()) })
    }

    /// Create a new, empty growable [`Utf16String`](crate::strings::Utf16String) backed by this arena.
    ///
    /// # Example
    ///
    /// ```
    /// # #[cfg(feature = "utf16")]
    /// # {
    /// let arena = multitude::Arena::new();
    /// let mut value = arena.alloc_utf16_string();
    /// value.push('A');
    /// assert_eq!(value.to_string(), "A");
    /// # }
    /// ```
    #[must_use]
    #[inline]
    pub const fn alloc_utf16_string(&self) -> Utf16String<'_, A> {
        Utf16String::new_in(self)
    }

    /// Create a new growable arena-backed [`Utf16String`](crate::strings::Utf16String) with capacity.
    ///
    /// At least `cap` `u16` elements are pre-allocated.
    ///
    /// # Panics
    ///
    /// Panics if the backing allocator fails or if the requested capacity is
    /// too large to represent. Use
    /// [`Self::try_alloc_utf16_string_with_capacity`] for a fallible variant.
    ///
    /// # Example
    ///
    /// ```
    /// # #[cfg(feature = "utf16")]
    /// # {
    /// let arena = multitude::Arena::new();
    /// let value = arena.alloc_utf16_string_with_capacity(8);
    /// assert!(value.capacity() >= 8);
    /// # }
    /// ```
    #[must_use]
    #[inline]
    pub fn alloc_utf16_string_with_capacity(&self, cap: usize) -> Utf16String<'_, A> {
        Utf16String::with_capacity_in(cap, self)
    }

    /// Fallible variant of [`Self::alloc_utf16_string_with_capacity`].
    ///
    /// # Errors
    ///
    /// Returns [`AllocError`] if the backing allocator fails or if the
    /// requested code-unit capacity is too large to represent.
    ///
    /// # Example
    ///
    /// ```
    /// # #[cfg(feature = "utf16")]
    /// # {
    /// let arena = multitude::Arena::new();
    /// let Ok(value) = arena.try_alloc_utf16_string_with_capacity(8) else {
    ///     panic!("allocation failed");
    /// };
    /// assert!(value.capacity() >= 8);
    /// # }
    /// ```
    #[inline]
    pub fn try_alloc_utf16_string_with_capacity(&self, cap: usize) -> Result<Utf16String<'_, A>, AllocError> {
        Utf16String::try_with_capacity_in(cap, self)
    }

    /// Transcodes UTF-8 into a boxed UTF-16 payload.
    ///
    /// This helper owns the length-prefixed Box path. It checks layout, reserves
    /// the exact transcoded size, retains the chunk, writes the prefix and
    /// payload, and returns the payload pointer. The strong-prefixed smart owner
    /// path uses [`Self::impl_alloc_utf16_prefixed_from_str_arc`].
    #[inline(always)]
    fn impl_alloc_utf16_prefixed_from_str(&self, s: &str) -> Result<NonNull<u16>, AllocError> {
        // Precompute the exact UTF-16 length; it cannot exceed `s.len()`.
        // #[gamma::skip(try.propagate_to_unwrap, reason = "Each UTF16 unit count is bounded by the corresponding UTF8 byte count, so every partial sum is bounded by the valid str length")]
        let exact = s
            .chars()
            .try_fold(0_usize, |acc, c| acc.checked_add(c.len_utf16()))
            .ok_or(AllocError::CAPACITY_OVERFLOW)?;
        with_prefixed_utf16_layout(exact, |total, elem_align| {
            loop {
                if let Some((uninit, chunk_ptr)) = self.current().try_alloc_with_chunk(total, elem_align) {
                    let chunk_ref = self.acquire_current_chunk_ref(chunk_ptr);
                    let payload = transcode_utf16_into(uninit.as_non_null(), s, exact);
                    let _ = chunk_ref.forget();
                    return Ok(payload);
                }
                if self.is_oversized(total) {
                    return self.alloc_oversized_shared_with(
                        // #[gamma::skip(expr.increment, reason = "The usize prefix plus u16 payload is even; acquire_oversized adds word-minus-one slack and rounds to a word, so increasing this even minimum by one preserves the same rounded payload and allocation result")]
                        total,
                        |mutator, chunk_ptr| {
                            let (base, _chunk_unused) = mutator
                                .try_alloc_with_chunk(
                                    total,
                                    // #[gamma::skip(expr.decrement, reason = "This fresh chunk starts immediately after a pointer or AtomicU32 header, already aligned for u16; requesting alignment one instead of two preserves its first reservation address and size")]
                                    elem_align,
                                )
                                .expect("dedicated oversized chunk sized to fit utf-16 payload");
                            let chunk_ref = acquire_chunk_ref::<A>(chunk_ptr);
                            let payload = transcode_utf16_into(base.as_non_null(), s, exact);
                            let _ = chunk_ref.forget();
                            payload
                        },
                    );
                }
                self.refill(
                    // #[gamma::skip(expr.decrement, reason = "The UTF16 prefix, payload, and chunk header are even, so subtracting one cannot cross a power-of-two normal size-class boundary; the ratchet floor is unchanged and the request remains normal")]
                    total,
                )?;
            }
        })
    }

    /// Transcodes UTF-8 into a smart UTF-16 owner selected by `S`.
    ///
    /// This strong-prefixed path reserves shared ownership state and the slice
    /// length before transcoding the payload.
    #[inline(always)]
    fn impl_alloc_utf16_prefixed_from_str_arc<S: Strong>(&self, s: &str) -> Result<S::Ptr<Utf16Str, A>, AllocError> {
        let thin = self.alloc_utf16_prefixed_from_str_raw::<S>(s)?;
        // SAFETY: `alloc_utf16_prefixed_from_str_raw` returns a thin pointer to
        // a `len`-prefixed `[u16]` payload whose chunk prefix holds a strong
        // count of 1 and whose chunk it took a `+1` on, all within the chunk's
        // first tile. `Utf16Str` shares the `[u16]` storage layout, so adopting
        // it as `S::Ptr<Utf16Str, A>` is sound — exactly `S::adopt`'s contract.
        Ok(unsafe { S::adopt::<Utf16Str, A>(thin.cast::<u8>()) })
    }

    /// Raw UTF-8→UTF-16 transcode returning the thin `u16` payload pointer
    /// (before adoption). Split out so the single `S::adopt` lives in
    /// [`Self::impl_alloc_utf16_prefixed_from_str_arc`].
    #[inline(always)]
    fn alloc_utf16_prefixed_from_str_raw<S: Strong>(&self, s: &str) -> Result<NonNull<u16>, AllocError> {
        // The exact UTF-16 length cannot exceed `s.len()`.
        // #[gamma::skip(try.propagate_to_unwrap, reason = "Each UTF16 unit count is bounded by the corresponding UTF8 byte count, so every partial sum is bounded by the valid str length")]
        let exact = s
            .chars()
            .try_fold(0_usize, |acc, c| acc.checked_add(c.len_utf16()))
            .ok_or(AllocError::CAPACITY_OVERFLOW)?;
        let bytes_needed = super::alloc_prefixed::worst_case_strong_slice_payload::<S, u16>(exact);
        loop {
            if let Some((uninit, chunk_ptr)) = self.try_reserve_arc_slice::<S, u16>(exact) {
                let chunk_ref = self.acquire_current_chunk_ref(chunk_ptr);
                let payload = uninit.init_from_iter_ptr(s.encode_utf16());
                let _ = chunk_ref.forget();
                return Ok(payload.cast::<u16>());
            }
            if self.is_oversized(bytes_needed) {
                return self.alloc_oversized_shared_with(bytes_needed, |mutator, chunk_ptr| {
                    let (ticket, _chunk) = mutator
                        .try_alloc_arc_slice::<S, u16>(exact)
                        .expect("dedicated oversized chunk sized to fit utf-16 Arc payload");
                    let chunk_ref = acquire_chunk_ref::<A>(chunk_ptr);
                    let payload = ticket.init_from_iter_ptr(s.encode_utf16());
                    let _ = chunk_ref.forget();
                    payload.cast::<u16>()
                });
            }
            self.refill(bytes_needed)?;
        }
    }
}

/// Writes the `usize` element-count prefix at `base`, transcodes `s`
/// via `encode_utf16` into the `u16` payload immediately after, and
/// returns a thin pointer to the first payload element. `exact` must
/// match `s.chars().map(char::len_utf16).sum()` from a pre-walk.
#[expect(
    clippy::cast_ptr_alignment,
    reason = "see callers: `base + PREFIX_BYTES` is u16-aligned by construction"
)]
fn transcode_utf16_into(base: NonNull<u8>, s: &str, exact: usize) -> NonNull<u16> {
    // SAFETY: caller's reservation owns `PREFIX_BYTES + exact * 2` bytes
    // at `base`, `base + PREFIX_BYTES` is u16-aligned, the transcode
    // produces exactly `exact` units (matched by the pre-walk), and no
    // other reference points at this region.
    unsafe {
        ptr::write_unaligned(base.as_ptr().cast::<usize>(), exact);
        let payload_ptr = base.as_ptr().add(PREFIX_BYTES).cast::<u16>();
        let mut written = 0_usize;
        for u in s.encode_utf16() {
            debug_assert!(written < exact, "transcoded count exceeded pre-computed length");
            payload_ptr.add(written).write(u);
            written += 1;
        }
        debug_assert_eq!(written, exact, "transcoded count differed from pre-computed length");
        NonNull::new_unchecked(payload_ptr)
    }
}
