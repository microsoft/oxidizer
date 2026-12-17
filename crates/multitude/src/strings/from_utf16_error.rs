// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Error type for the byte-oriented UTF-16 string constructors.

use core::fmt;

/// Error from the byte-oriented UTF-16 string constructors.
///
/// Returned by
/// [`Arena::alloc_string_from_utf16le`](crate::Arena::alloc_string_from_utf16le)
/// and friends when the input byte slice is not valid UTF-16 — either it had
/// an odd length, or it contained an unpaired surrogate. The arena-bound
/// analog of [`std::string::FromUtf16Error`].
#[derive(Debug, Clone, Copy)]
/// ```
/// use multitude::Arena;
/// use multitude::strings::FromUtf16Error;
///
/// let arena = Arena::new();
/// let result: Result<_, FromUtf16Error> = arena.alloc_string_from_utf16le([0]);
/// assert!(result.is_err());
/// ```
pub struct FromUtf16Error(Cause);

/// Distinguishes malformed UTF-16 byte layouts for diagnostics.
#[derive(Debug, Clone, Copy)]
enum Cause {
    /// The input ends partway through a UTF-16 code unit.
    OddByteLength,
    /// The decoded stream contains an unpaired surrogate.
    UnpairedSurrogate,
}

impl FromUtf16Error {
    /// Creates an error for an incomplete final code unit.
    #[inline]
    pub(crate) const fn odd_byte_length() -> Self {
        Self(Cause::OddByteLength)
    }

    /// Creates an error for an invalid surrogate sequence.
    #[inline]
    pub(crate) const fn unpaired_surrogate() -> Self {
        Self(Cause::UnpairedSurrogate)
    }
}

impl PartialEq for FromUtf16Error {
    fn eq(&self, _other: &Self) -> bool {
        // The public type intentionally remains an opaque, equality-coincident
        // error. The cause affects diagnostics only.
        true
    }
}

impl Eq for FromUtf16Error {}

impl fmt::Display for FromUtf16Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let cause = match self.0 {
            Cause::OddByteLength => "odd byte length",
            Cause::UnpairedSurrogate => "unpaired surrogate",
        };
        write!(f, "invalid UTF-16: {cause}")
    }
}

impl core::error::Error for FromUtf16Error {}
