// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

/// How the parser enforces field counts.
///
/// ```
/// use coseva::config::{FieldCount, FormatOptions, Headers, ParseOptions};
/// use coseva::stream::adapters::SliceReader;
///
/// let options = ParseOptions::new()
///     .headers(Headers::None)
///     .field_count(FieldCount::MatchFirst);
/// let mut reader = SliceReader::with_options(b"a,b,c\n1,2\n", FormatOptions::CSV, options)?;
///
/// reader
///     .next_line()?
///     .ok_or_else(|| std::io::Error::other("expected first record"))?
///     .record()?;
/// assert!(
///     reader
///         .next_line()?
///         .ok_or_else(|| std::io::Error::other("expected second record"))?
///         .record()
///         .is_err()
/// );
/// # Ok::<(), Box<dyn core::error::Error>>(())
/// ```
#[cfg_attr(any(test, feature = "serde"), derive(::serde::Serialize, ::serde::Deserialize))]
#[derive(Clone, Copy, Debug, Default, Eq, Hash, PartialEq)]
pub enum FieldCount {
    /// Permit any number of fields.
    #[default]
    Flexible,
    /// Require every record to match the initial width.
    ///
    /// When headers are present (`Headers::FirstRecord`, `Headers::Provided`,
    /// or replacement headers installed via `set_headers`), the header width
    /// establishes the expected count and the first data record is checked
    /// against it. Under `Headers::None`, the first data record establishes
    /// the expected count.
    MatchFirst,
    /// Require exactly this many fields.
    Exact(usize),
}
