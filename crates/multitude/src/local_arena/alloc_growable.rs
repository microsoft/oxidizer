// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Growable container builders on [`LocalArena`]: [`LocalString`] and [`LocalVec`].
//!
//! All public methods are documented on [`LocalArena`] itself; this file
//! groups the family together to keep the central `mod.rs` smaller.

use allocator_api2::alloc::Allocator;

use crate::local_arena::ExpectAlloc;
use crate::strings::{FromUtf16Error, LocalString};
use crate::vec::LocalVec;
use crate::{AllocError, LocalArena};

impl<A: Allocator + Clone> LocalArena<A> {
    /// Create an empty arena-backed [`LocalString`](crate::strings::LocalString).
    ///
    /// Construction performs no allocation.
    ///
    /// # Example
    ///
    /// ```
    /// let arena = multitude::LocalArena::new();
    /// let mut s = arena.alloc_string();
    /// s.push_str("hello");
    /// assert_eq!(&*s, "hello");
    /// ```
    #[must_use]
    #[inline]
    pub const fn alloc_string(&self) -> LocalString<'_, A> {
        LocalString::new_in(self)
    }

    /// Create a new growable arena-backed [`LocalString`](crate::strings::LocalString) with capacity.
    ///
    /// At least `cap` bytes are pre-allocated.
    ///
    /// # Panics
    ///
    /// Panics if the backing allocator fails. Use
    /// [`Self::try_alloc_string_with_capacity`] for a fallible variant.
    ///
    /// # Example
    ///
    /// ```
    /// let arena = multitude::LocalArena::new();
    /// let mut s = arena.alloc_string_with_capacity(64);
    /// assert!(s.capacity() >= 64);
    /// s.push_str("preallocated");
    /// ```
    #[must_use]
    #[inline]
    pub fn alloc_string_with_capacity(&self, cap: usize) -> LocalString<'_, A> {
        LocalString::with_capacity_in(cap, self)
    }

    /// Fallible variant of [`Self::alloc_string_with_capacity`].
    ///
    /// # Errors
    ///
    /// Returns [`AllocError`] if the backing allocator fails.
    ///
    /// # Example
    ///
    /// ```
    /// let arena = multitude::LocalArena::new();
    /// let Ok(value) = arena.try_alloc_string_with_capacity(16) else {
    ///     panic!("allocation failed");
    /// };
    /// assert!(value.capacity() >= 16);
    /// ```
    #[inline]
    pub fn try_alloc_string_with_capacity(&self, cap: usize) -> Result<LocalString<'_, A>, AllocError> {
        // #[gamma::skip(expr.increment, reason = "Capacity is a lower bound; constructing with one extra byte satisfies the same API contract")]
        LocalString::try_with_capacity_in(cap, self)
    }

    /// Validate `bytes` as UTF-8 and copy them into an arena [`LocalString`].
    ///
    /// This is the arena-bound analog of
    /// [`std::string::String::from_utf8`] (taking a borrowed slice rather
    /// than an owning `LocalVec<u8>`).
    ///
    /// # Errors
    ///
    /// Returns a [`Utf8Error`](core::str::Utf8Error) if `bytes` is not valid
    /// UTF-8.
    ///
    /// # Panics
    ///
    /// Panics if the backing allocator fails. Allocation failure is reported
    /// via a panic, not the returned `Result`.
    ///
    /// # Example
    ///
    /// ```
    /// let arena = multitude::LocalArena::new();
    /// let value = arena
    ///     .alloc_string_from_utf8(b"hello")
    ///     .expect("valid UTF-8 example input");
    /// assert_eq!(&*value, "hello");
    /// ```
    pub fn alloc_string_from_utf8(&self, bytes: impl AsRef<[u8]>) -> Result<LocalString<'_, A>, core::str::Utf8Error> {
        let bytes = bytes.as_ref();
        Ok(LocalString::from_str_in(core::str::from_utf8(bytes)?, self))
    }

    /// Copy `bytes` into an arena [`LocalString`], replacing invalid UTF-8 with `U+FFFD`.
    ///
    /// This is the arena-bound analog of
    /// [`std::string::String::from_utf8_lossy`].
    ///
    /// # Panics
    ///
    /// Panics if the backing allocator fails.
    ///
    /// # Example
    ///
    /// ```
    /// let arena = multitude::LocalArena::new();
    /// let value = arena.alloc_string_from_utf8_lossy(b"a\xFFb");
    /// assert_eq!(&*value, "a\u{FFFD}b");
    /// ```
    #[must_use]
    pub fn alloc_string_from_utf8_lossy(&self, bytes: impl AsRef<[u8]>) -> LocalString<'_, A> {
        self.try_alloc_string_from_utf8_lossy(bytes).expect_alloc()
    }

    /// Fallible variant of [`Self::alloc_string_from_utf8_lossy`].
    ///
    /// # Errors
    ///
    /// Returns [`AllocError`] if the backing allocator fails.
    ///
    /// # Example
    ///
    /// ```
    /// let arena = multitude::LocalArena::new();
    /// let Ok(value) = arena.try_alloc_string_from_utf8_lossy(b"x\xFF") else {
    ///     panic!("allocation failed");
    /// };
    /// assert_eq!(&*value, "x\u{FFFD}");
    /// ```
    pub fn try_alloc_string_from_utf8_lossy(&self, bytes: impl AsRef<[u8]>) -> Result<LocalString<'_, A>, AllocError> {
        let bytes = bytes.as_ref();
        // Decode directly into the arena string; no intermediate global
        // allocation (unlike `str::from_utf8_lossy`'s owned `Cow`).
        let mut out = self.try_alloc_string_with_capacity(bytes.len())?;
        for chunk in bytes.utf8_chunks() {
            out.try_push_str(chunk.valid())?;
            if !chunk.invalid().is_empty() {
                out.try_push(char::REPLACEMENT_CHARACTER)?;
            }
        }
        Ok(out)
    }

    /// Copy presumed UTF-8 `bytes` into an arena [`LocalString`] without validation.
    ///
    /// This is the arena-bound analog of
    /// [`std::string::String::from_utf8_unchecked`].
    ///
    /// # Safety
    ///
    /// `bytes` must be valid UTF-8.
    ///
    /// # Panics
    ///
    /// Panics if the backing allocator fails.
    ///
    /// # Example
    ///
    /// ```
    /// let arena = multitude::LocalArena::new();
    /// // SAFETY: the byte string is valid UTF-8.
    /// let value = unsafe { arena.alloc_string_from_utf8_unchecked(b"valid") };
    /// assert_eq!(&*value, "valid");
    /// ```
    #[must_use]
    pub unsafe fn alloc_string_from_utf8_unchecked(&self, bytes: impl AsRef<[u8]>) -> LocalString<'_, A> {
        // SAFETY: the caller guarantees `bytes` is valid UTF-8.
        unsafe { self.try_alloc_string_from_utf8_unchecked(bytes) }.expect_alloc()
    }

    /// Fallible variant of [`Self::alloc_string_from_utf8_unchecked`].
    ///
    /// # Safety
    ///
    /// `bytes` must be valid UTF-8.
    ///
    /// # Errors
    ///
    /// Returns [`AllocError`] if the backing allocator fails.
    ///
    /// # Example
    ///
    /// ```
    /// let arena = multitude::LocalArena::new();
    /// // SAFETY: the byte string is valid UTF-8.
    /// let Ok(value) = (unsafe { arena.try_alloc_string_from_utf8_unchecked(b"valid") }) else {
    ///     panic!("allocation failed");
    /// };
    /// assert_eq!(&*value, "valid");
    /// ```
    pub unsafe fn try_alloc_string_from_utf8_unchecked(&self, bytes: impl AsRef<[u8]>) -> Result<LocalString<'_, A>, AllocError> {
        let bytes = bytes.as_ref();
        // SAFETY: the caller guarantees `bytes` is valid UTF-8.
        LocalString::try_from_str_in(unsafe { core::str::from_utf8_unchecked(bytes) }, self)
    }

    /// Decode native-endian UTF-16 `units` into a fresh arena [`LocalString`].
    ///
    /// This is the arena-bound analog of
    /// [`std::string::String::from_utf16`].
    ///
    /// # Errors
    ///
    /// Returns a [`DecodeUtf16Error`](core::char::DecodeUtf16Error) on the
    /// first unpaired surrogate.
    ///
    /// # Panics
    ///
    /// Panics if the backing allocator fails. Allocation failure is reported
    /// via a panic, not the returned `Result`.
    ///
    /// # Example
    ///
    /// ```
    /// let arena = multitude::LocalArena::new();
    /// let value = arena
    ///     .alloc_string_from_utf16([0x0041, 0x03A9])
    ///     .expect("valid UTF-16 example input");
    /// assert_eq!(&*value, "AΩ");
    /// ```
    pub fn alloc_string_from_utf16(&self, units: impl AsRef<[u16]>) -> Result<LocalString<'_, A>, core::char::DecodeUtf16Error> {
        let units = units.as_ref();
        let mut out = self.alloc_string_with_capacity(units.len());
        for unit in char::decode_utf16(units.iter().copied()) {
            out.push(unit?);
        }
        Ok(out)
    }

    /// Decode UTF-16 `units` into an arena [`LocalString`], replacing unpaired surrogates.
    ///
    /// Unpaired surrogates become `U+FFFD`. This is the arena-bound analog
    /// of [`std::string::String::from_utf16_lossy`].
    ///
    /// # Panics
    ///
    /// Panics if the backing allocator fails.
    ///
    /// # Example
    ///
    /// ```
    /// let arena = multitude::LocalArena::new();
    /// let value = arena.alloc_string_from_utf16_lossy([0x0041, 0xD800]);
    /// assert_eq!(&*value, "A\u{FFFD}");
    /// ```
    #[must_use]
    pub fn alloc_string_from_utf16_lossy(&self, units: impl AsRef<[u16]>) -> LocalString<'_, A> {
        self.try_alloc_string_from_utf16_lossy(units).expect_alloc()
    }

    /// Fallible variant of [`Self::alloc_string_from_utf16_lossy`].
    ///
    /// # Errors
    ///
    /// Returns [`AllocError`] if the backing allocator fails.
    ///
    /// # Example
    ///
    /// ```
    /// let arena = multitude::LocalArena::new();
    /// let Ok(value) = arena.try_alloc_string_from_utf16_lossy([0x0042, 0xD800]) else {
    ///     panic!("allocation failed");
    /// };
    /// assert_eq!(&*value, "B\u{FFFD}");
    /// ```
    pub fn try_alloc_string_from_utf16_lossy(&self, units: impl AsRef<[u16]>) -> Result<LocalString<'_, A>, AllocError> {
        let units = units.as_ref();
        let mut out = self.try_alloc_string_with_capacity(units.len())?;
        for unit in char::decode_utf16(units.iter().copied()) {
            out.try_push(unit.unwrap_or(char::REPLACEMENT_CHARACTER))?;
        }
        Ok(out)
    }

    /// Decode little-endian UTF-16 `bytes` into a fresh arena [`LocalString`].
    ///
    /// This is the arena-bound analog of
    /// [`std::string::String::from_utf16le`].
    ///
    /// # Errors
    ///
    /// Returns a [`FromUtf16Error`](FromUtf16Error) if `bytes`
    /// has an odd length or contains an unpaired surrogate.
    ///
    /// # Panics
    ///
    /// Panics if the backing allocator fails. Allocation failure is reported
    /// via a panic, not the returned `Result`.
    ///
    /// # Example
    ///
    /// ```
    /// let arena = multitude::LocalArena::new();
    /// let value = arena
    ///     .alloc_string_from_utf16le([b'A', 0, b'B', 0])
    ///     .expect("valid little-endian UTF-16 example input");
    /// assert_eq!(&*value, "AB");
    /// ```
    pub fn alloc_string_from_utf16le(&self, bytes: impl AsRef<[u8]>) -> Result<LocalString<'_, A>, FromUtf16Error> {
        self.alloc_string_from_utf16_bytes(bytes.as_ref(), false)
    }

    /// Decode big-endian UTF-16 `bytes` into a fresh arena [`LocalString`].
    ///
    /// This is the arena-bound analog of
    /// [`std::string::String::from_utf16be`].
    ///
    /// # Errors
    ///
    /// Returns a [`FromUtf16Error`](FromUtf16Error) if `bytes`
    /// has an odd length or contains an unpaired surrogate.
    ///
    /// # Panics
    ///
    /// Panics if the backing allocator fails. Allocation failure is reported
    /// via a panic, not the returned `Result`.
    ///
    /// # Example
    ///
    /// ```
    /// let arena = multitude::LocalArena::new();
    /// let value = arena
    ///     .alloc_string_from_utf16be([0, b'A', 0, b'B'])
    ///     .expect("valid big-endian UTF-16 example input");
    /// assert_eq!(&*value, "AB");
    /// ```
    pub fn alloc_string_from_utf16be(&self, bytes: impl AsRef<[u8]>) -> Result<LocalString<'_, A>, FromUtf16Error> {
        self.alloc_string_from_utf16_bytes(bytes.as_ref(), true)
    }

    /// Decode little-endian UTF-16 `bytes` into a fresh arena [`LocalString`].
    ///
    /// Odd trailing bytes and unpaired surrogates are replaced with `U+FFFD`. The
    /// arena-bound analog of [`std::string::String::from_utf16le_lossy`].
    ///
    /// # Panics
    ///
    /// Panics if the backing allocator fails.
    ///
    /// # Example
    ///
    /// ```
    /// let arena = multitude::LocalArena::new();
    /// let value = arena.alloc_string_from_utf16le_lossy([b'A', 0, 0]);
    /// assert_eq!(&*value, "A\u{FFFD}");
    /// ```
    #[must_use]
    pub fn alloc_string_from_utf16le_lossy(&self, bytes: impl AsRef<[u8]>) -> LocalString<'_, A> {
        self.alloc_string_from_utf16_bytes_lossy(bytes.as_ref(), false)
    }

    /// Fallible variant of [`Self::alloc_string_from_utf16le_lossy`].
    ///
    /// # Errors
    ///
    /// Returns [`AllocError`] if the backing allocator fails.
    ///
    /// # Example
    ///
    /// ```
    /// let arena = multitude::LocalArena::new();
    /// let Ok(value) = arena.try_alloc_string_from_utf16le_lossy([b'A', 0]) else {
    ///     panic!("allocation failed");
    /// };
    /// assert_eq!(&*value, "A");
    /// ```
    pub fn try_alloc_string_from_utf16le_lossy(&self, bytes: impl AsRef<[u8]>) -> Result<LocalString<'_, A>, AllocError> {
        self.try_alloc_string_from_utf16_bytes_lossy(bytes.as_ref(), false)
    }

    /// Decode big-endian UTF-16 `bytes` into a fresh arena [`LocalString`].
    ///
    /// Odd trailing bytes and unpaired surrogates are replaced with `U+FFFD`. The
    /// arena-bound analog of [`std::string::String::from_utf16be_lossy`].
    ///
    /// # Panics
    ///
    /// Panics if the backing allocator fails.
    ///
    /// # Example
    ///
    /// ```
    /// let arena = multitude::LocalArena::new();
    /// let value = arena.alloc_string_from_utf16be_lossy([0, b'A', 0]);
    /// assert_eq!(&*value, "A\u{FFFD}");
    /// ```
    #[must_use]
    pub fn alloc_string_from_utf16be_lossy(&self, bytes: impl AsRef<[u8]>) -> LocalString<'_, A> {
        self.alloc_string_from_utf16_bytes_lossy(bytes.as_ref(), true)
    }

    /// Fallible variant of [`Self::alloc_string_from_utf16be_lossy`].
    ///
    /// # Errors
    ///
    /// Returns [`AllocError`] if the backing allocator fails.
    ///
    /// # Example
    ///
    /// ```
    /// let arena = multitude::LocalArena::new();
    /// let Ok(value) = arena.try_alloc_string_from_utf16be_lossy([0, b'B']) else {
    ///     panic!("allocation failed");
    /// };
    /// assert_eq!(&*value, "B");
    /// ```
    pub fn try_alloc_string_from_utf16be_lossy(&self, bytes: impl AsRef<[u8]>) -> Result<LocalString<'_, A>, AllocError> {
        self.try_alloc_string_from_utf16_bytes_lossy(bytes.as_ref(), true)
    }

    /// Decodes byte-oriented UTF-16 with the selected byte order.
    ///
    /// `big_endian` selects how each pair of bytes becomes a code unit.
    fn alloc_string_from_utf16_bytes(&self, bytes: &[u8], big_endian: bool) -> Result<LocalString<'_, A>, FromUtf16Error> {
        if !bytes.len().is_multiple_of(2) {
            return Err(FromUtf16Error::odd_byte_length());
        }
        // #[gamma::skip(arith.div_to_mul, arith.div_to_rem, literal.int_decrement, literal.int_increment, reason = "This allocation is only an initial capacity estimate; the decoded output and subsequent vector growth do not depend on the estimate")]
        let mut out = self.alloc_string_with_capacity(bytes.len() / 2);
        let units = bytes.as_chunks::<2>().0.iter().map(|&raw| {
            if big_endian {
                u16::from_be_bytes(raw)
            } else {
                u16::from_le_bytes(raw)
            }
        });
        for unit in char::decode_utf16(units) {
            out.push(unit.map_err(|_decode_error| FromUtf16Error::unpaired_surrogate())?);
        }
        Ok(out)
    }

    /// Decodes byte-oriented UTF-16 lossily with the selected byte order.
    fn alloc_string_from_utf16_bytes_lossy(&self, bytes: &[u8], big_endian: bool) -> LocalString<'_, A> {
        self.try_alloc_string_from_utf16_bytes_lossy(bytes, big_endian).expect_alloc()
    }

    /// Fallible variant of [`Self::alloc_string_from_utf16_bytes_lossy`].
    fn try_alloc_string_from_utf16_bytes_lossy(&self, bytes: &[u8], big_endian: bool) -> Result<LocalString<'_, A>, AllocError> {
        if bytes.is_empty() {
            return Ok(self.alloc_string());
        }

        // The extra byte is an initial estimate. It is not guaranteed
        // capacity because replacement characters can require more UTF-8
        // bytes than the decoded input.
        // #[gamma::skip(arith.add_to_mul, arith.div_to_mul, arith.div_to_rem, literal.int_decrement, literal.int_increment, reason = "The initial UTF-16 lossy capacity estimate is not part of the contract; pushing replacement text grows as needed")]
        let mut out = self.try_alloc_string_with_capacity(bytes.len() / 2 + 1)?;
        let units = bytes.as_chunks::<2>().0.iter().map(|&raw| {
            if big_endian {
                u16::from_be_bytes(raw)
            } else {
                u16::from_le_bytes(raw)
            }
        });
        for unit in char::decode_utf16(units) {
            out.try_push(unit.unwrap_or(char::REPLACEMENT_CHARACTER))?;
        }
        if !bytes.len().is_multiple_of(2) {
            out.try_push(char::REPLACEMENT_CHARACTER)?;
        }
        Ok(out)
    }

    /// Create an empty arena-backed [`LocalVec`](crate::vec::LocalVec).
    ///
    /// Construction performs no allocation.
    ///
    /// # Example
    ///
    /// ```
    /// let arena = multitude::LocalArena::new();
    /// let mut v = arena.alloc_vec::<u32>();
    /// v.push(1);
    /// v.push(2);
    /// assert_eq!(v.as_slice(), &[1, 2]);
    /// ```
    #[must_use]
    #[inline]
    pub const fn alloc_vec<T>(&self) -> LocalVec<'_, T, A> {
        LocalVec::new_in(self)
    }

    /// Create a new growable arena-backed [`LocalVec`](crate::vec::LocalVec) with capacity.
    ///
    /// At least `cap` elements of capacity are pre-allocated.
    ///
    /// # Panics
    ///
    /// Panics if capacity allocation fails.
    /// Use [`Self::try_alloc_vec_with_capacity`] for a fallible variant.
    ///
    /// # Example
    ///
    /// ```
    /// let arena = multitude::LocalArena::new();
    /// let mut v = arena.alloc_vec_with_capacity::<u32>(100);
    /// assert!(v.capacity() >= 100);
    /// for i in 0..50 {
    ///     v.push(i);
    /// }
    /// ```
    #[must_use]
    #[inline]
    pub fn alloc_vec_with_capacity<T>(&self, cap: usize) -> LocalVec<'_, T, A> {
        LocalVec::with_capacity_in(cap, self)
    }

    /// Fallible variant of [`Self::alloc_vec_with_capacity`].
    ///
    /// # Errors
    ///
    /// Returns [`AllocError`] if capacity allocation fails.
    ///
    /// # Example
    ///
    /// ```
    /// let arena = multitude::LocalArena::new();
    /// let Ok(value) = arena.try_alloc_vec_with_capacity::<u32>(8) else {
    ///     panic!("allocation failed");
    /// };
    /// assert!(value.capacity() >= 8);
    /// ```
    #[inline]
    pub fn try_alloc_vec_with_capacity<T>(&self, cap: usize) -> Result<LocalVec<'_, T, A>, AllocError> {
        LocalVec::try_with_capacity_in(cap, self)
    }
}
