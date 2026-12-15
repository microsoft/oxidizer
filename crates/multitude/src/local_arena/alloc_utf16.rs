// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! UTF-16 string allocation helpers on [`LocalArena`].
//!
//! Public docs live on [`LocalArena`] itself. `LocalBox<Utf16Str>` and
//! `LocalRc<Utf16Str>` use a length-prefixed `[usize u16-count][u16 elements]`
//! payload. `LocalRc` additionally places its strong count before the length.

use core::mem;
use core::ptr::{self, NonNull};

use allocator_api2::alloc::Allocator;

use crate::internal::thin_dst::LocalStrong;
use crate::local_arena::ExpectAlloc;
use crate::local_arena::alloc_prefixed::PREFIX_BYTES;
use crate::local_arena::reserve::SmartReservation;
use crate::strings::{LocalUtf16String, Utf16Str};
use crate::{AllocError, LocalArena, LocalBox, LocalRc};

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
    // The first value overflows multiplication. The second fits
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
impl<A: Allocator + Clone> LocalArena<A> {
    /// Copy `s` into a chunk and return a [`LocalRc<Utf16Str>`](LocalRc).
    ///
    /// # Panics
    ///
    /// Panics if the backing allocator fails or the source string is too
    /// large to allocate.
    ///
    /// # Example
    ///
    /// ```
    /// # #[cfg(feature = "utf16")]
    /// # {
    /// let arena = multitude::LocalArena::new();
    /// let value = arena.alloc_utf16_str_rc(widestring::utf16str!("wide"));
    /// assert_eq!(value.to_string(), "wide");
    /// # }
    /// ```
    pub fn alloc_utf16_str_rc(&self, s: impl AsRef<widestring::Utf16Str>) -> LocalRc<Utf16Str, A> {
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
    /// let arena = multitude::LocalArena::new();
    /// let Ok(value) = arena.try_alloc_utf16_str_rc(widestring::utf16str!("wide")) else {
    ///     panic!("allocation failed");
    /// };
    /// assert_eq!(value.to_string(), "wide");
    /// # }
    /// ```
    pub fn try_alloc_utf16_str_rc(&self, s: impl AsRef<widestring::Utf16Str>) -> Result<LocalRc<Utf16Str, A>, AllocError> {
        self.impl_alloc_utf16_str_smart(s.as_ref().as_slice())
    }

    /// Copy a `u16` code-unit slice into a strong-prefixed chunk allocation and
    /// adopt it into `S`'s thin UTF-16 string smart pointer ([`LocalRc<Utf16Str>`]
    /// or [`LocalRc<Utf16Str>`]). The payload is laid out like a `[u16]` slice;
    /// `Utf16Str` reinterprets it (its metadata is the `u16` length).
    #[inline]
    fn impl_alloc_utf16_str_smart(&self, units: &[u16]) -> Result<LocalRc<Utf16Str, A>, AllocError> {
        let thin = self.alloc_strong_prefixed_copy::<u16>(units)?;
        // SAFETY: `alloc_strong_prefixed_copy` fully initializes a
        // length-prefixed `[u16]` payload. Its allocation prefix holds an
        // initial strong count of one, and a separate reference retains the
        // hosting local chunk. `Utf16Str` and `[u16]` share this layout.
        Ok(unsafe { LocalRc::from_raw(crate::internal::thin_dst::LocalPayload::new(thin.cast::<u8>())) })
    }

    /// Copy `s` into the arena and return a `LocalBox<Utf16Str>`.
    ///
    /// # Panics
    ///
    /// Panics if the backing allocator fails or the source string is too
    /// large to allocate.
    ///
    /// # Example
    ///
    /// ```
    /// # #[cfg(feature = "utf16")]
    /// # {
    /// let arena = multitude::LocalArena::new();
    /// let value = arena.alloc_utf16_str_box(widestring::utf16str!("wide"));
    /// assert_eq!(value.to_string(), "wide");
    /// # }
    /// ```
    pub fn alloc_utf16_str_box(&self, s: impl AsRef<widestring::Utf16Str>) -> LocalBox<Utf16Str, A> {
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
    /// let arena = multitude::LocalArena::new();
    /// let Ok(value) = arena.try_alloc_utf16_str_box(widestring::utf16str!("wide")) else {
    ///     panic!("allocation failed");
    /// };
    /// assert_eq!(value.to_string(), "wide");
    /// # }
    /// ```
    pub fn try_alloc_utf16_str_box(&self, s: impl AsRef<widestring::Utf16Str>) -> Result<LocalBox<Utf16Str, A>, AllocError> {
        self.impl_alloc_prefixed_shared::<u16>(s.as_ref().as_slice()).map(|ptr|
            // SAFETY: `impl_alloc_prefixed_shared::<u16>` returns a thin payload
            // pointer to UTF-16 units copied into the arena, with the element
            // count written into the metadata prefix and a fresh chunk `+1`
            // adopted. `Utf16Str` and `[u16]` share that length-prefixed layout,
            // so `LocalBox::from_raw` reconstructs an owning `LocalBox<Utf16Str>`.
            unsafe { LocalBox::<Utf16Str, A>::from_raw(crate::internal::thin_dst::LocalPayload::new(ptr.cast::<u8>())) })
    }

    /// Transcode `s` from UTF-8 to UTF-16 and return a [`LocalRc<Utf16Str>`](LocalRc).
    ///
    /// # Panics
    ///
    /// Panics if the backing allocator fails or the transcoded string is too
    /// large to allocate.
    ///
    /// # Example
    ///
    /// ```
    /// # #[cfg(feature = "utf16")]
    /// # {
    /// let arena = multitude::LocalArena::new();
    /// let value = arena.alloc_utf16_str_rc_from_str("AΩ");
    /// assert_eq!(value.to_string(), "AΩ");
    /// # }
    /// ```
    pub fn alloc_utf16_str_rc_from_str(&self, s: impl AsRef<str>) -> LocalRc<Utf16Str, A> {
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
    /// let arena = multitude::LocalArena::new();
    /// let Ok(value) = arena.try_alloc_utf16_str_rc_from_str("AΩ") else {
    ///     panic!("allocation failed");
    /// };
    /// assert_eq!(value.to_string(), "AΩ");
    /// # }
    /// ```
    pub fn try_alloc_utf16_str_rc_from_str(&self, s: impl AsRef<str>) -> Result<LocalRc<Utf16Str, A>, AllocError> {
        self.impl_alloc_utf16_prefixed_from_str_rc(s.as_ref())
    }

    /// Transcode `s` from UTF-8 to UTF-16 and return a `LocalBox<Utf16Str>`.
    ///
    /// # Panics
    ///
    /// Panics if the backing allocator fails or the transcoded string is too
    /// large to allocate.
    ///
    /// # Example
    ///
    /// ```
    /// # #[cfg(feature = "utf16")]
    /// # {
    /// let arena = multitude::LocalArena::new();
    /// let value = arena.alloc_utf16_str_box_from_str("AΩ");
    /// assert_eq!(value.to_string(), "AΩ");
    /// # }
    /// ```
    pub fn alloc_utf16_str_box_from_str(&self, s: impl AsRef<str>) -> LocalBox<Utf16Str, A> {
        self.try_alloc_utf16_str_box_from_str(s).expect_alloc()
    }

    /// Fallible variant of [`Self::alloc_utf16_str_box_from_str`].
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
    /// let arena = multitude::LocalArena::new();
    /// let Ok(value) = arena.try_alloc_utf16_str_box_from_str("AΩ") else {
    ///     panic!("allocation failed");
    /// };
    /// assert_eq!(value.to_string(), "AΩ");
    /// # }
    /// ```
    pub fn try_alloc_utf16_str_box_from_str(&self, s: impl AsRef<str>) -> Result<LocalBox<Utf16Str, A>, AllocError> {
        self.impl_alloc_utf16_prefixed_from_str(s.as_ref()).map(|ptr|
            // SAFETY: `impl_alloc_utf16_prefixed_from_str` transcodes `s` into
            // UTF-16 units in the arena, writes the element count into the
            // metadata prefix and adopts a fresh chunk `+1`. `Utf16Str` and
            // `[u16]` share that length-prefixed layout, so `LocalBox::from_raw`
            // reconstructs an owning `LocalBox<Utf16Str>`.
            unsafe { LocalBox::<Utf16Str, A>::from_raw(crate::internal::thin_dst::LocalPayload::new(ptr.cast::<u8>())) })
    }

    /// Create a new, empty growable [`LocalUtf16String`](crate::strings::LocalUtf16String) backed by this arena.
    ///
    /// # Example
    ///
    /// ```
    /// # #[cfg(feature = "utf16")]
    /// # {
    /// let arena = multitude::LocalArena::new();
    /// let mut value = arena.alloc_utf16_string();
    /// value.push('A');
    /// assert_eq!(value.to_string(), "A");
    /// # }
    /// ```
    pub const fn alloc_utf16_string(&self) -> LocalUtf16String<'_, A> {
        LocalUtf16String::new_in(self)
    }

    /// Create a new growable arena-backed [`LocalUtf16String`](crate::strings::LocalUtf16String) with capacity.
    ///
    /// At least `cap` `u16` elements are pre-allocated.
    ///
    /// # Panics
    ///
    /// Panics if the backing allocator fails. Use
    /// [`Self::try_alloc_utf16_string_with_capacity`] for a fallible variant.
    ///
    /// # Example
    ///
    /// ```
    /// # #[cfg(feature = "utf16")]
    /// # {
    /// let arena = multitude::LocalArena::new();
    /// let value = arena.alloc_utf16_string_with_capacity(8);
    /// assert!(value.capacity() >= 8);
    /// # }
    /// ```
    pub fn alloc_utf16_string_with_capacity(&self, cap: usize) -> LocalUtf16String<'_, A> {
        LocalUtf16String::with_capacity_in(cap, self)
    }

    /// Fallible variant of [`Self::alloc_utf16_string_with_capacity`].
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
    /// let arena = multitude::LocalArena::new();
    /// let Ok(value) = arena.try_alloc_utf16_string_with_capacity(8) else {
    ///     panic!("allocation failed");
    /// };
    /// assert!(value.capacity() >= 8);
    /// # }
    /// ```
    pub fn try_alloc_utf16_string_with_capacity(&self, cap: usize) -> Result<LocalUtf16String<'_, A>, AllocError> {
        LocalUtf16String::try_with_capacity_in(cap, self)
    }

    /// Shared body for `alloc_utf16_str_rc_from_str` /
    /// `alloc_utf16_str_box_from_str` (and their `try_*` siblings).
    ///
    /// Reserves a length-prefixed region (`[usize u16-count][u16 payload]`,
    /// payload `u16`-aligned, prefix unaligned) sized exactly to hold
    /// the UTF-16 transcoding of `s`, bumps the chunk's strong refcount
    /// by one for the new smart pointer, writes the prefix and
    /// in-place-transcoded `u16`s, and returns a thin `NonNull<u16>` to
    /// the first payload element.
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
                    let reservation = SmartReservation::from_current(uninit, self, chunk_ptr);
                    let payload = reservation.init_with(|ticket| transcode_utf16_into(ticket.as_non_null(), s, exact));
                    return Ok(payload);
                }
                if self.is_oversized(total) {
                    return self.alloc_oversized_shared_with(
                        // #[gamma::skip(expr.increment, reason = "The usize prefix plus u16 payload is even; acquire_oversized adds word-minus-one slack and rounds to a word, so increasing this even minimum by one preserves the same rounded payload and allocation result")]
                        total,
                        |mutator, _chunk_ptr| {
                            let (base, _chunk_unused) = mutator
                                .try_alloc_with_chunk(
                                    total,
                                    // #[gamma::skip(expr.decrement, reason = "LocalChunk starts its fresh payload at u16 alignment, so requesting one instead of two preserves the first reservation address and size")]
                                    elem_align,
                                )
                                .expect("dedicated oversized chunk sized to fit utf-16 payload");
                            SmartReservation::from_oversized(base, mutator)
                                .init_with(|ticket| transcode_utf16_into(ticket.as_non_null(), s, exact))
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

    /// Strong-prefixed `LocalRc<Utf16Str>`
    /// variant of [`Self::impl_alloc_utf16_prefixed_from_str`]: reserves
    /// a local strong count and slice-length prefix, transcodes `s`
    /// into the `u16` payload, and returns a thin pointer to the first
    /// payload element.
    /// Transcode `s` from UTF-8 to UTF-16 into a strong-prefixed chunk
    /// allocation and adopt it into `S`'s thin UTF-16 string smart pointer.
    #[inline]
    fn impl_alloc_utf16_prefixed_from_str_rc(&self, s: &str) -> Result<LocalRc<Utf16Str, A>, AllocError> {
        let thin = self.alloc_utf16_prefixed_from_str_raw(s)?;
        // SAFETY: `alloc_utf16_prefixed_from_str_raw` fully initializes the
        // length-prefixed `[u16]` payload. Its allocation prefix holds an
        // initial strong count of one, and a separate reference retains the
        // hosting local chunk. `Utf16Str` shares the `[u16]` layout.
        Ok(unsafe { LocalRc::from_raw(crate::internal::thin_dst::LocalPayload::new(thin.cast::<u8>())) })
    }

    /// Raw UTF-8→UTF-16 transcode returning the thin `u16` payload pointer
    /// (before adoption). Split out so the single `S::adopt` lives in
    /// [`Self::impl_alloc_utf16_prefixed_from_str_rc`].
    #[inline]
    fn alloc_utf16_prefixed_from_str_raw(&self, s: &str) -> Result<NonNull<u16>, AllocError> {
        // The exact UTF-16 length cannot exceed `s.len()`.
        // #[gamma::skip(try.propagate_to_unwrap, reason = "Each UTF16 unit count is bounded by the corresponding UTF8 byte count, so every partial sum is bounded by the valid str length")]
        let exact = s
            .chars()
            .try_fold(0_usize, |acc, c| acc.checked_add(c.len_utf16()))
            .ok_or(AllocError::CAPACITY_OVERFLOW)?;
        let bytes_needed = super::alloc_prefixed::worst_case_strong_slice_payload::<LocalStrong, u16>(exact);
        loop {
            if let Some(reservation) = self.try_reserve_strong_prefixed_slice::<u16>(exact) {
                let payload = reservation.init_with(|ticket| ticket.init_from_iter_ptr(s.encode_utf16()));
                return Ok(payload.cast::<u16>());
            }
            if self.is_oversized(bytes_needed) {
                return self.alloc_oversized_shared_with(bytes_needed, |mutator, _chunk_ptr| {
                    let (ticket, _chunk) = mutator
                        .try_alloc_strong_prefixed_slice::<LocalStrong, u16>(exact)
                        .expect("dedicated oversized chunk sized to fit utf-16 LocalRc payload");
                    let reservation = SmartReservation::from_oversized(ticket, mutator);
                    let payload = reservation.init_with(|ticket| ticket.init_from_iter_ptr(s.encode_utf16()));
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
#[allow(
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
