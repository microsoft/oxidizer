// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Column predicates for filtering records while reading.

#[cfg(all(not(any(test, feature = "std")), not(test)))]
use alloc::borrow::Cow;
#[cfg(all(not(any(test, feature = "std")), not(test)))]
use alloc::{string::String, vec::Vec};
use core::fmt;
#[cfg(any(any(test, feature = "std"), test))]
use std::borrow::Cow;

#[cfg(any(test, feature = "serde"))]
use serde::Deserialize;
#[cfg(any(test, feature = "serde"))]
use serde::Deserializer;
#[cfg(any(test, feature = "serde"))]
use serde::Serialize;
#[cfg(any(test, feature = "serde"))]
use serde::Serializer;
#[cfg(any(test, feature = "serde"))]
use serde::ser::SerializeStruct as _;

use crate::search::{Literal, bytes_eq};
/// How a [`Predicate`] compares a field value against a literal.
///
/// Each [`Predicate`] constructor selects one kind: [`Predicate::equals`],
/// [`Predicate::contains`], [`Predicate::starts_with`], or
/// [`Predicate::ends_with`]. Comparisons use raw bytes, so they are
/// case-sensitive and do not require valid UTF-8.
///
/// See [`Predicate`] for a worked example.
#[cfg_attr(any(test, feature = "serde"), derive(::serde::Serialize, ::serde::Deserialize))]
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum MatchKind {
    /// The field equals the literal exactly.
    Equals,
    /// The field contains the literal.
    Contains,
    /// The field begins with the literal.
    StartsWith,
    /// The field ends with the literal.
    EndsWith,
}

/// Which column a [`Predicate`] applies to.
///
/// Convert a `&str` for a header name or a `usize` for a position. You rarely
/// need the explicit constructor:
///
/// ```
/// use coseva::{Column, Predicate};
///
/// let by_name = Predicate::equals("country", "US");
/// let by_index = Predicate::equals(1, "US");
///
/// assert_eq!(by_name.column(), &Column::from("country"));
/// assert_eq!(by_index.column(), &Column::index(1));
/// ```
///
/// If a predicate names a header that the document does not have, it matches no
/// records. If more than one column carries that header, the name is ambiguous.
/// Filtering with it fails with
/// [`ErrorKind::DuplicateHeader`](crate::ErrorKind::DuplicateHeader) instead of
/// picking an arbitrary column.
#[cfg_attr(any(test, feature = "serde"), derive(::serde::Serialize, ::serde::Deserialize))]
#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub struct Column {
    kind: ColumnKind,
}

#[cfg_attr(any(test, feature = "serde"), derive(::serde::Serialize, ::serde::Deserialize))]
#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub(crate) enum ColumnKind {
    /// A zero-based field position.
    Index(usize),
    /// A header name resolved against the headers of the parser.
    Name(Cow<'static, str>),
}

impl Column {
    /// Select a column by its zero-based position.
    #[inline]
    #[must_use]
    pub const fn index(index: usize) -> Self {
        Self {
            kind: ColumnKind::Index(index),
        }
    }

    /// The zero-based position, if this column is positional.
    #[inline]
    #[must_use]
    pub const fn position(&self) -> Option<usize> {
        match self.kind {
            ColumnKind::Index(index) => Some(index),
            ColumnKind::Name(_) => None,
        }
    }

    pub(crate) const fn kind(&self) -> &ColumnKind {
        &self.kind
    }

    /// Name a column without copying it.
    ///
    /// Converting from `&str` allocates because it accepts any lifetime and
    /// the column outlives it. This constructor does not allocate, so literal
    /// column names cost nothing:
    ///
    /// ```
    /// use coseva::{Column, Predicate};
    ///
    /// let predicate = Predicate::equals(Column::borrowed("country"), "US");
    /// assert_eq!(predicate.column(), &Column::borrowed("country"));
    /// ```
    ///
    /// Both forms compare and behave identically. Only the allocation differs.
    /// This is a separate constructor because `From<&'static str>` and
    /// `From<&'a str>` overlap, and Rust coherence allows only one.
    #[inline]
    #[must_use]
    pub const fn borrowed(name: &'static str) -> Self {
        Self {
            kind: ColumnKind::Name(Cow::Borrowed(name)),
        }
    }

    /// The header name this column matches, if it is named rather than
    /// positional.
    #[inline]
    #[must_use]
    pub fn name(&self) -> Option<&str> {
        match &self.kind {
            ColumnKind::Index(_) => None,
            ColumnKind::Name(name) => Some(name),
        }
    }
}

impl From<usize> for Column {
    fn from(index: usize) -> Self {
        Self::index(index)
    }
}

impl From<&str> for Column {
    /// Copies `name` because a column of any lifetime must outlive it. If you
    /// have a `&'static str`, use [`Column::borrowed`].
    fn from(name: &str) -> Self {
        Self {
            kind: ColumnKind::Name(Cow::Owned(name.into())),
        }
    }
}

impl From<String> for Column {
    /// Takes ownership of `name` without copying it.
    fn from(name: String) -> Self {
        Self {
            kind: ColumnKind::Name(Cow::Owned(name)),
        }
    }
}

/// A single-column match against a byte literal.
///
/// Pass a predicate directly to the reader instead of filtering after parsing.
/// Because the predicate exposes its literal, the reader can skip non-matching
/// records without field splitting, unescape work, or heap allocation. Savings
/// grow as matches become rarer. When nearly every record matches, the reader
/// detects that and bounds the small extra cost.
///
/// Matching uses raw bytes, so it works on binary field values without UTF-8
/// decoding.
///
/// # Examples
///
/// ```
/// use coseva::Predicate;
/// use coseva::config::ParseOptions;
/// use coseva::format::Csv;
/// use coseva::stream::adapters::SliceReader;
///
/// let mut reader = SliceReader::<Csv>::new(
///     b"city,country\nBoston,US\nParis,FR\nDenver,US\n",
///     ParseOptions::new(),
/// )?;
///
/// let predicate = Predicate::equals("country", "US");
/// let mut cities = Vec::new();
/// while let Some(mut line) = reader.next_matching_line(&predicate)? {
///     let city = line.record()?.get_str(0)?.unwrap_or_default().to_owned();
///     cities.push(city);
/// }
/// assert_eq!(cities, ["Boston", "Denver"]);
/// # Ok::<(), Box<dyn core::error::Error>>(())
/// ```
///
/// The same predicates drive the filtering iterators, such as
/// [`matching_byte_records`](crate::stream::adapters::SliceReader::matching_byte_records) and
/// [`matching_decoded_records`](crate::stream::adapters::SliceReader::matching_decoded_records).
///
/// # Correctness
///
/// A predicate evaluates against the logical parsed field value (after
/// unescaping, configured whitespace trimming, and explicit-NULL recognition)
/// and always yields the exact matching records. Raw-input skipping is a
/// conservative pre-filter: it skips a record only when the raw bytes cannot
/// produce a match (for example, when the literal contains no structural
/// bytes and does not occur anywhere in the raw record). Every candidate that
/// survives the raw pre-filter is verified against the parsed field value.
/// Quoting and escaping never change the result; they change only how fast
/// the reader reaches it.
#[derive(Clone, Eq, Hash, PartialEq)]
pub struct Predicate {
    column: Column,
    kind: MatchKind,
    /// The literal, prepared once so that every `Contains` test and every
    /// raw-input seek reuses its search setup.
    literal: Literal,
    /// Which byte values occur in `literal`, one bit each.
    ///
    /// The reader calls [`Self::is_skippable`] once per record, and its answer
    /// depends only on the literal and the dialect. Precomputing the byte set
    /// here avoids rescanning the literal on every record.
    literal_bytes: ByteSet,
}

impl fmt::Debug for Predicate {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Predicate")
            .field("column", &self.column)
            .field("kind", &self.kind)
            .field("literal_len", &self.literal.as_bytes().len())
            .finish_non_exhaustive()
    }
}

#[cfg(any(test, feature = "serde"))]
#[derive(::serde::Serialize, ::serde::Deserialize)]
struct PredicateData {
    column: Column,
    kind: MatchKind,
    literal: Vec<u8>,
}

#[cfg(any(test, feature = "serde"))]
impl Serialize for Predicate {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut state = serializer.serialize_struct("PredicateData", 3)?;
        state.serialize_field("column", &self.column)?;
        state.serialize_field("kind", &self.kind)?;
        state.serialize_field("literal", self.literal())?;
        state.end()
    }
}

#[cfg(any(test, feature = "serde"))]
impl<'de> Deserialize<'de> for Predicate {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let data = PredicateData::deserialize(deserializer)?;
        Ok(Self::new(data.column, data.kind, data.literal))
    }
}

impl Predicate {
    /// Match records whose column equals `literal`.
    #[inline]
    #[must_use]
    pub fn equals(column: impl Into<Column>, literal: impl Into<Vec<u8>>) -> Self {
        Self::new(column, MatchKind::Equals, literal)
    }

    /// Match records whose column contains `literal`.
    #[inline]
    #[must_use]
    pub fn contains(column: impl Into<Column>, literal: impl Into<Vec<u8>>) -> Self {
        Self::new(column, MatchKind::Contains, literal)
    }

    /// Match records whose column starts with `literal`.
    #[inline]
    #[must_use]
    pub fn starts_with(column: impl Into<Column>, literal: impl Into<Vec<u8>>) -> Self {
        Self::new(column, MatchKind::StartsWith, literal)
    }

    /// Match records whose column ends with `literal`.
    #[inline]
    #[must_use]
    pub fn ends_with(column: impl Into<Column>, literal: impl Into<Vec<u8>>) -> Self {
        Self::new(column, MatchKind::EndsWith, literal)
    }

    fn new(column: impl Into<Column>, kind: MatchKind, literal: impl Into<Vec<u8>>) -> Self {
        let literal: Vec<u8> = literal.into();
        let literal = Literal::new(literal);
        let mut literal_bytes = ByteSet::EMPTY;
        for &byte in literal.as_bytes() {
            literal_bytes.insert(byte);
        }
        Self {
            column: column.into(),
            kind,
            literal,
            literal_bytes,
        }
    }

    /// The column this predicate applies to.
    #[inline]
    #[must_use]
    pub const fn column(&self) -> &Column {
        &self.column
    }

    /// How the field is compared.
    #[inline]
    #[must_use]
    pub const fn kind(&self) -> MatchKind {
        self.kind
    }

    /// The literal being matched.
    #[inline]
    #[must_use]
    pub const fn literal(&self) -> &[u8] {
        self.literal.as_bytes()
    }

    /// The literal, prepared for searching.
    pub(crate) const fn prepared_literal(&self) -> &Literal {
        &self.literal
    }

    /// Evaluate this predicate against an already-decoded field value.
    ///
    /// An absent field (`None`) never matches, even for an empty literal. For a
    /// present field (`Some(bytes)`), an empty literal matches only an empty
    /// field under [`MatchKind::Equals`], and matches every present field under
    /// [`MatchKind::Contains`], [`MatchKind::StartsWith`], and
    /// [`MatchKind::EndsWith`]. This boundary deliberately uses a byte slice:
    /// `Option` coercion keeps `None` and mixed-size byte literals usable
    /// without type annotations.
    #[must_use]
    #[inline(always)]
    #[expect(
        clippy::inline_always,
        reason = "inlining eliminates per-candidate call overhead during filtered scans"
    )]
    pub fn matches_field(&self, field: Option<&[u8]>) -> bool {
        let Some(field) = field else {
            return false;
        };
        let literal = self.literal.as_bytes();
        match self.kind {
            MatchKind::Equals => bytes_eq(field, literal),
            // The same worst-case-linear search the raw-input pushdown in
            // `is_skippable` relies on, so decoded and raw matching cannot
            // disagree.
            MatchKind::Contains => self.literal.find(field).is_some(),
            MatchKind::StartsWith => field.len() >= literal.len() && bytes_eq(&field[..literal.len()], literal),
            MatchKind::EndsWith => field.len() >= literal.len() && bytes_eq(&field[field.len() - literal.len()..], literal),
        }
    }

    /// Whether the reader can search for the literal directly in raw input.
    ///
    /// Returns `false` for an empty literal, because every record admits it.
    /// Also returns `false` when escaping can split or synthesize a literal
    /// byte.
    #[cfg(test)]
    fn is_skippable(&self, structural: &[u8]) -> bool {
        !self.literal.as_bytes().is_empty() && !structural.iter().chain(b"\r\n").any(|&byte| self.literal_bytes.contains(byte))
    }

    /// Specialization of [`Self::is_skippable`] for the three single-byte
    /// structural markers (`delimiter`, `quote`, `terminator`) plus `\r` and
    /// `\n`. Static formats constant-fold this into one bitmask test.
    #[inline(always)]
    #[expect(
        clippy::inline_always,
        reason = "inlining folds static dialect structural bytes into a constant bitmask test"
    )]
    pub(crate) fn is_skippable_bytes(&self, delimiter: u8, quote: u8, terminator: u8) -> bool {
        !(self.literal.as_bytes().is_empty()
            || self.literal_bytes.contains(delimiter)
            || self.literal_bytes.contains(quote)
            || self.literal_bytes.contains(terminator)
            || self.literal_bytes.contains(b'\r')
            || self.literal_bytes.contains(b'\n'))
    }
}

/// A set of byte values held as a 256-bit mask.
#[derive(Clone, Copy, Default, Eq, Hash, PartialEq)]
struct ByteSet([u64; 4]);

impl ByteSet {
    const EMPTY: Self = Self([0; 4]);

    fn insert(&mut self, byte: u8) {
        self.0[usize::from(byte >> 6)] |= 1 << (byte & 63);
    }

    #[inline(always)]
    #[expect(
        clippy::inline_always,
        reason = "inlining lets static structural byte checks fold into a single mask test"
    )]
    const fn contains(self, byte: u8) -> bool {
        self.0[(byte >> 6) as usize] & (1 << (byte & 63)) != 0
    }
}

#[cfg(test)]
mod tests {
    use super::Predicate;

    #[test]
    fn specialized_skip_checks_each_runtime_structural_marker() {
        let markers = *b";'|";
        for (index, &marker) in markers.iter().enumerate() {
            let literal = [b'a', marker, b'z'];
            let predicate = Predicate::contains(0, literal);
            assert!(!predicate.is_skippable_bytes(markers[0], markers[1], markers[2]));
            let mut unrelated = markers;
            unrelated[index] = b'!';
            assert!(predicate.is_skippable_bytes(unrelated[0], unrelated[1], unrelated[2]));
        }
        assert!(!Predicate::equals(0, "").is_skippable_bytes(b';', b'\'', b'|'));
        for literal in [b"a\rb", b"a\nb"] {
            assert!(!Predicate::equals(0, literal).is_skippable_bytes(b';', b'\'', b'|'));
        }
    }

    #[test]
    fn literals_touching_structural_bytes_are_not_skippable() {
        let structural = *b",\"";
        assert!(Predicate::equals(0, "US").is_skippable(&structural));
        // Empty literals match everything, so skipping would be pointless.
        assert!(!Predicate::equals(0, "").is_skippable(&structural));
        // A quote could be written as a doubled escape in the source.
        assert!(!Predicate::equals(0, "a\"b").is_skippable(&structural));
        // A delimiter only appears inside a quoted field.
        assert!(!Predicate::equals(0, "a,b").is_skippable(&structural));
        // Record endings cannot be searched for across records.
        assert!(!Predicate::equals(0, "a\nb").is_skippable(&structural));
    }

    #[test]
    fn high_byte_structural_literals_are_not_skippable() {
        let structural = [b'|', 0x80, 0xFF];

        assert!(!Predicate::equals(0, "a|b").is_skippable(&structural));
        assert!(!Predicate::equals(0, b"a\x80b".to_vec()).is_skippable(&structural));
        assert!(!Predicate::equals(0, b"a\xFFb".to_vec()).is_skippable(&structural));
    }

    #[test]
    fn public_filter_types_preserve_auto_traits() {
        use core::panic::{RefUnwindSafe, UnwindSafe};

        const fn assert_traits<T: Send + Sync + Unpin + UnwindSafe + RefUnwindSafe>() {}

        assert_traits::<super::Column>();
        assert_traits::<super::MatchKind>();
        assert_traits::<Predicate>();
    }

    #[test]
    fn predicate_debug_summarizes_literal_without_raw_bytes() {
        let cases = [
            (Predicate::equals(0, "SECRET_FILTER_XYZ"), "Equals"),
            (Predicate::contains("country", "SECRET_FILTER_XYZ"), "Contains"),
            (Predicate::starts_with(1, "SECRET_FILTER_XYZ"), "StartsWith"),
            (
                Predicate::ends_with(super::Column::borrowed("city"), "SECRET_FILTER_XYZ"),
                "EndsWith",
            ),
        ];
        for (predicate, expected_kind) in cases {
            let rendered = format!("{predicate:?}");
            assert!(rendered.contains("Predicate"), "{rendered}");
            assert!(rendered.contains(expected_kind), "{rendered}");
            assert!(rendered.contains("literal_len: 17"), "{rendered}");
            assert!(!rendered.contains("SECRET_FILTER_XYZ"), "{rendered}");
            assert!(!rendered.contains("83, 69, 67"), "{rendered}");
        }
    }
}
