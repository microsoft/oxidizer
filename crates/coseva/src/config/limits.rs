// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

/// Resource limits enforced while scanning a record.
///
/// These limits bound the work and memory a single record can cost. The parser
/// enforces them while scanning, before an oversized record can force a large
/// allocation. [`Limits::DEFAULT`] is generous enough for ordinary documents
/// and stays safe for untrusted input. Tighten it when you know your data.
///
/// ```
/// use coseva::config::{FormatOptions, Headers, Limits, ParseOptions};
/// use coseva::stream::adapters::SliceReader;
///
/// let options = ParseOptions::new()
///     .headers(Headers::None)
///     .limits(Limits::new(1024, 8, 16));
/// let mut reader =
///     SliceReader::with_options(b"aaaaaaaaaaaaaaaaaaaa,b\n", FormatOptions::CSV, options)?;
///
/// // The first field exceeds `max_field_bytes`.
/// assert!(
///     reader
///         .next_line()?
///         .ok_or_else(|| std::io::Error::other("expected record"))?
///         .record()
///         .is_err()
/// );
/// # Ok::<(), Box<dyn core::error::Error>>(())
/// ```
#[cfg_attr(any(test, feature = "serde"), derive(::serde::Serialize, ::serde::Deserialize))]
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
#[expect(
    clippy::struct_field_names,
    reason = "the public fields distinguish maximum limits from observed record and field sizes"
)]
#[non_exhaustive]
pub struct Limits {
    /// Maximum raw bytes in one record.
    pub max_record_bytes: usize,
    /// Maximum raw bytes in one field.
    pub max_field_bytes: usize,
    /// Maximum fields in one record.
    pub max_fields: usize,
}

impl Limits {
    /// Conservative defaults suitable for untrusted inputs.
    ///
    /// These values (16 MiB per record, 4 MiB per field, and 16,384 fields per
    /// record) are pragmatic initial bounds rather than measured thresholds.
    /// They leave headroom for wide tables and large text cells while keeping
    /// worst-case per-record memory bounded when parsing untrusted input.
    pub const DEFAULT: Self = Self {
        max_record_bytes: 16 * 1024 * 1024,
        max_field_bytes: 4 * 1024 * 1024,
        max_fields: 16 * 1024,
    };

    /// Construct explicit resource limits.
    ///
    /// ```
    /// use coseva::config::Limits;
    ///
    /// let limits = Limits::new(1024, 8, 16);
    /// assert_eq!(limits.max_record_bytes, 1024);
    /// assert_eq!(limits.max_field_bytes, 8);
    /// assert_eq!(limits.max_fields, 16);
    /// ```
    #[must_use]
    #[inline]
    pub const fn new(max_record_bytes: usize, max_field_bytes: usize, max_fields: usize) -> Self {
        Self {
            max_record_bytes,
            max_field_bytes,
            max_fields,
        }
    }
}

impl Default for Limits {
    fn default() -> Self {
        Self::DEFAULT
    }
}
