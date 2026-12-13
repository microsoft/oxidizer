// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Parsing field bytes into Rust scalar types.

#[cfg(all(not(any(test, feature = "std")), not(test)))]
use alloc::{string::String, vec::Vec};
#[cfg(test)]
use core::cell::Cell;
use core::convert::Infallible;
use core::error::Error as StdError;
use core::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, SocketAddrV4, SocketAddrV6};
use core::str;

#[cfg(any(test, feature = "compact_str"))]
use compact_str::CompactString;
use coseva_unsafe::bytes;

use crate::error::ErrorKind;

/// Convert a byte slice into a value.
///
/// This is the byte-slice counterpart to [`core::str::FromStr`]. It converts a
/// raw `&[u8]` into a value without requiring UTF-8 decoding first. Types that
/// parse directly from raw bytes (integers and floats, for example) implement
/// this trait directly. That skips UTF-8 decoding on bytes that are inspected
/// only as ASCII.
///
/// Implementations in this crate report failures through [`ErrorKind`],
/// except for conversions that cannot fail, which use
/// [`core::convert::Infallible`].
///
/// # Examples
///
/// ```
/// use coseva::FromBytes;
///
/// assert_eq!(u32::from_bytes(b"650706"), Ok(650_706));
/// assert_eq!(f64::from_bytes(b"-2.25"), Ok(-2.25));
/// assert_eq!(bool::from_bytes(b"true"), Ok(true));
/// assert!(u32::from_bytes(b"12a").is_err());
/// ```
pub trait FromBytes: Sized {
    /// Error returned when the bytes do not represent a valid value.
    ///
    /// Any error type works, just like [`core::str::FromStr`]. The bound lets
    /// a parser carry the failure as the source of a [`crate::Error`].
    /// Implementations with nothing type-specific to report can use
    /// [`ErrorKind`]. Every built-in conversion returns [`ErrorKind`], and a
    /// parser records it without allocating.
    type Err: StdError + Send + Sync + 'static;

    /// Convert `bytes` into a value.
    ///
    /// # Errors
    ///
    /// Returns [`Self::Err`] when `bytes` does not represent a valid value.
    fn from_bytes(bytes: &[u8]) -> Result<Self, Self::Err>;
}

/// Decode `bytes` as UTF-8 and report failure as [`ErrorKind`].
#[inline]
fn as_utf8(bytes: &[u8]) -> Result<&str, ErrorKind> {
    bytes::borrow_utf8(bytes).map_err(ErrorKind::InvalidUtf8)
}

/// Convert `bytes` through [`core::str::FromStr`] for the target type.
fn from_bytes_via_str<T: str::FromStr>(bytes: &[u8]) -> Result<T, ErrorKind> {
    as_utf8(bytes)?.parse().map_err(|_error| ErrorKind::InvalidValue)
}

trait DigitFromU8 {
    fn from_digit(digit: u8) -> Self;
}

impl DigitFromU8 for u8 {
    #[inline]
    fn from_digit(digit: u8) -> Self {
        digit
    }
}

impl DigitFromU8 for i8 {
    #[inline]
    fn from_digit(digit: u8) -> Self {
        digit.cast_signed()
    }
}

macro_rules! impl_digit_from_u8 {
    ($($t:ty),*) => {
        $(
            impl DigitFromU8 for $t {
                #[inline]
                fn from_digit(digit: u8) -> Self {
                    <$t>::from(digit)
                }
            }
        )*
    };
}

impl_digit_from_u8!(u16, u32, u64, u128, usize, i16, i32, i64, i128, isize);

/// Digits a parser takes in one step once a field has that many left.
const CHUNK_DIGITS: u32 = 8;
const CHUNK: usize = CHUNK_DIGITS as usize;

/// Conversion from the value of one chunk of digits, below `10^8`.
trait FromChunk {
    fn from_chunk(chunk: u32) -> Self;
}

impl FromChunk for u32 {
    #[inline]
    fn from_chunk(chunk: u32) -> Self {
        chunk
    }
}

impl FromChunk for i32 {
    #[inline]
    fn from_chunk(chunk: u32) -> Self {
        chunk.cast_signed()
    }
}

macro_rules! impl_from_chunk_lossless {
    ($($t:ty),*) => {
        $(
            impl FromChunk for $t {
                #[inline]
                fn from_chunk(chunk: u32) -> Self {
                    <$t>::from(chunk)
                }
            }
        )*
    };
}

impl_from_chunk_lossless!(u64, u128, i64, i128);

/// Types that can be too narrow to hold a chunk. Their parsers take chunks
/// only when the type always holds one, so the fallback never runs.
macro_rules! impl_from_chunk_fallible {
    ($($t:ty),*) => {
        $(
            impl FromChunk for $t {
                #[inline]
                fn from_chunk(chunk: u32) -> Self {
                    <$t>::try_from(chunk).unwrap_or(<$t>::MAX)
                }
            }
        )*
    };
}

impl_from_chunk_fallible!(u8, u16, usize, i8, i16, isize);

/// Parse four ASCII digits at once, or return `None` when any byte is not
/// a digit.
#[inline]
fn four_digits(chunk: [u8; 4]) -> Option<u32> {
    const ZEROS: u32 = u32::from_ne_bytes([b'0'; 4]);
    const TOP_BITS: u32 = u32::from_ne_bytes([0x80; 4]);
    const ABOVE_NINE: u32 = u32::from_ne_bytes([0x80 - b'9' - 1; 4]);

    let word = u32::from_le_bytes(chunk);
    let digits = word.wrapping_sub(ZEROS);
    if (digits | word.wrapping_add(ABOVE_NINE)) & TOP_BITS != 0 {
        // #[gamma::skip(return_value.default, reason = "Option::default() is exactly None")]
        return None;
    }
    let pairs = digits.wrapping_mul(10).wrapping_add(digits >> 8);
    let hi = pairs & 0xFF;
    let lo = (pairs >> 16) & 0xFF;
    Some(hi * 100 + lo)
}

/// Parse eight ASCII digits at once, or return `None` when any byte is not
/// a digit.
#[inline]
fn eight_digits(chunk: [u8; CHUNK]) -> Option<u32> {
    const ZEROS: u64 = u64::from_ne_bytes([b'0'; CHUNK]);
    const TOP_BITS: u64 = u64::from_ne_bytes([0x80; CHUNK]);
    /// Lifts `b'9'` to `0x7F`, so any byte above it reaches the top bit.
    const ABOVE_NINE: u64 = u64::from_ne_bytes([0x80 - b'9' - 1; CHUNK]);

    // The first digit lands in the low byte whatever the target's order.
    let word = u64::from_le_bytes(chunk);
    let digits = word.wrapping_sub(ZEROS);
    // The lowest non-digit byte sets its own top bit in one of the two: one
    // below `b'0'` or at least `0x80 + b'0'` when `b'0'` is subtracted, and
    // any other above `b'9'` when it is lifted. Bytes below it are digits,
    // so no borrow or carry reaches it first.
    if (digits | word.wrapping_add(ABOVE_NINE)) & TOP_BITS != 0 {
        // #[gamma::skip(return_value.default, reason = "Option::default() is exactly None")]
        return None;
    }
    // Lemire SWAR reduction using 32-bit-immediate multiplies to keep
    // register pressure low (4 64-bit constants instead of 6):
    // 8 digits -> 4 pairs (0..99) -> 2 quads (0..9999) -> 1 u32.
    let pairs = (digits.wrapping_mul(10 * 256 + 1) >> 8) & 0x00FF_00FF_00FF_00FF;
    let quads = pairs.wrapping_mul(100 * 65_536 + 1) >> 16;
    Some(((quads & 0xFFFF) as u32) * 10_000 + (((quads >> 32) & 0xFFFF) as u32))
}

macro_rules! define_unsigned_parser {
    ($name:ident, $ty:ty) => {
        pub(crate) use self::$name::$name;

        mod $name {
            use super::{CHUNK, CHUNK_DIGITS, DigitFromU8, ErrorKind, FromChunk, eight_digits, four_digits, parse_u128_unchecked};

            /// Digit count that fits this type whatever the digits are: one
            /// less than the width of its maximum.
            const ALWAYS_FITS: usize = <$ty>::MAX.ilog10() as usize;
            /// Whether a field that always fits can hold a whole chunk.
            const CHUNKED: bool = ALWAYS_FITS >= CHUNK;
            /// Longest field taken without calling `long`.
            const SHORT: usize = if CHUNKED { CHUNK - 1 } else { ALWAYS_FITS };
            /// Shifts a value left by one chunk. Types too narrow to take a
            /// chunk never use it.
            const CHUNK_SCALE: $ty = match <$ty>::checked_pow(10, CHUNK_DIGITS) {
                Some(scale) => scale,
                None => 1,
            };
            const PARSE_LONG: fn(&[u8]) -> Result<$ty, ErrorKind> = if CHUNKED { long } else { checked };

            /// Parse a field of any length and test the range after every
            /// digit.
            #[inline]
            fn checked(digits: &[u8]) -> Result<$ty, ErrorKind> {
                let mut value: $ty = 0;
                for &byte in digits {
                    let digit = byte.wrapping_sub(b'0');
                    if digit > 9 {
                        return Err(ErrorKind::InvalidDigit);
                    }
                    let digit = <$ty>::from_digit(digit);
                    value = value
                        .checked_mul(10)
                        .and_then(|value| value.checked_add(digit))
                        .ok_or(ErrorKind::OutOfRange)?;
                }
                Ok(value)
            }

            /// Parse a field of at least 8 digits using 8-digit and 4-digit
            /// SWAR chunks. Only digits past `ALWAYS_FITS` need overflow
            /// tests.
            #[inline(never)]
            fn long(digits: &[u8]) -> Result<$ty, ErrorKind> {
                if <$ty>::BITS == 128 && digits.len() <= ALWAYS_FITS {
                    return parse_u128_unchecked(digits).map(|v| {
                        // Only instantiated when `$ty` is `u128`.
                        <$ty>::try_from(v).unwrap_or(<$ty>::MAX)
                    });
                }
                if digits.len() <= ALWAYS_FITS {
                    // `long` is only called when `digits.len() >= CHUNK`, so
                    // hoisting the first 8-digit chunk skips the initial
                    // `0 * CHUNK_SCALE` multiply.
                    let (first, mut rest) = digits
                        .split_first_chunk()
                        .expect("long parsing is called only for fields with at least eight digits");
                    let mut value = <$ty>::from_chunk(eight_digits(*first).ok_or(ErrorKind::InvalidDigit)?);
                    while let Some((chunk, tail)) = rest.split_first_chunk() {
                        let chunk = eight_digits(*chunk).ok_or(ErrorKind::InvalidDigit)?;
                        value = value * CHUNK_SCALE + <$ty>::from_chunk(chunk);
                        rest = tail;
                    }
                    if rest.is_empty() {
                        return Ok(value);
                    }
                    if let Some((chunk, tail)) = rest.split_first_chunk::<4>() {
                        let chunk = four_digits(*chunk).ok_or(ErrorKind::InvalidDigit)?;
                        value = value * <$ty>::from_chunk(10_000) + <$ty>::from_chunk(chunk);
                        rest = tail;
                    }
                    for &byte in rest {
                        let digit = byte.wrapping_sub(b'0');
                        if digit > 9 {
                            return Err(ErrorKind::InvalidDigit);
                        }
                        value = value * 10 + <$ty>::from_digit(digit);
                    }
                    return Ok(value);
                }

                // Longer than `ALWAYS_FITS`: consume safe 8-digit prefix chunks
                // (whose digit count stays <= ALWAYS_FITS), then finish with
                // checked accumulation.
                let mut value: $ty = 0;
                let mut rest = digits;
                let safe_chunks = ALWAYS_FITS / CHUNK;
                for _ in 0..safe_chunks {
                    let (chunk, tail) = rest
                        .split_first_chunk()
                        .expect("digits exceed ALWAYS_FITS, so every safe eight-digit prefix chunk exists");
                    let chunk = eight_digits(*chunk).ok_or(ErrorKind::InvalidDigit)?;
                    value = value * CHUNK_SCALE + <$ty>::from_chunk(chunk);
                    rest = tail;
                }
                for &byte in rest {
                    let digit = byte.wrapping_sub(b'0');
                    if digit > 9 {
                        return Err(ErrorKind::InvalidDigit);
                    }
                    let digit = <$ty>::from_digit(digit);
                    value = value
                        .checked_mul(10)
                        .and_then(|value| value.checked_add(digit))
                        .ok_or(ErrorKind::OutOfRange)?;
                }
                Ok(value)
            }

            #[inline]
            pub(crate) fn $name(bytes: &[u8]) -> Result<$ty, ErrorKind> {
                if bytes.len() == 1 {
                    let digit = bytes[0].wrapping_sub(b'0');
                    return if digit <= 9 {
                        Ok(<$ty>::from_digit(digit))
                    } else {
                        Err(ErrorKind::InvalidDigit)
                    };
                }
                let Some(&first) = bytes.first() else {
                    return Err(ErrorKind::EmptyField);
                };
                let digits = if first == b'+' { &bytes[1..] } else { bytes };

                let mut value: $ty = 0;

                // A field short enough to fit the type whatever its digits are
                // cannot overflow, so the accumulation drops the range checks
                // `checked` has to repeat for every digit.
                if digits.len() <= SHORT {
                    let mut rest = digits;
                    if SHORT >= 4
                        && let Some((chunk, tail)) = rest.split_first_chunk::<4>()
                    {
                        let chunk = four_digits(*chunk).ok_or(ErrorKind::InvalidDigit)?;
                        value = <$ty>::from_chunk(chunk);
                        rest = tail;
                    }
                    for &byte in rest {
                        let digit = byte.wrapping_sub(b'0');
                        if digit > 9 {
                            return Err(ErrorKind::InvalidDigit);
                        }
                        let digit = <$ty>::from_digit(digit);
                        value = value * 10 + digit;
                    }
                    return Ok(value);
                }
                if ALWAYS_FITS >= 2 * CHUNK && digits.len() == 2 * CHUNK {
                    let (hi_chunk, rest) = digits
                        .split_first_chunk::<CHUNK>()
                        .expect("the length check above guarantees two complete eight-digit chunks");
                    let (lo_chunk, _) = rest
                        .split_first_chunk::<CHUNK>()
                        .expect("splitting the first of two eight-digit chunks leaves one complete chunk");
                    let hi = eight_digits(*hi_chunk).ok_or(ErrorKind::InvalidDigit)?;
                    let lo = eight_digits(*lo_chunk).ok_or(ErrorKind::InvalidDigit)?;
                    return Ok(<$ty>::from_chunk(hi) * CHUNK_SCALE + <$ty>::from_chunk(lo));
                }
                PARSE_LONG(digits)
            }
        }
    };
}

/// Fast unchecked 128-bit unsigned decimal accumulation using 64-bit limbs of
/// up to 16 digits each before folding into `u128`.
#[inline]
fn parse_u128_unchecked(mut rest: &[u8]) -> Result<u128, ErrorKind> {
    const POW10: [u64; 17] = [
        1,
        10,
        100,
        1_000,
        10_000,
        100_000,
        1_000_000,
        10_000_000,
        100_000_000,
        1_000_000_000,
        10_000_000_000,
        100_000_000_000,
        1_000_000_000_000,
        10_000_000_000_000,
        100_000_000_000_000,
        1_000_000_000_000_000,
        10_000_000_000_000_000,
    ];
    let mut value = 0_u128;
    // #[gamma::skip(relational.ge_to_gt, literal.int_increment, reason = "an exact 16-digit tail is also parsed completely by the eight/four/scalar tail path and fits in u64")]
    while rest.len() >= 16 {
        let (c0, after0) = rest.split_first_chunk::<8>().unwrap_or((&[0; 8], &[]));
        let (c1, after1) = after0.split_first_chunk::<8>().unwrap_or((&[0; 8], &[]));
        let hi = u64::from(eight_digits(*c0).ok_or(ErrorKind::InvalidDigit)?);
        let lo = u64::from(eight_digits(*c1).ok_or(ErrorKind::InvalidDigit)?);
        let limb = hi * 100_000_000 + lo;
        value = value * 10_000_000_000_000_000_u128 + u128::from(limb);
        // #[gamma::skip(stmt.delete_assign, reason = "interrupted campaign: timeout or out of memory")]
        rest = after1;
    }
    // #[gamma::skip(cond.always_false, reason = "the empty tail has zero limb and a 10^0 scale, so the final expression is the same value")]
    if rest.is_empty() {
        return Ok(value);
    }
    let tail_len = rest.len();
    let mut limb = 0_u64;
    if let Some((c, after)) = rest.split_first_chunk::<8>() {
        limb = u64::from(eight_digits(*c).ok_or(ErrorKind::InvalidDigit)?);
        rest = after;
    }
    if let Some((c, after)) = rest.split_first_chunk::<4>() {
        limb = limb * 10_000 + u64::from(four_digits(*c).ok_or(ErrorKind::InvalidDigit)?);
        rest = after;
    }
    for &byte in rest {
        let digit = byte.wrapping_sub(b'0');
        if digit > 9 {
            return Err(ErrorKind::InvalidDigit);
        }
        limb = limb * 10 + u64::from(digit);
    }
    Ok(value * u128::from(POW10[tail_len]) + u128::from(limb))
}

macro_rules! define_signed_parser {
    ($name:ident, $ty:ty) => {
        pub(crate) use self::$name::$name;

        mod $name {
            use super::{CHUNK, CHUNK_DIGITS, DigitFromU8, ErrorKind, FromChunk, eight_digits, four_digits, parse_u128_unchecked};

            /// Digit count that fits this type whatever the digits are, in
            /// either direction: one less than the width of its maximum.
            const ALWAYS_FITS: usize = <$ty>::MAX.ilog10() as usize;
            /// Whether a field that always fits can hold a whole chunk.
            const CHUNKED: bool = ALWAYS_FITS >= CHUNK;
            const SIGNED_CHUNKS: bool = <$ty>::BITS == 64;
            /// Longest field taken without calling `long`.
            const SHORT: usize = if CHUNKED { CHUNK - 1 } else { ALWAYS_FITS };
            /// Shifts a value left by one chunk. Types too narrow to take a
            /// chunk never use it.
            const CHUNK_SCALE: $ty = match <$ty>::checked_pow(10, CHUNK_DIGITS) {
                Some(scale) => scale,
                None => 1,
            };
            const PARSE_LONG: fn(&[u8], bool) -> Result<$ty, ErrorKind> = if CHUNKED { long } else { checked };
            const FINISH_LONG: fn($ty, bool) -> $ty = if SIGNED_CHUNKS {
                |value, _| value
            } else {
                |value, negative| if negative { -value } else { value }
            };

            /// Parse a field of any length and test the range after every
            /// digit.
            #[inline]
            fn checked(digits: &[u8], negative: bool) -> Result<$ty, ErrorKind> {
                let mut value: $ty = 0;
                for &byte in digits {
                    let digit = byte.wrapping_sub(b'0');
                    if digit > 9 {
                        return Err(ErrorKind::InvalidDigit);
                    }
                    let digit = <$ty>::from_digit(digit);
                    value = value
                        .checked_mul(10)
                        .and_then(|value| {
                            if negative {
                                value.checked_sub(digit)
                            } else {
                                value.checked_add(digit)
                            }
                        })
                        .ok_or(ErrorKind::OutOfRange)?;
                }
                Ok(value)
            }

            /// Parse a field of at least 8 digits using 8-digit and 4-digit
            /// SWAR chunks. Only digits past `ALWAYS_FITS` need overflow
            /// tests.
            #[inline(never)]
            fn long(digits: &[u8], negative: bool) -> Result<$ty, ErrorKind> {
                if <$ty>::BITS == 128 && digits.len() <= ALWAYS_FITS {
                    let magnitude = parse_u128_unchecked(digits)?;
                    let signed = <$ty>::try_from(magnitude).unwrap_or(<$ty>::MAX);
                    return Ok(if negative { -signed } else { signed });
                }
                let mut value: $ty = 0;
                let mut rest = digits;
                if digits.len() <= ALWAYS_FITS {
                    while let Some((chunk, tail)) = rest.split_first_chunk() {
                        let chunk = eight_digits(*chunk).ok_or(ErrorKind::InvalidDigit)?;
                        let chunk = <$ty>::from_chunk(chunk);
                        value = if SIGNED_CHUNKS && negative {
                            value * CHUNK_SCALE - chunk
                        } else {
                            value * CHUNK_SCALE + chunk
                        };
                        rest = tail;
                    }
                    if let Some((chunk, tail)) = rest.split_first_chunk::<4>() {
                        let chunk = four_digits(*chunk).ok_or(ErrorKind::InvalidDigit)?;
                        let chunk = <$ty>::from_chunk(chunk);
                        let scale = <$ty>::from_chunk(10_000);
                        value = if SIGNED_CHUNKS && negative {
                            value * scale - chunk
                        } else {
                            value * scale + chunk
                        };
                        rest = tail;
                    }
                    for &byte in rest {
                        let digit = byte.wrapping_sub(b'0');
                        if digit > 9 {
                            return Err(ErrorKind::InvalidDigit);
                        }
                        let digit = <$ty>::from_digit(digit);
                        value = if SIGNED_CHUNKS && negative {
                            value * 10 - digit
                        } else {
                            value * 10 + digit
                        };
                    }
                    return Ok(FINISH_LONG(value, negative));
                }

                // Longer than `ALWAYS_FITS`: parse safe 8-digit prefix chunks
                // with signed accumulation, then finish the tail with checked
                // arithmetic.
                let safe_chunks = ALWAYS_FITS / CHUNK;
                for _ in 0..safe_chunks {
                    let (chunk, tail) = rest
                        .split_first_chunk()
                        .expect("digits exceed ALWAYS_FITS, so every safe eight-digit prefix chunk exists");
                    let chunk = eight_digits(*chunk).ok_or(ErrorKind::InvalidDigit)?;
                    let chunk = <$ty>::from_chunk(chunk);
                    value = if negative {
                        value * CHUNK_SCALE - chunk
                    } else {
                        value * CHUNK_SCALE + chunk
                    };
                    rest = tail;
                }
                for &byte in rest {
                    let digit = byte.wrapping_sub(b'0');
                    if digit > 9 {
                        return Err(ErrorKind::InvalidDigit);
                    }
                    let digit = <$ty>::from_digit(digit);
                    value = value
                        .checked_mul(10)
                        .and_then(|value| {
                            if negative {
                                value.checked_sub(digit)
                            } else {
                                value.checked_add(digit)
                            }
                        })
                        .ok_or(ErrorKind::OutOfRange)?;
                }
                Ok(value)
            }

            #[inline]
            pub(crate) fn $name(bytes: &[u8]) -> Result<$ty, ErrorKind> {
                let (negative, digits) = match bytes {
                    [b'-', rest @ ..] => (true, rest),
                    [b'+', rest @ ..] => (false, rest),
                    _ => (false, bytes),
                };
                if digits.is_empty() {
                    return Err(if bytes.is_empty() {
                        ErrorKind::EmptyField
                    } else {
                        ErrorKind::InvalidDigit
                    });
                }

                let mut value: $ty = 0;

                // Short enough to fit whatever the digits are, in either
                // direction, so the accumulation needs no range checks.
                if digits.len() <= SHORT {
                    let mut rest = digits;
                    if SHORT >= 4
                        && let Some((chunk, tail)) = rest.split_first_chunk::<4>()
                    {
                        let chunk = four_digits(*chunk).ok_or(ErrorKind::InvalidDigit)?;
                        value = <$ty>::from_chunk(chunk);
                        rest = tail;
                    }
                    for &byte in rest {
                        let digit = byte.wrapping_sub(b'0');
                        if digit > 9 {
                            return Err(ErrorKind::InvalidDigit);
                        }
                        let digit = <$ty>::from_digit(digit);
                        value = value * 10 + digit;
                    }
                    return Ok(if negative { -value } else { value });
                }
                if ALWAYS_FITS >= 2 * CHUNK && digits.len() == 2 * CHUNK {
                    let (hi_chunk, rest) = digits
                        .split_first_chunk::<CHUNK>()
                        .expect("the length check above guarantees two complete eight-digit chunks");
                    let (lo_chunk, _) = rest
                        .split_first_chunk::<CHUNK>()
                        .expect("splitting the first of two eight-digit chunks leaves one complete chunk");
                    let hi = eight_digits(*hi_chunk).ok_or(ErrorKind::InvalidDigit)?;
                    let lo = eight_digits(*lo_chunk).ok_or(ErrorKind::InvalidDigit)?;
                    let value = <$ty>::from_chunk(hi) * CHUNK_SCALE + <$ty>::from_chunk(lo);
                    return Ok(if negative { -value } else { value });
                }
                PARSE_LONG(digits, negative)
            }
        }
    };
}

#[inline]
#[expect(
    clippy::cast_possible_truncation,
    clippy::cast_possible_wrap,
    reason = "range-checked against 128 (negative) / 127 (non-negative) before casting to i8"
)]
pub(crate) fn parse_i8(bytes: &[u8]) -> Result<i8, ErrorKind> {
    let (negative, digits) = match bytes {
        [b'-', rest @ ..] => (true, rest),
        [b'+', rest @ ..] => (false, rest),
        _ => (false, bytes),
    };
    let len = digits.len();
    if len == 0 {
        return Err(if bytes.is_empty() {
            ErrorKind::EmptyField
        } else {
            ErrorKind::InvalidDigit
        });
    }
    // #[gamma::skip(cond.always_false, relational.le_to_lt, literal.int_decrement, literal.int_to_one, literal.int_to_zero, reason = "shorter i8 inputs have identical checked arithmetic and error ordering in parse_i8_slow")]
    if len <= 3 {
        let mut value = 0_u16;
        for &byte in digits {
            let digit = byte.wrapping_sub(b'0');
            if digit > 9 {
                return Err(ErrorKind::InvalidDigit);
            }
            value = value * 10 + u16::from(digit);
        }
        return if negative {
            if value > 128 {
                Err(ErrorKind::OutOfRange)
            } else {
                Ok((value as u8).wrapping_neg() as i8)
            }
        } else if value > 127 {
            Err(ErrorKind::OutOfRange)
        } else {
            Ok(value as i8)
        };
    }
    parse_i8_slow(digits, negative)
}

#[cold]
#[inline(never)]
fn parse_i8_slow(digits: &[u8], negative: bool) -> Result<i8, ErrorKind> {
    let mut value: i8 = 0;
    for &byte in digits {
        let digit = byte.wrapping_sub(b'0');
        if digit > 9 {
            return Err(ErrorKind::InvalidDigit);
        }
        let digit = digit.cast_signed();
        value = if negative {
            value.checked_mul(10).and_then(|value| value.checked_sub(digit))
        } else {
            value.checked_mul(10).and_then(|value| value.checked_add(digit))
        }
        .ok_or(ErrorKind::OutOfRange)?;
    }
    Ok(value)
}

#[inline]
#[expect(clippy::cast_possible_truncation, reason = "range-checked <= 255 before casting to u8")]
pub(crate) fn parse_u8(bytes: &[u8]) -> Result<u8, ErrorKind> {
    let Some(&first) = bytes.first() else {
        return Err(ErrorKind::EmptyField);
    };
    let digits = if first == b'+' {
        let rest = &bytes[1..];
        if rest.is_empty() {
            return Err(ErrorKind::InvalidDigit);
        }
        rest
    } else {
        bytes
    };
    // #[gamma::skip(cond.always_false, relational.le_to_lt, literal.int_decrement, literal.int_to_one, literal.int_to_zero, reason = "shorter u8 inputs have identical checked arithmetic and error ordering in parse_u8_slow")]
    if digits.len() <= 3 {
        let mut value = 0_u16;
        for &byte in digits {
            let digit = byte.wrapping_sub(b'0');
            if digit > 9 {
                return Err(ErrorKind::InvalidDigit);
            }
            value = value * 10 + u16::from(digit);
        }
        return if value > 255 { Err(ErrorKind::OutOfRange) } else { Ok(value as u8) };
    }
    parse_u8_slow(digits)
}

#[cold]
#[inline(never)]
fn parse_u8_slow(digits: &[u8]) -> Result<u8, ErrorKind> {
    let mut value: u8 = 0;
    for &byte in digits {
        let digit = byte.wrapping_sub(b'0');
        if digit > 9 {
            return Err(ErrorKind::InvalidDigit);
        }
        value = value
            .checked_mul(10)
            .and_then(|value| value.checked_add(digit))
            .ok_or(ErrorKind::OutOfRange)?;
    }
    Ok(value)
}

define_signed_parser!(parse_i16, i16);
define_signed_parser!(parse_i32, i32);
define_signed_parser!(parse_i64, i64);
define_signed_parser!(parse_i128, i128);
define_signed_parser!(parse_isize, isize);
define_unsigned_parser!(parse_u16, u16);
define_unsigned_parser!(parse_u32, u32);
define_unsigned_parser!(parse_u64, u64);
define_unsigned_parser!(parse_u128, u128);
define_unsigned_parser!(parse_usize, usize);

macro_rules! impl_from_bytes_integer {
    ($(($ty:ty, $parse:ident)),+ $(,)?) => {
        $(
            impl FromBytes for $ty {
                type Err = ErrorKind;

                #[inline]
                fn from_bytes(bytes: &[u8]) -> Result<Self, Self::Err> {
                    $parse(bytes)
                }
            }
        )+
    };
}

impl_from_bytes_integer!(
    (i8, parse_i8),
    (i16, parse_i16),
    (i32, parse_i32),
    (i64, parse_i64),
    (i128, parse_i128),
    (isize, parse_isize),
    (u8, parse_u8),
    (u16, parse_u16),
    (u32, parse_u32),
    (u64, parse_u64),
    (u128, parse_u128),
    (usize, parse_usize),
);

macro_rules! impl_from_bytes_via_str {
    ($($ty:ty),+ $(,)?) => {
        $(
            impl FromBytes for $ty {
                type Err = ErrorKind;

                #[inline]
                fn from_bytes(bytes: &[u8]) -> Result<Self, Self::Err> {
                    from_bytes_via_str(bytes)
                }
            }
        )+
    };
}

impl_from_bytes_via_str!(char, IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, SocketAddrV4, SocketAddrV6,);

/// Exact powers of ten representable without rounding in `f64` (`10^0..=10^22`).
const POW10_F64: [f64; 23] = [
    1e0, 1e1, 1e2, 1e3, 1e4, 1e5, 1e6, 1e7, 1e8, 1e9, 1e10, 1e11, 1e12, 1e13, 1e14, 1e15, 1e16, 1e17, 1e18, 1e19, 1e20, 1e21, 1e22,
];

/// Exact powers of ten representable without rounding in `f32` (`10^0..=10^10`).
const POW10_F32: [f32; 11] = [1e0, 1e1, 1e2, 1e3, 1e4, 1e5, 1e6, 1e7, 1e8, 1e9, 1e10];

#[cold]
#[inline(never)]
fn parse_f64_slow(bytes: &[u8]) -> Result<f64, ErrorKind> {
    #[cfg(test)]
    FLOAT_FALLBACKS.with(|count| count.set(count.get() + 1));
    fast_float2::parse(bytes).map_err(|_error| {
        if bytes.is_empty() {
            ErrorKind::EmptyField
        } else {
            ErrorKind::InvalidValue
        }
    })
}

#[cold]
#[inline(never)]
fn parse_f32_slow(bytes: &[u8]) -> Result<f32, ErrorKind> {
    #[cfg(test)]
    FLOAT_FALLBACKS.with(|count| count.set(count.get() + 1));
    fast_float2::parse(bytes).map_err(|_error| {
        if bytes.is_empty() {
            ErrorKind::EmptyField
        } else {
            ErrorKind::InvalidValue
        }
    })
}

#[cfg(test)]
std::thread_local! {
    static FLOAT_FALLBACKS: Cell<usize> = const { Cell::new(0) };
}

/// Clinger exact-rounding decimal fast path for `f64`.
///
/// Both the integer significand (`<= 2^53 - 1`) and `POW10_F64[|exp10|]`
/// (`|exp10| <= 22`) are exact in IEEE-754 `f64`. A single multiply or divide
/// produces the exact round-to-nearest-even result, bit-for-bit identical to
/// [`fast_float2::parse`] and [`f64::from_str`].
#[inline]
#[expect(
    clippy::cast_precision_loss,
    clippy::cast_possible_truncation,
    clippy::cast_possible_wrap,
    clippy::cast_sign_loss,
    reason = "mantissa is bounded <= 2^53 - 1 (exact in f64) and len <= 32"
)]
#[expect(
    clippy::too_many_lines,
    reason = "keep the three exact-rounding scans together with their test-only progress budgets"
)]
fn parse_f64_fast(bytes: &[u8]) -> Option<f64> {
    const MAX_BEFORE_MUL10: u64 = ((1_u64 << 53) - 1 - 9) / 10;

    #[cfg(test)]
    let mut remaining_steps = bytes.len();
    let len = bytes.len();
    if len == 0 {
        // #[gamma::skip(return_value.default, tag = "equivalent", reason = "Option<f64>::default is exactly None, with no side effects")]
        return None;
    }
    if len <= 32 {
        let mut idx = 0usize;
        let neg = bytes[0] == b'-';
        if neg || bytes[0] == b'+' {
            idx = 1;
        }
        let mut mantissa = 0_u64;
        let mut has_digits = false;
        while idx < len {
            #[cfg(test)]
            {
                assert!(remaining_steps > 0, "float digit scan stopped progressing");
                remaining_steps -= 1;
            }
            let d = bytes[idx].wrapping_sub(b'0');
            if d < 10 {
                has_digits = true;
                if mantissa > MAX_BEFORE_MUL10 {
                    // #[gamma::skip(return_value.default, tag = "equivalent", reason = "Option<f64>::default is exactly None, with no side effects")]
                    return None;
                }
                mantissa = mantissa * 10 + u64::from(d);
                idx += 1;
            } else {
                break;
            }
        }
        let mut exp10: i32 = 0;
        if idx < len && bytes[idx] == b'.' {
            idx += 1;
            let frac_start = idx;
            while idx < len {
                #[cfg(test)]
                {
                    assert!(remaining_steps > 0, "float digit scan stopped progressing");
                    remaining_steps -= 1;
                }
                let d = bytes[idx].wrapping_sub(b'0');
                if d < 10 {
                    has_digits = true;
                    if mantissa > MAX_BEFORE_MUL10 {
                        // #[gamma::skip(return_value.default, tag = "equivalent", reason = "Option<f64>::default is exactly None, with no side effects")]
                        return None;
                    }
                    mantissa = mantissa * 10 + u64::from(d);
                    idx += 1;
                } else {
                    break;
                }
            }
            exp10 -= (idx - frac_start) as i32;
        }
        if has_digits {
            if idx < len {
                if bytes[idx] == b'e' || bytes[idx] == b'E' {
                    idx += 1;
                    let mut exp_neg = false;
                    if idx < len && (bytes[idx] == b'-' || bytes[idx] == b'+') {
                        exp_neg = bytes[idx] == b'-';
                        idx += 1;
                    }
                    let exp_start = idx;
                    let mut exp_val: i32 = 0;
                    while idx < len {
                        #[cfg(test)]
                        {
                            assert!(remaining_steps > 0, "float digit scan stopped progressing");
                            remaining_steps -= 1;
                        }
                        let d = bytes[idx].wrapping_sub(b'0');
                        if d < 10
                            && (
                                // #[gamma::skip(relational.lt_to_le, literal.int_decrement, literal.int_increment, tag = "equivalent", reason = "a prior exponent value of 99 or 100 followed by another digit produces magnitude at least 990; at most 31 fractional digits can offset it, so either threshold rejects the final exponent range without changing parsing or allocations")]
                                exp_val < 100
                            )
                        {
                            exp_val = exp_val * 10 + i32::from(d);
                            idx += 1;
                        } else {
                            // #[gamma::skip(return_value.default, tag = "equivalent", reason = "Option<f64>::default is exactly None, with no side effects")]
                            return None;
                        }
                    }
                    if idx == exp_start {
                        // #[gamma::skip(return_value.default, tag = "equivalent", reason = "Option<f64>::default is exactly None, with no side effects")]
                        return None;
                    }
                    exp10 += if exp_neg { -exp_val } else { exp_val };
                } else {
                    // #[gamma::skip(return_value.default, tag = "equivalent", reason = "Option<f64>::default is exactly None, with no side effects")]
                    return None;
                }
            }
            if (-22..=22).contains(&exp10) {
                let mut v = mantissa as f64;
                // #[gamma::skip(relational.gt_to_ge, literal.int_decrement, reason = "including exponent zero only multiplies an exact float by one")]
                if exp10 > 0 {
                    v *= POW10_F64[exp10 as usize];
                } else if
                // #[gamma::skip(cond.always_true, relational.lt_to_le, literal.int_increment, reason = "the preceding branch excludes positive exponents; dividing exponent zero by one is exact")]
                exp10 < 0 {
                    v /= POW10_F64[(-exp10) as usize];
                }
                return Some(if neg { -v } else { v });
            }
        }
    }
    None
}

#[inline]
pub(crate) fn parse_f64(bytes: &[u8]) -> Result<f64, ErrorKind> {
    parse_f64_fast(bytes).map_or_else(|| parse_f64_slow(bytes), Ok)
}

/// Clinger exact-rounding decimal fast path for `f32`.
///
/// Both the integer significand (`<= 2^24 - 1`) and `POW10_F32[|exp10|]`
/// (`|exp10| <= 10`) are exact in IEEE-754 `f32`. A single multiply or divide
/// produces the exact round-to-nearest-even result, bit-for-bit identical to
/// [`fast_float2::parse`] and [`f32::from_str`].
#[inline]
#[expect(
    clippy::cast_precision_loss,
    clippy::cast_possible_truncation,
    clippy::cast_possible_wrap,
    clippy::cast_sign_loss,
    reason = "mantissa is bounded <= 2^24 - 1 (exact in f32) and len <= 24"
)]
#[expect(
    clippy::too_many_lines,
    reason = "keep the three exact-rounding scans together with their test-only progress budgets"
)]
fn parse_f32_fast(bytes: &[u8]) -> Option<f32> {
    const MAX_BEFORE_MUL10: u32 = ((1_u32 << 24) - 1 - 9) / 10;

    #[cfg(test)]
    let mut remaining_steps = bytes.len();
    let len = bytes.len();
    if len == 0 {
        // #[gamma::skip(return_value.default, tag = "equivalent", reason = "Option<f32>::default is exactly None, with no side effects")]
        return None;
    }
    if len <= 24 {
        let mut idx = 0usize;
        let neg = bytes[0] == b'-';
        if neg || bytes[0] == b'+' {
            idx = 1;
        }
        let mut mantissa = 0_u32;
        let mut has_digits = false;
        while idx < len {
            #[cfg(test)]
            {
                assert!(remaining_steps > 0, "float digit scan stopped progressing");
                remaining_steps -= 1;
            }
            let d = bytes[idx].wrapping_sub(b'0');
            if d < 10 {
                has_digits = true;
                if mantissa > MAX_BEFORE_MUL10 {
                    // #[gamma::skip(return_value.default, tag = "equivalent", reason = "Option<f32>::default is exactly None, with no side effects")]
                    return None;
                }
                mantissa = mantissa * 10 + u32::from(d);
                idx += 1;
            } else {
                break;
            }
        }
        let mut exp10: i32 = 0;
        if idx < len && bytes[idx] == b'.' {
            idx += 1;
            let frac_start = idx;
            while idx < len {
                #[cfg(test)]
                {
                    assert!(remaining_steps > 0, "float digit scan stopped progressing");
                    remaining_steps -= 1;
                }
                let d = bytes[idx].wrapping_sub(b'0');
                if d < 10 {
                    has_digits = true;
                    if mantissa > MAX_BEFORE_MUL10 {
                        // #[gamma::skip(return_value.default, tag = "equivalent", reason = "Option<f32>::default is exactly None, with no side effects")]
                        return None;
                    }
                    mantissa = mantissa * 10 + u32::from(d);
                    idx += 1;
                } else {
                    break;
                }
            }
            exp10 -= (idx - frac_start) as i32;
        }
        if has_digits {
            if idx < len {
                if bytes[idx] == b'e' || bytes[idx] == b'E' {
                    idx += 1;
                    let mut exp_neg = false;
                    if idx < len && (bytes[idx] == b'-' || bytes[idx] == b'+') {
                        exp_neg = bytes[idx] == b'-';
                        idx += 1;
                    }
                    let exp_start = idx;
                    let mut exp_val: i32 = 0;
                    while idx < len {
                        #[cfg(test)]
                        {
                            assert!(remaining_steps > 0, "float digit scan stopped progressing");
                            remaining_steps -= 1;
                        }
                        let d = bytes[idx].wrapping_sub(b'0');
                        if d < 10
                            && (
                                // #[gamma::skip(relational.lt_to_le, literal.int_decrement, literal.int_increment, tag = "equivalent", reason = "a prior exponent value of 99 or 100 followed by another digit produces magnitude at least 990; at most 23 fractional digits can offset it, so either threshold rejects the final exponent range without changing parsing or allocations")]
                                exp_val < 100
                            )
                        {
                            exp_val = exp_val * 10 + i32::from(d);
                            idx += 1;
                        } else {
                            // #[gamma::skip(return_value.default, tag = "equivalent", reason = "Option<f32>::default is exactly None, with no side effects")]
                            return None;
                        }
                    }
                    if idx == exp_start {
                        // #[gamma::skip(return_value.default, tag = "equivalent", reason = "Option<f32>::default is exactly None, with no side effects")]
                        return None;
                    }
                    exp10 += if exp_neg { -exp_val } else { exp_val };
                } else {
                    // #[gamma::skip(return_value.default, tag = "equivalent", reason = "Option<f32>::default is exactly None, with no side effects")]
                    return None;
                }
            }
            if (-10..=10).contains(&exp10) {
                let mut v = mantissa as f32;
                // #[gamma::skip(relational.gt_to_ge, literal.int_decrement, reason = "including exponent zero only multiplies an exact float by one")]
                if exp10 > 0 {
                    v *= POW10_F32[exp10 as usize];
                } else if
                // #[gamma::skip(cond.always_true, relational.lt_to_le, literal.int_increment, reason = "the preceding branch excludes positive exponents; dividing exponent zero by one is exact")]
                exp10 < 0 {
                    v /= POW10_F32[(-exp10) as usize];
                }
                return Some(if neg { -v } else { v });
            }
        }
    }
    None
}

#[inline]
pub(crate) fn parse_f32(bytes: &[u8]) -> Result<f32, ErrorKind> {
    parse_f32_fast(bytes).map_or_else(|| parse_f32_slow(bytes), Ok)
}

/// Parse a float straight from raw field bytes.
///
/// Common decimal inputs take the Clinger exact IEEE-754 single-rounding path.
/// Everything else falls back to [`fast_float2::parse`]. The accepted grammar
/// and rounding match [`f64::from_str`](core::str::FromStr) for every input,
/// which covers infinities, subnormals, and overflow to infinity.
macro_rules! impl_from_bytes_float {
    ($(($ty:ty, $parse:ident)),+ $(,)?) => {
        $(
            impl FromBytes for $ty {
                type Err = ErrorKind;

                #[inline]
                fn from_bytes(bytes: &[u8]) -> Result<Self, Self::Err> {
                    $parse(bytes)
                }
            }
        )+
    };
}

impl_from_bytes_float!((f32, parse_f32), (f64, parse_f64));

#[cfg(test)]
#[path = "from_bytes_tests.rs"]
mod mutation_tests;

/// Accepts `true`, `false`, `1`, and `0`.
///
/// This is deliberately more permissive than [`core::str::FromStr`] for
/// [`bool`], because `1` and `0` are common CSV encodings.
impl FromBytes for bool {
    type Err = ErrorKind;

    #[inline]
    fn from_bytes(bytes: &[u8]) -> Result<Self, Self::Err> {
        match bytes {
            b"true" | b"1" => Ok(true),
            b"false" | b"0" => Ok(false),
            _ => Err(ErrorKind::InvalidValue),
        }
    }
}

impl FromBytes for String {
    type Err = ErrorKind;

    #[inline]
    fn from_bytes(bytes: &[u8]) -> Result<Self, Self::Err> {
        as_utf8(bytes).map(Self::from)
    }
}

/// Converts exactly like [`String`], but stores a value of 24 bytes or fewer
/// inline, without allocating.
#[cfg(any(test, feature = "compact_str"))]
impl FromBytes for CompactString {
    type Err = ErrorKind;

    #[inline]
    fn from_bytes(bytes: &[u8]) -> Result<Self, Self::Err> {
        as_utf8(bytes).map(Self::from)
    }
}

impl FromBytes for Vec<u8> {
    type Err = Infallible;

    #[inline]
    fn from_bytes(bytes: &[u8]) -> Result<Self, Self::Err> {
        Ok(bytes.to_vec())
    }
}

/// An empty input converts to `None`. Any other input delegates to `T`.
impl<T: FromBytes> FromBytes for Option<T> {
    type Err = T::Err;

    #[inline]
    fn from_bytes(bytes: &[u8]) -> Result<Self, Self::Err> {
        if bytes.is_empty() {
            return Ok(None);
        }
        T::from_bytes(bytes).map(Some)
    }
}
