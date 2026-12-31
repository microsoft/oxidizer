// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! A zero-copy view of one parsed CSV record.

use core::error::Error as StdError;
use core::fmt;
use core::hash::{Hash, Hasher};
use core::ops::Range;
use core::str::{self, FromStr};

#[cfg(any(test, feature = "serde"))]
use coseva_unsafe::span::ResolvedNullIter;
#[cfg(any(test, feature = "serde"))]
use serde::Deserialize;
#[cfg(any(test, feature = "serde"))]
use serde::Serialize;
#[cfg(any(test, feature = "serde"))]
use serde::Serializer;

use crate::encoding::CsvDecode;
use crate::iter::ProjectedFields;
#[cfg(any(test, feature = "serde"))]
use crate::serde::deserialize_record;
#[cfg(test)]
use crate::span::Source;
#[cfg(test)]
use crate::span::Span;
#[cfg(test)]
use crate::span::SpanSet;
use crate::span::{ResolvedSpanIter, ResolvedSpans};
use crate::{Error, FieldProjection, FromBytes};
/// A view of one CSV record borrowed from the parser.
///
/// [`Line::record`](crate::Line::record) returns this view. It is the cheapest
/// way to read a record because fields slice the input instead of copying it.
/// It borrows the parser and stays valid until you request the next record.
/// See [`ByteRecord`](crate::ByteRecord) and [`TextRecord`](crate::TextRecord)
/// for owned records that outlive the parser position.
///
/// You can read fields as raw bytes ([`get`](Self::get)), as UTF-8 text
/// ([`get_str`](Self::get_str)), or as a parsed Rust type
/// ([`parse`](Self::parse)).
///
/// ```
/// use coseva::config::ParseOptions;
/// use coseva::format::Csv;
/// use coseva::stream::adapters::SliceReader;
///
/// let mut reader = SliceReader::<Csv>::new(
///     b"city,population,coastal\nBoston,650706,true\n",
///     ParseOptions::new(),
/// )?;
/// let mut line = reader
///     .next_line()?
///     .ok_or_else(|| std::io::Error::other("expected one record"))?;
/// let record = line.record()?;
///
/// assert_eq!(record.len(), 3);
/// assert_eq!(record.get(0), Some(&b"Boston"[..]));
/// assert_eq!(record.get_str(0)?, Some("Boston"));
/// assert_eq!(record.parse::<u64>(1)?, Some(650_706));
/// assert_eq!(record.parse::<bool>(2)?, Some(true));
///
/// // Out-of-range access is `None`, never a panic.
/// assert_eq!(record.get(9), None);
/// # Ok::<(), Box<dyn core::error::Error>>(())
/// ```
///
/// `PartialEq`, `Eq`, and `Hash` compare decoded field bytes and explicit-NULL
/// flags only; source coordinates ([`Self::byte_range`] and [`Self::index`])
/// are excluded.
#[derive(Clone)]
pub struct Record<'record> {
    pub(crate) spans: ResolvedSpans<'record>,
    pub(crate) byte_range: Range<usize>,
    index: u64,
    pub(crate) null_aware: bool,
}

impl fmt::Debug for Record<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Record")
            .field("len", &self.len())
            .field("byte_range", &self.byte_range)
            .field("index", &self.index)
            .field("null_aware", &self.null_aware)
            .finish_non_exhaustive()
    }
}

impl PartialEq for Record<'_> {
    fn eq(&self, other: &Self) -> bool {
        // #[gamma::skip(range.exclusive_to_inclusive, reason = "equal field sequences have equal lengths; the added endpoint compares None with None")]
        self.iter().eq(other.iter()) && (0..self.len()).all(|index| self.is_null(index) == other.is_null(index))
    }
}

impl Eq for Record<'_> {}

/// Serializes fields and explicit NULLs like [`crate::ByteRecord`], without source coordinates.
#[cfg(any(test, feature = "serde"))]
impl Serialize for Record<'_> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        use ::serde::ser::SerializeSeq as _;

        use crate::byte_record::FieldBytes;

        let mut fields = serializer.serialize_seq(Some(self.len()))?;
        for (index, field) in self.iter().enumerate() {
            fields.serialize_element(&(self.is_null(index) != Some(true)).then_some(FieldBytes(field)))?;
        }
        fields.end()
    }
}

impl Hash for Record<'_> {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.len().hash(state);
        for (index, field) in self.iter().enumerate() {
            self.is_null(index).hash(state);
            field.hash(state);
        }
    }
}

impl<'record> Record<'record> {
    pub(crate) const fn new(spans: ResolvedSpans<'record>, byte_range: Range<usize>, index: u64) -> Self {
        Self {
            spans,
            byte_range,
            index,
            null_aware: false,
        }
    }

    /// Mark whether this view distinguishes explicit NULL fields from empty
    /// ones.
    ///
    /// Parsers with a database [`crate::config::Nulls`] policy must set this
    /// before typed or Serde decoding. Then `Option<T>` fields observe
    /// explicit NULLs instead of treating empty fields as `None`.
    #[must_use]
    pub(crate) const fn with_null_aware(mut self, null_aware: bool) -> Self {
        self.null_aware = null_aware;
        self
    }

    /// Number of fields.
    #[inline]
    #[must_use]
    pub const fn len(&self) -> usize {
        self.spans.len()
    }

    /// Whether the record has no fields.
    #[inline]
    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.spans.is_empty()
    }

    /// Zero-based record index.
    #[inline]
    #[must_use]
    pub const fn index(&self) -> u64 {
        self.index
    }

    /// Raw byte range occupied by this record.
    #[inline]
    #[must_use]
    pub fn byte_range(&self) -> Range<usize> {
        self.byte_range.clone()
    }

    /// Shift the reported range by the bytes already dropped from the front of
    /// the window the record was parsed from.
    ///
    /// The range is only ever reported, never used to reach the fields, so
    /// moving it onto stream coordinates cannot disturb field access.
    pub(crate) fn rebase(&mut self, consumed: usize) {
        self.byte_range = self.byte_range.start.saturating_add(consumed)..self.byte_range.end.saturating_add(consumed);
    }

    /// Return one decoded field.
    ///
    /// An explicit NULL field yields an empty slice, just like a non-NULL empty
    /// field. Use [`Self::is_null`] to tell them apart.
    #[must_use]
    #[inline]
    pub fn get(&self, index: usize) -> Option<&'record [u8]> {
        self.spans.get(index)
    }

    /// Iterate over the fields selected by a projection, in projection order.
    ///
    /// The yielded fields carry the record's borrow lifetime `'record` (which
    /// borrows the current parser window and unescape scratch storage until the
    /// reader advances), rather than borrowing `&self`. Positions past the end
    /// of this record yield `None`.
    #[must_use]
    #[inline]
    pub fn project<'projection>(&self, projection: &'projection FieldProjection) -> ProjectedFields<'projection, 'record> {
        ProjectedFields::new(projection, self.spans.into_source())
    }

    /// Whether a field had to be copied while unescaping.
    #[cfg(test)]
    fn is_copied(&self, index: usize) -> Option<bool> {
        self.spans.source(index).map(|source| source == Source::Scratch)
    }

    /// Whether a field is an explicit NULL rather than merely empty.
    #[inline]
    #[must_use]
    pub fn is_null(&self, index: usize) -> Option<bool> {
        self.spans.is_null(index)
    }

    #[cfg(any(test, feature = "serde"))]
    pub(crate) fn null_flags(&self) -> SpanNullFlags<'record> {
        SpanNullFlags { nulls: self.spans.nulls() }
    }

    /// Decode one field as UTF-8.
    ///
    /// An explicit NULL field yields `Ok(None)` without inspecting its
    /// (empty) bytes. A non-NULL empty field yields `Ok(Some(""))`.
    ///
    /// # Errors
    ///
    /// Returns an error when the selected field is not valid UTF-8.
    pub fn get_str(&self, index: usize) -> Result<Option<&'record str>, Error> {
        if self.is_null(index) == Some(true) {
            return Ok(None);
        }
        crate::field_value::get_str(self.get(index), index)
    }

    /// Parse one field directly from its bytes using [`FromBytes`].
    ///
    /// Integer and float targets parse straight from raw bytes without UTF-8
    /// decoding. For types that implement only [`FromStr`], use
    /// [`Self::parse_from_str`].
    ///
    /// An explicit NULL field yields `Ok(None)` without attempting to parse
    /// its (empty) bytes.
    ///
    /// ```
    /// use coseva::config::ParseOptions;
    /// use coseva::format::Csv;
    /// use coseva::stream::adapters::SliceReader;
    ///
    /// let mut reader = SliceReader::<Csv>::new(b"pop\n650706\n", ParseOptions::new())?;
    /// let mut line = reader
    ///     .next_line()?
    ///     .ok_or_else(|| std::io::Error::other("expected one record"))?;
    /// let record = line.record()?;
    ///
    /// assert_eq!(record.parse::<u64>(0)?, Some(650_706));
    /// assert_eq!(record.parse::<u64>(1)?, None);
    /// # Ok::<(), Box<dyn core::error::Error>>(())
    /// ```
    ///
    /// # Errors
    ///
    /// Returns an error located only by field index when the target parser
    /// rejects the field. A CSV parser fills in the rest of the location when
    /// the error passes through it.
    pub fn parse<T: FromBytes>(&self, index: usize) -> Result<Option<T>, Error> {
        if self.is_null(index) == Some(true) {
            return Ok(None);
        }
        crate::field_value::parse(self.get(index), index)
    }

    /// Parse one UTF-8 field using [`FromStr`].
    ///
    /// If the target implements [`FromBytes`], prefer [`Self::parse`]. This
    /// method decodes the field as UTF-8 first for types that implement only
    /// [`FromStr`].
    ///
    /// An explicit NULL field yields `Ok(None)` without attempting to parse
    /// its (empty) bytes.
    ///
    /// ```
    /// use coseva::config::ParseOptions;
    /// use coseva::format::Csv;
    /// use coseva::stream::adapters::SliceReader;
    ///
    /// let mut reader = SliceReader::<Csv>::new(b"coastal\ntrue\n", ParseOptions::new())?;
    /// let mut line = reader
    ///     .next_line()?
    ///     .ok_or_else(|| std::io::Error::other("expected one record"))?;
    /// let record = line.record()?;
    ///
    /// assert_eq!(record.parse_from_str::<bool>(0)?, Some(true));
    /// assert_eq!(record.parse_from_str::<bool>(1)?, None);
    /// # Ok::<(), Box<dyn core::error::Error>>(())
    /// ```
    ///
    /// # Errors
    ///
    /// Returns an error when the field is not UTF-8 or the target parser
    /// rejects it.
    pub fn parse_from_str<T: FromStr>(&self, index: usize) -> Result<Option<T>, Error>
    where
        T::Err: StdError + Send + Sync + 'static,
    {
        if self.is_null(index) == Some(true) {
            return Ok(None);
        }
        crate::field_value::parse_from_str(self.get(index), index)
    }

    /// Iterate over decoded fields.
    #[inline]
    #[must_use]
    pub const fn iter(&self) -> RecordIter<'record> {
        RecordIter {
            fields: self.spans.fields(),
        }
    }

    /// Decode this record into `T` with native typed decoding.
    ///
    /// A record does not carry document headers, so decoding matches fields by
    /// position. `T` can borrow its fields from the record. Deriving
    /// [`CsvDecode`] as shown below requires the `derive` Cargo feature.
    ///
    /// ```
    /// use coseva::config::{Headers, ParseOptions};
    /// use coseva::format::Csv;
    /// # #[cfg(feature = "derive")] {
    /// use coseva::stream::adapters::SliceReader;
    ///
    /// #[derive(coseva::encoding::CsvDecode)]
    /// struct City<'row> {
    ///     name: &'row str,
    ///     population: u64,
    /// }
    ///
    /// let mut reader = SliceReader::<Csv>::new(
    ///     b"Boston,650706\n",
    ///     ParseOptions::new().headers(Headers::None),
    /// )?;
    /// let mut line = reader
    ///     .next_line()?
    ///     .ok_or_else(|| std::io::Error::other("expected one record"))?;
    /// let record = line.record()?;
    ///
    /// let city: City<'_> = record.decode()?;
    /// assert_eq!(city.name, "Boston");
    /// assert_eq!(city.population, 650_706);
    /// # }
    /// # Ok::<(), Box<dyn core::error::Error>>(())
    /// ```
    ///
    /// # Errors
    ///
    /// Returns an [`Error`] when a field `T` needs is missing, is not valid
    /// UTF-8, or cannot be converted to its field type.
    pub fn decode<T: CsvDecode<'record>>(&self) -> Result<T, Error> {
        T::csv_decode(self)
    }

    /// Deserialize this record into `T` using Serde.
    ///
    /// Deserialization accesses fields by position without header mapping. For
    /// header-aware struct deserialization, use [`crate::Line::deserialized`].
    ///
    /// ```
    /// use coseva::config::ParseOptions;
    /// use coseva::format::Csv;
    /// use coseva::stream::adapters::SliceReader;
    ///
    /// #[derive(serde::Deserialize)]
    /// struct City<'row> {
    ///     name: &'row str,
    ///     population: u64,
    /// }
    ///
    /// let mut reader = SliceReader::<Csv>::new(
    ///     b"Boston,650706\n",
    ///     ParseOptions::new().headers(coseva::config::Headers::None),
    /// )?;
    /// let mut line = reader
    ///     .next_line()?
    ///     .ok_or_else(|| std::io::Error::other("expected one record"))?;
    /// let record = line.record()?;
    ///
    /// let city: City<'_> = record.deserialize()?;
    /// assert_eq!(city.name, "Boston");
    /// assert_eq!(city.population, 650_706);
    /// # Ok::<(), Box<dyn core::error::Error>>(())
    /// ```
    ///
    /// # Errors
    ///
    /// Returns a [`crate::Error`] when Serde cannot construct `T` from the
    /// fields of this record.
    #[cfg(any(test, feature = "serde"))]
    pub fn deserialize<T: Deserialize<'record>>(&self) -> Result<T, crate::Error> {
        deserialize_record(self)
    }
}

/// Iterator over fields in a [`Record`].
///
/// For a worked example, see [`Record`].
#[derive(Clone, Debug)]
pub struct RecordIter<'record> {
    fields: ResolvedSpanIter<'record>,
}

impl<'record> Iterator for RecordIter<'record> {
    type Item = &'record [u8];

    // No `#[inline]` here. Without LTO the hint removes a call per field, but
    // under fat LTO it changes how callers' field loops optimize and costs
    // records with few fields more than it saves. `docs/PERF.md` shows the gap.
    // gamma::skip(fn_value.some, reason = "mutation causes non-termination or unbounded resource use")
    fn next(&mut self) -> Option<Self::Item> {
        self.fields.next()
    }

    fn nth(&mut self, n: usize) -> Option<Self::Item> {
        self.fields.nth(n)
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        self.fields.size_hint()
    }

    #[inline]
    fn fold<B, F>(self, init: B, f: F) -> B
    where
        F: FnMut(B, Self::Item) -> B,
    {
        self.fields.fold(init, f)
    }
}

impl DoubleEndedIterator for RecordIter<'_> {
    // gamma::skip(fn_value.some, reason = "mutation causes non-termination or unbounded resource use")
    fn next_back(&mut self) -> Option<Self::Item> {
        self.fields.next_back()
    }
}

impl ExactSizeIterator for RecordIter<'_> {}

impl<'record> IntoIterator for &Record<'record> {
    type Item = &'record [u8];
    type IntoIter = RecordIter<'record>;

    fn into_iter(self) -> Self::IntoIter {
        self.iter()
    }
}

/// Iterator over whether each field of a [`Record`] is an explicit NULL.
#[cfg(any(test, feature = "serde"))]
#[derive(Clone, Debug)]
pub(crate) struct SpanNullFlags<'record> {
    nulls: ResolvedNullIter<'record>,
}

#[cfg(any(test, feature = "serde"))]
impl Iterator for SpanNullFlags<'_> {
    type Item = bool;

    #[inline]
    fn next(&mut self) -> Option<Self::Item> {
        self.nulls.next()
    }

    #[inline]
    fn nth(&mut self, n: usize) -> Option<Self::Item> {
        self.nulls.nth(n)
    }

    #[inline]
    fn size_hint(&self) -> (usize, Option<usize>) {
        self.nulls.size_hint()
    }
}

#[cfg(any(test, feature = "serde"))]
impl ExactSizeIterator for SpanNullFlags<'_> {}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{FormatOptions, Headers, ParseOptions};
    use crate::error::ErrorKind;
    use crate::stream::adapters::SliceReader;

    /// Parse every record as data without applying the default header policy.
    fn unheaded_parser(input: &str) -> SliceReader<'_> {
        SliceReader::with_options(input, FormatOptions::CSV, ParseOptions::new().headers(Headers::None)).expect("valid options")
    }

    #[test]
    fn concatenated_record_hashes_preserve_boundaries_between_identical_fields() {
        #[derive(Default)]
        struct Transcript(Vec<u8>);
        impl Hasher for Transcript {
            fn write(&mut self, bytes: &[u8]) {
                self.0.extend_from_slice(bytes);
            }
            fn finish(&self) -> u64 {
                0
            }
        }
        let mut one_parser = unheaded_parser("x\n");
        let mut one_line = one_parser.next_line().unwrap().unwrap();
        let one = one_line.record().unwrap();
        let mut two_parser = unheaded_parser("x,x\n");
        let mut two_line = two_parser.next_line().unwrap().unwrap();
        let two = two_line.record().unwrap();
        let mut first = Transcript::default();
        one.hash(&mut first);
        two.hash(&mut first);
        let mut second = Transcript::default();
        two.hash(&mut second);
        one.hash(&mut second);
        assert_ne!(first.0, second.0);
    }

    #[test]
    fn plain_fields_are_never_copied() {
        let mut parser = unheaded_parser("city,population\nBoston,650706\n");
        let mut line = parser.next_line().expect("headers parse").expect("headers");
        let headers = line.record().expect("headers parse");
        assert_eq!(headers.is_copied(0), Some(false));
        assert_eq!(headers.is_copied(1), Some(false));
        let mut line = parser.next_line().expect("record parses").expect("record");
        let record = line.record().expect("record parses");
        assert_eq!(record.is_copied(0), Some(false));
        assert_eq!(record.is_copied(1), Some(false));
    }

    #[test]
    fn only_escaped_quotes_force_a_copy() {
        let mut parser = unheaded_parser(r#""plain","say ""hello""","tail""#);
        let mut line = parser.next_line().expect("record parses").expect("record");
        let record = line.record().expect("record parses");
        assert_eq!(record.get(0), Some(&b"plain"[..]));
        assert_eq!(record.get(1), Some(&b"say \"hello\""[..]));
        assert_eq!(record.get(2), Some(&b"tail"[..]));
        // Quoting alone stays zero-copy; only unescaping uses the scratch
        // buffer.
        assert_eq!(record.is_copied(0), Some(false));
        assert_eq!(record.is_copied(1), Some(true));
        assert_eq!(record.is_copied(2), Some(false));
    }

    #[test]
    fn record_view_reports_null_fields_and_awareness() {
        let scratch = Vec::new();
        let spans = SpanSet::from([
            Span::from_valid_range(Source::Input, 0..1, false),
            Span::from_valid_null(Source::Input, 1),
        ]);
        let input = b"a";
        let record = super::Record::new(spans.resolved(input, &scratch), 0..1, 0);
        assert!(!record.null_aware);
        assert_eq!(record.is_null(0), Some(false));
        assert_eq!(record.is_null(1), Some(true));
        assert_eq!(record.get(1), Some(b"".as_slice()));

        let aware = record.with_null_aware(true);
        assert!(aware.null_aware);
    }

    #[test]
    fn record_view_parse_and_get_str_treat_null_as_none() {
        let scratch = Vec::new();
        let spans = SpanSet::from([
            Span::from_valid_range(Source::Input, 0..2, false),
            Span::from_valid_null(Source::Input, 2),
            Span::from_valid_range(Source::Input, 2..2, false),
        ]);
        let input = b"42";
        let record = super::Record::new(spans.resolved(input, &scratch), 0..2, 0);

        // Non-NULL present field parses normally.
        assert_eq!(record.parse::<u32>(0).expect("valid numeric field"), Some(42));
        assert_eq!(record.get_str(0).expect("valid UTF-8 field"), Some("42"));

        // Explicit NULL short-circuits to `None` without attempting to parse
        // its (empty) bytes, even for a numeric type that would otherwise
        // error on an empty string.
        assert_eq!(record.parse::<u32>(1).expect("NULL field"), None);
        assert_eq!(record.get_str(1).expect("NULL field"), None);

        // A non-NULL empty field: parsing an empty string as a number still
        // errors, and get_str still yields `Some("")`.
        record.parse::<u32>(2).expect_err("empty numeric field should fail");
        assert_eq!(record.get_str(2).expect("valid UTF-8 field"), Some(""));

        // Out-of-range indices remain `Ok(None)`.
        assert_eq!(record.parse::<u32>(3).expect("absent field"), None);
        assert_eq!(record.get_str(3).expect("absent field"), None);
    }

    #[test]
    fn parse_is_byte_native_and_parse_from_str_validates_utf8() {
        use core::net::Ipv4Addr;

        let scratch = Vec::new();
        let spans = SpanSet::from([
            Span::from_valid_range(Source::Input, 0..2, false),
            Span::from_valid_range(Source::Input, 2..3, false),
            Span::from_valid_range(Source::Input, 3..12, false),
        ]);
        let input = b"42\xFF127.0.0.1";
        let record = super::Record::new(spans.resolved(input, &scratch), 0..12, 0);

        // `parse` goes through `FromBytes`, so integers never touch UTF-8
        // validation.
        assert_eq!(record.parse::<u32>(0).expect("valid digits"), Some(42));

        // `parse_from_str` validates UTF-8 first, so it reports the failure
        // as such. `parse` is byte-native and never gets that far: it
        // rejects the first byte that is not a digit. Both locate the
        // failure by field index alone.
        let utf8 = record.parse_from_str::<u32>(1).expect_err("field 1 is not UTF-8");
        assert!(matches!(utf8.kind(), ErrorKind::InvalidUtf8(_)));
        assert_eq!(utf8.location().field, 1);

        let digit = record.parse::<u32>(1).expect_err("field 1 is not a number");
        assert_eq!(digit.kind(), ErrorKind::InvalidDigit);
        assert_eq!(digit.location().field, 1);

        // Both spellings agree for a type reachable either way.
        assert_eq!(record.parse::<Ipv4Addr>(2).expect("valid address"), Some(Ipv4Addr::LOCALHOST));
        assert_eq!(
            record.parse_from_str::<Ipv4Addr>(2).expect("valid address"),
            Some(Ipv4Addr::LOCALHOST)
        );
    }

    #[cfg(any(test, feature = "serde"))]
    #[test]
    fn span_null_flags_report_an_exact_size_hint() {
        // `SpanNullFlags` is an `ExactSizeIterator`, so its `size_hint` must
        // stay exact as the iterator is drained.
        let mut parser = unheaded_parser("a,b,c\n");
        let mut line = parser.next_line().expect("record parses").expect("record");
        let record = line.record().expect("record parses");

        let mut flags = record.null_flags();
        assert_eq!(flags.size_hint(), (3, Some(3)));
        assert_eq!(flags.len(), 3);
        assert_eq!(flags.next(), Some(false));
        assert_eq!(flags.size_hint(), (2, Some(2)));
        assert_eq!(flags.count(), 2);

        let mut parser = SliceReader::with_options(
            b"\\N\tvalue\t\\N\t\n",
            FormatOptions::MYSQL,
            ParseOptions::new().headers(Headers::None),
        )
        .expect("NULL-aware parser");
        let mut line = parser.next_line().expect("parse").expect("record");
        let record = line.record().expect("fields");
        let mut flags = record.null_flags();
        assert_eq!(flags.nth(1), Some(false));
        assert_eq!(flags.size_hint(), (2, Some(2)));
        assert_eq!(flags.next(), Some(true));
        assert_eq!(flags.next(), Some(false));
        assert_eq!(flags.nth(10), None);
        assert_eq!(flags.size_hint(), (0, Some(0)));
    }

    #[test]
    fn record_types_preserve_auto_traits() {
        use core::panic::{RefUnwindSafe, UnwindSafe};

        const fn assert_traits<T: Send + Sync + Unpin + UnwindSafe + RefUnwindSafe>() {}

        assert_traits::<super::Record<'_>>();
        assert_traits::<super::RecordIter<'_>>();
    }

    #[test]
    fn record_and_record_iter_debug_omit_raw_payloads() {
        let mut parser = unheaded_parser("\"SECRET_RECORD\"\"XYZ\",tail\n");
        let mut line = parser.next_line().expect("parse").expect("record");
        let record = line.record().expect("record");

        let record_debug = format!("{record:?}");
        assert!(record_debug.contains("Record"), "{record_debug}");
        assert!(record_debug.contains("len: 2"), "{record_debug}");
        assert!(record_debug.contains("index: 0"), "{record_debug}");
        assert!(!record_debug.contains("SECRET_RECORD"), "{record_debug}");
        assert!(!record_debug.contains("83, 69, 67"), "{record_debug}");

        let iter_debug = format!("{:?}", record.iter());
        assert!(iter_debug.contains("RecordIter"), "{iter_debug}");
        assert!(iter_debug.contains("remaining: 2"), "{iter_debug}");
        assert!(!iter_debug.contains("SECRET_RECORD"), "{iter_debug}");
        assert!(!iter_debug.contains("83, 69, 67"), "{iter_debug}");
    }
}
