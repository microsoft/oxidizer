// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! An independently owned byte-oriented CSV record.

#[cfg(all(not(any(test, feature = "std")), not(test)))]
use alloc::vec::Vec;
use core::error::Error as StdError;
use core::fmt;
use core::hash::{Hash, Hasher};
use core::ops::{Index, Range};
use core::str::{self, FromStr};

#[cfg(any(test, feature = "serde"))]
use ::serde::de::{DeserializeSeed, SeqAccess, Visitor};
#[cfg(any(test, feature = "serde"))]
use ::serde::ser::SerializeSeq as _;
use coseva_unsafe::storage::{FieldIter, RecordStorage};
#[cfg(any(test, feature = "serde"))]
use serde::Deserialize;
#[cfg(any(test, feature = "serde"))]
use serde::Deserializer;
#[cfg(any(test, feature = "serde"))]
use serde::Serialize;
#[cfg(any(test, feature = "serde"))]
use serde::Serializer;
#[cfg(any(test, feature = "serde"))]
use serde::de;

use crate::encoding::{ByteRecordRef, CsvDecode};
#[cfg(any(test, feature = "serde"))]
use crate::field_ends::EndpointNullFlags;
use crate::iter::ProjectedFields;
#[cfg(any(test, feature = "serde"))]
use crate::serde::deserialize_byte_record;
use crate::span::ResolvedSource;
use crate::{Error, FieldProjection, FromBytes, Record, TextRecord};
/// An owned CSV record holding raw field bytes.
///
/// If a record must outlive the parser position, use `ByteRecord`. It lets you
/// collect records, send one across threads, or keep one across reads.
/// Fields do not need to be valid UTF-8, so this type fits binary or
/// unknown-encoding data. If all fields are UTF-8 text, see [`TextRecord`].
///
/// Reuse one record across a read loop to avoid steady-state allocations.
/// [`Line::read_byte_record_into`](crate::Line::read_byte_record_into) refills
/// it in place when possible, though a refill may exchange its backing storage
/// and does not guarantee capacity preservation.
///
/// ```
/// use coseva::ByteRecord;
/// use coseva::config::ParseOptions;
/// use coseva::format::Csv;
/// use coseva::stream::adapters::SliceReader;
///
/// let mut reader = SliceReader::<Csv>::new(
///     b"city,population\nBoston,650706\nDenver,715522\n",
///     ParseOptions::new(),
/// )?;
///
/// // One record, reused for every row.
/// let mut record = ByteRecord::new();
/// let mut total = 0;
/// while let Some(mut line) = reader.next_line()? {
///     line.read_byte_record_into(&mut record)?;
///     total += record.parse::<u64>(1)?.unwrap_or(0);
/// }
/// assert_eq!(total, 1_366_228);
///
/// // Records can also be built by hand, for encoding.
/// let mut built = ByteRecord::new();
/// built.push_field("Boston");
/// built.push_field("650706");
/// assert_eq!(built.get(0), Some(&b"Boston"[..]));
/// # Ok::<(), Box<dyn core::error::Error>>(())
/// ```
///
/// `PartialEq`, `Eq`, and `Hash` compare decoded field bytes and explicit-NULL
/// flags only; source coordinates ([`Self::byte_range`] and [`Self::index`])
/// are excluded.
#[derive(Default)]
pub struct ByteRecord {
    pub(crate) storage: RecordStorage,
}

impl fmt::Debug for ByteRecord {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ByteRecord")
            .field("len", &self.len())
            .field("field_capacity", &self.field_capacity())
            .field("bytes_len", &self.bytes_len())
            .field("byte_capacity", &self.byte_capacity())
            .field("null_aware", &self.null_aware())
            .field("byte_range", &self.byte_range())
            .field("index", &self.index())
            .finish_non_exhaustive()
    }
}

/// Compares field content, not the parser metadata a record happens to carry.
///
/// Two records with the same fields are equal even from different positions.
/// You can compare a parsed record directly against a literal.
impl PartialEq for ByteRecord {
    fn eq(&self, other: &Self) -> bool {
        self.storage == other.storage
    }
}

impl Eq for ByteRecord {}

impl Hash for ByteRecord {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.storage.hash(state);
    }
}

impl Clone for ByteRecord {
    fn clone(&self) -> Self {
        Self {
            storage: self.storage.clone(),
        }
    }

    /// Overwrite this record in place and reuse its existing allocations.
    ///
    /// A derived implementation assigns a fresh clone, which frees and
    /// reallocates both buffers on every record. Copying into the existing
    /// buffers keeps a reused `ByteRecord` allocation-free in steady state.
    fn clone_from(&mut self, source: &Self) {
        self.storage.clone_from(&source.storage);
    }
}

impl ByteRecord {
    #[inline]
    pub(crate) const fn from_storage(storage: RecordStorage) -> Self {
        Self { storage }
    }

    #[inline]
    pub(crate) fn into_storage(self) -> RecordStorage {
        self.storage
    }

    pub(crate) const fn null_aware(&self) -> bool {
        self.storage.null_aware()
    }

    /// Construct an empty record without allocating.
    ///
    /// ```
    /// use coseva::ByteRecord;
    ///
    /// let record = ByteRecord::new();
    /// assert_eq!(record.len(), 0);
    /// assert!(record.is_empty());
    /// ```
    #[inline]
    #[must_use]
    pub const fn new() -> Self {
        Self {
            storage: RecordStorage::new(),
        }
    }

    /// Construct an empty record with reusable capacity.
    ///
    /// ```
    /// use coseva::ByteRecord;
    ///
    /// let record = ByteRecord::with_capacity(4, 64);
    /// assert_eq!(record.len(), 0);
    /// assert!(record.is_empty());
    /// ```
    #[inline]
    #[must_use]
    pub fn with_capacity(fields: usize, bytes: usize) -> Self {
        Self {
            storage: RecordStorage::with_capacity(fields, bytes),
        }
    }

    /// Number of fields.
    #[inline]
    #[must_use]
    pub const fn len(&self) -> usize {
        self.storage.len()
    }

    /// Whether the record has no fields.
    #[inline]
    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.storage.is_empty()
    }

    /// Number of decoded bytes stored by all fields.
    #[inline]
    #[must_use]
    pub const fn bytes_len(&self) -> usize {
        self.storage.bytes_len()
    }

    /// Current decoded-byte capacity.
    #[inline]
    #[must_use]
    pub const fn byte_capacity(&self) -> usize {
        self.storage.byte_capacity()
    }

    /// Current field-endpoint capacity.
    #[inline]
    #[must_use]
    pub const fn field_capacity(&self) -> usize {
        self.storage.field_capacity()
    }

    /// Reserve capacity for additional fields and decoded bytes.
    pub fn reserve(&mut self, additional_fields: usize, additional_bytes: usize) {
        self.storage.reserve(additional_fields, additional_bytes);
    }

    /// Remove all fields while retaining allocated capacity.
    pub fn clear(&mut self) {
        self.clear_fields();
        self.invalidate_source_metadata();
    }

    pub(crate) fn clear_fields(&mut self) {
        self.storage.clear_fields();
    }

    /// Release capacity not needed by the current record.
    pub fn shrink_to_fit(&mut self) {
        self.storage.shrink_to_fit();
    }

    /// Hand back capacity grown by an outlier record when enough excess
    /// capacity exists to pay for reallocation.
    ///
    /// Unlike [`Self::shrink_to_fit`], this method can do nothing, so it is
    /// safe to call on reused scratch storage of an emitter.
    #[cfg(any(test, any(test, feature = "serde")))]
    pub(crate) fn reclaim(&mut self) {
        self.storage.reclaim();
    }

    /// Return one field.
    ///
    /// An explicit NULL field yields an empty slice, just like a non-NULL empty
    /// field. Use [`Self::is_null`] to tell them apart.
    #[must_use]
    #[inline]
    pub fn get(&self, index: usize) -> Option<&[u8]> {
        self.storage.get(index)
    }

    /// Return the decoded-storage range occupied by one field.
    ///
    /// The returned range indexes [`Self::as_slice`].
    #[inline]
    #[must_use]
    pub fn range(&self, index: usize) -> Option<Range<usize>> {
        self.storage.range(index)
    }

    /// Whether a field is an explicit NULL rather than merely empty.
    #[inline]
    #[must_use]
    pub fn is_null(&self, index: usize) -> Option<bool> {
        self.storage.is_null(index)
    }

    #[cfg(any(test, feature = "serde"))]
    pub(crate) fn null_flags(&self) -> EndpointNullFlags<'_> {
        EndpointNullFlags {
            storage: &self.storage,
            index: 0,
            len: self.storage.len(),
        }
    }

    /// Return all decoded fields as one contiguous byte slice.
    ///
    /// Field boundaries are available through [`Self::range`].
    #[inline]
    #[must_use]
    pub fn as_slice(&self) -> &[u8] {
        self.storage.bytes()
    }

    /// Decode one field as UTF-8.
    ///
    /// An explicit NULL field yields `Ok(None)` without inspecting its
    /// (empty) bytes. A non-NULL empty field yields `Ok(Some(""))`.
    ///
    /// # Errors
    ///
    /// Returns an error when the selected field is not valid UTF-8.
    pub fn get_str(&self, index: usize) -> Result<Option<&str>, Error> {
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
    /// use coseva::ByteRecord;
    ///
    /// let mut record = ByteRecord::new();
    /// record.push_field("650706");
    /// assert_eq!(record.parse::<u64>(0)?, Some(650_706));
    /// assert_eq!(record.parse::<u64>(1)?, None);
    /// # Ok::<(), coseva::Error>(())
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
    /// use coseva::ByteRecord;
    ///
    /// let mut record = ByteRecord::new();
    /// record.push_field("true");
    /// assert_eq!(record.parse_from_str::<bool>(0)?, Some(true));
    /// assert_eq!(record.parse_from_str::<bool>(1)?, None);
    /// # Ok::<(), coseva::Error>(())
    /// ```
    ///
    /// # Errors
    ///
    /// Returns an error when the field is not UTF-8 or parsing fails.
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
    pub const fn iter(&self) -> ByteRecordIter<'_> {
        ByteRecordIter {
            fields: self.storage.iter(),
        }
    }

    /// Iterate over the fields selected by a projection, in projection order.
    ///
    /// Positions past the end of this record yield `None`.
    #[must_use]
    #[cfg_attr(not(coverage_nightly), inline(always))]
    #[cfg_attr(coverage_nightly, inline(never))]
    #[expect(
        clippy::inline_always,
        reason = "inlining lets callers fold ResolvedSource::Record into projection loops"
    )]
    pub fn project<'projection, 'record>(&'record self, projection: &'projection FieldProjection) -> ProjectedFields<'projection, 'record> {
        ProjectedFields::new(projection, ResolvedSource::from_record(&self.storage))
    }

    /// Decode this record into `T` with native typed decoding.
    ///
    /// Decoding matches fields by position, as in a document without headers.
    /// `T` can borrow from this record with the lifetime `'r`. Deriving
    /// [`CsvDecode`] as shown below requires the `derive` Cargo feature.
    ///
    /// ```
    /// # #[cfg(feature = "derive")] {
    /// use coseva::ByteRecord;
    ///
    /// #[derive(coseva::encoding::CsvDecode)]
    /// struct City<'row> {
    ///     name: &'row str,
    ///     population: u64,
    /// }
    ///
    /// let record = ByteRecord::from_iter(["Boston", "650706"]);
    ///
    /// let city: City<'_> = record.decode()?;
    /// assert_eq!(city.name, "Boston");
    /// assert_eq!(city.population, 650_706);
    /// # }
    /// # Ok::<(), coseva::Error>(())
    /// ```
    ///
    /// # Errors
    ///
    /// Returns an [`Error`] when a field `T` needs is missing, is not valid
    /// UTF-8, or cannot be converted to its field type.
    pub fn decode<'r, T: CsvDecode<'r>>(&'r self) -> Result<T, Error> {
        T::csv_decode(&ByteRecordRef::new(self))
    }

    /// Deserialize this record into `T` using Serde.
    ///
    /// `T` can borrow from this `ByteRecord` with the lifetime `'de`. For
    /// example, `T` can be a struct containing `&'de str` or `&'de [u8]`
    /// fields.
    ///
    /// Deserialization accesses fields by position without header mapping. For
    /// header-aware struct deserialization, use [`crate::Line::deserialized`].
    ///
    /// ```
    /// use coseva::ByteRecord;
    ///
    /// #[derive(serde::Deserialize)]
    /// struct City<'row> {
    ///     name: &'row str,
    ///     population: u64,
    /// }
    ///
    /// let mut record = ByteRecord::new();
    /// record.push_field("Boston");
    /// record.push_field("650706");
    ///
    /// let city: City<'_> = record.deserialize()?;
    /// assert_eq!(city.name, "Boston");
    /// assert_eq!(city.population, 650_706);
    /// # Ok::<(), coseva::Error>(())
    /// ```
    ///
    /// # Errors
    ///
    /// Returns a [`crate::Error`] when Serde cannot construct `T` from the
    /// fields of this record.
    #[cfg(any(test, feature = "serde"))]
    pub fn deserialize<'de, T: Deserialize<'de>>(&'de self) -> Result<T, crate::Error> {
        deserialize_byte_record(self, None)
    }

    /// Append a field.
    ///
    /// # Panics
    ///
    /// Panics if appending `field` would make the record's total field bytes
    /// exceed `usize::MAX / 2`; storage checks the prospective length before
    /// mutating the record. On 64-bit targets this limit exceeds any possible
    /// allocation. On 32-bit targets it is 2 GiB, reachable only by growing a
    /// record by hand.
    #[inline]
    pub fn push_field(&mut self, field: impl AsRef<[u8]>) {
        self.storage.push_field(field.as_ref(), crate::field_ends::max_field_offset());
        self.invalidate_source_metadata();
    }

    /// Append an explicit NULL field.
    ///
    /// NULL fields carry no bytes. [`Self::get`] and [`Self::iter`] yield an
    /// empty slice. [`Self::get_str`] returns `Ok(None)` for a NULL field and
    /// `Ok(Some(""))` for an empty field.
    pub fn push_null(&mut self) {
        self.storage.push_null(crate::field_ends::max_field_offset());
        self.invalidate_source_metadata();
    }

    /// Replace one field.
    ///
    /// The field is no longer NULL after this call, even when `field` is
    /// empty. Returns `false` when `index` is outside the record.
    ///
    /// Replacing a field with one of the same length is O(1) in field count.
    /// A replacement of a different length shifts later bytes and rewrites
    /// every later field endpoint, which costs O(fields after `index`).
    /// Rewriting an entire record field by field this way is quadratic in
    /// field count. To rewrite a whole record in linear time, call
    /// [`Self::clear`] and then [`Self::push_field`].
    ///
    /// # Panics
    ///
    /// Panics if replacing the field would make the record's total field bytes
    /// exceed `usize::MAX / 2`; storage checks the prospective length before
    /// mutating the record. On 64-bit targets this limit exceeds any possible
    /// allocation. On 32-bit targets it is 2 GiB, reachable only by growing a
    /// record by hand.
    pub fn set_field(&mut self, index: usize, field: impl AsRef<[u8]>) -> bool {
        let field = field.as_ref();
        match self.storage.try_set_field_equal(index, field) {
            None => return false,
            Some(true) => {
                self.invalidate_source_metadata();
                return true;
            }
            Some(false) => {}
        }
        let updated = self.storage.set_field(index, field, crate::field_ends::max_field_offset());
        debug_assert!(updated, "a field that try_set_field_equal found must be replaceable");
        self.invalidate_source_metadata();
        true
    }

    /// Mark an existing field as an explicit NULL and discard its bytes.
    ///
    /// Returns `false` when `index` is outside the record.
    ///
    /// ```
    /// use coseva::ByteRecord;
    ///
    /// let mut record = ByteRecord::new();
    /// record.push_field("Boston");
    /// record.push_field("650706");
    ///
    /// assert!(record.set_null(1));
    /// assert_eq!(record.is_null(1), Some(true));
    /// assert_eq!(record.get(1), Some(&b""[..]));
    ///
    /// // Out of range.
    /// assert!(!record.set_null(5));
    /// ```
    pub fn set_null(&mut self, index: usize) -> bool {
        if !self.storage.set_null(index, crate::field_ends::max_field_offset()) {
            return false;
        }
        self.invalidate_source_metadata();
        true
    }

    /// Retain only the first `len` fields.
    pub fn truncate(&mut self, len: usize) {
        if len >= self.len() {
            return;
        }
        self.storage.truncate(len);
        self.invalidate_source_metadata();
    }

    /// Raw byte range occupied by this record.
    #[must_use]
    #[inline]
    pub fn byte_range(&self) -> Range<usize> {
        self.storage.byte_range()
    }

    /// Zero-based record index.
    #[inline]
    #[must_use]
    pub const fn index(&self) -> u64 {
        self.storage.index()
    }

    /// Copy a borrowed view into a fresh owned record.
    ///
    /// Reuse an existing record with
    /// [`Line::read_byte_record_into`](crate::Line::read_byte_record_into)
    /// instead when parsing a sequence of records.
    pub(crate) fn copied_from(source: &Record<'_>) -> Self {
        let mut record = Self::with_capacity(source.len(), source.byte_range().len());
        record.replace_from(source);
        record
    }

    pub(crate) fn replace_from(&mut self, source: &Record<'_>) {
        self.storage.clear();

        // Growing a fresh record field by field reallocates both buffers
        // several times per record, which costs more than the parse itself.
        // Reserving once removes that churn, and is a cheap capacity check
        // when the caller reuses a record that is already large enough.
        // The raw extent bounds the decoded bytes from above, because
        // unescaping and dropping delimiters only ever remove bytes.
        self.storage.reserve(source.spans.len(), source.byte_range().len());

        // Each span already carries its own NULL bit, so this reads it
        // directly rather than walking the spans a second time through a
        // parallel flag iterator.
        for index in 0..source.spans.len() {
            let (field, is_null) = source
                .spans
                .get_entry(index)
                .expect("loop bounds index to 0..source.spans.len(), so get_entry(index) is always in bounds");
            if is_null {
                self.storage.append_null_field();
            } else {
                self.storage.push_field(field, crate::field_ends::max_field_offset());
            }
        }
        self.storage.set_location(source.byte_range(), source.index());
        self.storage.set_null_aware(source.null_aware);
    }

    #[cfg(any(test, feature = "serde"))]
    pub(crate) fn extend_bytes(&mut self, bytes: &[u8]) {
        self.storage.extend_bytes(bytes);
    }

    #[cfg(any(test, feature = "serde"))]
    pub(crate) fn append_field(&mut self, field: &[u8]) {
        self.storage.push_field(field, crate::field_ends::max_field_offset());
    }

    #[cfg(any(target_arch = "x86_64", any(test, feature = "serde")))]
    #[inline]
    pub(crate) const fn storage(&self) -> &RecordStorage {
        &self.storage
    }

    pub(crate) fn storage_mut(&mut self) -> &mut RecordStorage {
        &mut self.storage
    }

    /// Append an explicit NULL field without touching parser-origin
    /// metadata.
    ///
    /// Used by trusted, source-aware callers (parsers, batch adapters)
    /// filling a record during parsing.
    #[cfg(any(test, feature = "serde"))]
    pub(crate) fn append_null_field(&mut self) {
        self.storage.append_null_field();
    }

    #[cfg(any(test, feature = "serde"))]
    pub(crate) fn finish_field(&mut self) {
        self.storage.finish_field();
    }

    /// Close out the current field as an explicit NULL.
    ///
    /// Equivalent to [`Self::append_null_field`]. Lets parser call sites
    /// mirror the `append_field`/`finish_field` naming convention used for
    /// ordinary fields.
    #[cfg(any(test, feature = "serde"))]
    pub(crate) fn finish_null_field(&mut self) {
        self.append_null_field();
    }

    /// Trim leading and trailing ASCII whitespace (`u8::is_ascii_whitespace`)
    /// from every field in place.
    #[cfg(test)]
    pub(crate) fn trim_fields_ascii(&mut self) {
        self.storage.trim_fields_ascii();
    }

    /// Set the source position of this record without changing its fields.
    ///
    /// A parsed record already tracks its byte range and record number for
    /// [`Self::byte_range`] and [`Self::index`]. If you build a record
    /// yourself, call this method to set a source position from an original
    /// document. Mutating any field clears the position again.
    pub fn set_location(&mut self, byte_range: Range<usize>, index: u64) {
        self.storage.set_location(byte_range, index);
    }

    pub(crate) fn invalidate_source_metadata(&mut self) {
        self.storage.invalidate_source_metadata();
    }
}

/// Borrows a field by position.
///
/// # Panics
///
/// Panics if `index` is out of range. Use [`ByteRecord::get`] to handle a
/// missing field without panicking.
impl Index<usize> for ByteRecord {
    type Output = [u8];

    #[track_caller]
    fn index(&self, index: usize) -> &Self::Output {
        match self.get(index) {
            Some(field) => field,
            None => field_index_out_of_bounds(index, self.len()),
        }
    }
}

/// Panic helper for the `Index` implementation of a record. Reports the index
/// and field count like a slice index panic.
#[cold]
#[inline(never)]
#[track_caller]
#[expect(clippy::panic, reason = "`Index` cannot report a missing field other than by panicking")]
pub(crate) fn field_index_out_of_bounds(index: usize, len: usize) -> ! {
    panic!("field index out of bounds: the len is {len} but the index is {index}")
}

impl From<Vec<Vec<u8>>> for ByteRecord {
    fn from(fields: Vec<Vec<u8>>) -> Self {
        let field_count = fields.len();
        let bytes = fields.iter().map(Vec::len).sum();
        let mut record = Self::with_capacity(field_count, bytes);
        for field in fields {
            record.push_field(field);
        }
        record
    }
}

impl<T: AsRef<[u8]>> FromIterator<T> for ByteRecord {
    fn from_iter<I: IntoIterator<Item = T>>(iter: I) -> Self {
        let mut record = Self::new();
        record.extend(iter);
        record
    }
}

impl<T: AsRef<[u8]>> Extend<T> for ByteRecord {
    fn extend<I: IntoIterator<Item = T>>(&mut self, iter: I) {
        let fields = iter.into_iter();
        self.reserve(fields.size_hint().0, 0);
        for field in fields {
            self.push_field(field);
        }
    }
}

impl From<&TextRecord> for ByteRecord {
    fn from(record: &TextRecord) -> Self {
        record.to_byte_record()
    }
}

/// Moves the buffers of a text record into a byte record without copying them.
///
/// Fields, NULL markers, and the source position carry over unchanged.
///
/// ```
/// use coseva::{ByteRecord, TextRecord};
///
/// let text: TextRecord = ["Boston", "MA"].into_iter().collect();
/// let bytes = ByteRecord::from(text);
/// assert_eq!(bytes.get(0), Some(&b"Boston"[..]));
/// ```
impl From<TextRecord> for ByteRecord {
    fn from(record: TextRecord) -> Self {
        Self {
            storage: record.into_storage(),
        }
    }
}

/// Copies a borrowed record into an owned one and keeps its NULL markers and
/// source position.
///
/// To read a sequence of records, reuse one record with
/// [`Line::read_byte_record_into`](crate::Line::read_byte_record_into)
/// instead.
impl From<&Record<'_>> for ByteRecord {
    fn from(record: &Record<'_>) -> Self {
        Self::copied_from(record)
    }
}

impl From<ByteRecord> for Vec<Vec<u8>> {
    fn from(record: ByteRecord) -> Self {
        record.iter().map(<[u8]>::to_vec).collect()
    }
}

/// Iterator over fields in a [`ByteRecord`].
///
/// For a worked example, see [`ByteRecord`].
#[derive(Clone, Debug)]
pub struct ByteRecordIter<'record> {
    fields: FieldIter<'record>,
}

impl<'record> Iterator for ByteRecordIter<'record> {
    type Item = &'record [u8];

    // No `#[inline]` here. Without LTO the hint removes a call per field, but
    // under fat LTO it changes how callers' field loops optimize and slows the
    // encode builders, which walk a `ByteRecord`. `docs/PERF.md` shows the gap.
    // gamma::skip(fn_value.some, reason = "mutation causes non-termination or unbounded resource use")
    fn next(&mut self) -> Option<Self::Item> {
        self.fields.next()
    }

    fn nth(&mut self, n: usize) -> Option<Self::Item> {
        self.fields.nth(n)
    }

    fn count(self) -> usize {
        self.fields.count()
    }

    fn last(self) -> Option<Self::Item> {
        self.fields.last()
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        self.fields.size_hint()
    }
}

impl DoubleEndedIterator for ByteRecordIter<'_> {
    // gamma::skip(fn_value.some, reason = "mutation causes non-termination or unbounded resource use")
    fn next_back(&mut self) -> Option<Self::Item> {
        self.fields.next_back()
    }
}

impl ExactSizeIterator for ByteRecordIter<'_> {}

impl<'record> IntoIterator for &'record ByteRecord {
    type Item = &'record [u8];
    type IntoIter = ByteRecordIter<'record>;

    fn into_iter(self) -> Self::IntoIter {
        self.iter()
    }
}

/// Owning iterator over the fields of a [`ByteRecord`].
///
/// Calling `into_iter` on a [`ByteRecord`] moves its buffers into this
/// iterator without copying the whole record. Each yielded field allocates its
/// own `Vec<u8>`. If borrowed fields suffice, iterate over `&ByteRecord`
/// instead. See [`ByteRecord`] for a worked example.
#[derive(Debug)]
pub struct ByteRecordIntoIter {
    record: ByteRecord,
    index: usize,
}

impl Iterator for ByteRecordIntoIter {
    type Item = Vec<u8>;

    // gamma::skip(fn_value.some, reason = "mutation causes non-termination or unbounded resource use")
    fn next(&mut self) -> Option<Self::Item> {
        let field = self.record.get(self.index)?.to_vec();
        // gamma::skip(stmt.delete_assign, literal.int_decrement, reason = "mutation causes non-termination or unbounded resource use")
        self.index += 1;
        Some(field)
    }

    /// Skips without copying the skipped fields.
    fn nth(&mut self, n: usize) -> Option<Self::Item> {
        let index = self.index.saturating_add(n);
        let Some(field) = self.record.get(index) else {
            self.index = self.record.len();
            return None;
        };
        self.index = index + 1;
        Some(field.to_vec())
    }

    fn count(self) -> usize {
        self.len()
    }

    fn last(mut self) -> Option<Self::Item> {
        let remaining = self.len();
        self.nth(remaining.checked_sub(1)?)
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        let remaining = self.record.len() - self.index;
        (remaining, Some(remaining))
    }
}

/// Takes fields from the back by copying the last one and truncating the
/// record, so the fields still to come stay where they are.
impl DoubleEndedIterator for ByteRecordIntoIter {
    fn next_back(&mut self) -> Option<Self::Item> {
        let last = self.record.len().checked_sub(1)?;
        if last < self.index {
            return None;
        }
        // #[gamma::skip(try.propagate_to_unwrap, reason = "last is len - 1 and was checked against the consumed prefix, so get(last) cannot be None")]
        let field = self.record.get(last)?.to_vec();
        self.record.storage.truncate(last);
        Some(field)
    }
}

impl ExactSizeIterator for ByteRecordIntoIter {}

impl IntoIterator for ByteRecord {
    type Item = Vec<u8>;
    type IntoIter = ByteRecordIntoIter;

    fn into_iter(self) -> Self::IntoIter {
        ByteRecordIntoIter { record: self, index: 0 }
    }
}

/// Conservative per-reservation ceiling for untrusted Serde sequence-length
/// hints.
///
/// Reserving at most 4096 elements caps worst-case upfront allocation from a
/// hostile hint to 32 KiB for `usize` field endpoints on 64-bit targets (16 KiB
/// on 32-bit) and 4 KiB for a temporary `Vec<u8>` field buffer, while still
/// avoiding reallocations on typical wide records. Sequences longer than 4096
/// continue to deserialize completely by growing on demand.
#[cfg(any(test, feature = "serde"))]
const MAX_HINTED_FIELDS: usize = 4096;

#[cfg(any(test, feature = "serde"))]
#[inline]
pub(crate) fn bounded_sequence_hint(hint: Option<usize>) -> usize {
    hint.unwrap_or(0).min(MAX_HINTED_FIELDS)
}

#[cfg(any(test, feature = "serde"))]
fn collect_byte_sequence_into<'de, A: SeqAccess<'de>>(mut seq: A, scratch: &mut Vec<u8>) -> Result<(), A::Error> {
    scratch.clear();
    scratch.reserve(bounded_sequence_hint(seq.size_hint()));
    while let Some(byte) = seq.next_element::<u8>()? {
        scratch.push(byte);
    }
    Ok(())
}

/// Serializes as a sequence with one element per field: `None` for a null
/// field and `Some(bytes)` otherwise, so [`push_null`](Self::push_null)
/// survives a round trip. The position in the source is not serialized.
#[cfg(any(test, feature = "serde"))]
impl Serialize for ByteRecord {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut fields = serializer.serialize_seq(Some(self.len()))?;
        for (index, field) in self.iter().enumerate() {
            let field = (self.is_null(index) != Some(true)).then_some(FieldBytes(field));
            fields.serialize_element(&field)?;
        }
        fields.end()
    }
}

#[cfg(any(test, feature = "serde"))]
pub(crate) struct FieldBytes<'a>(pub(crate) &'a [u8]);

#[cfg(any(test, feature = "serde"))]
impl Serialize for FieldBytes<'_> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_bytes(self.0)
    }
}

/// Deserializes a sequence of optional fields matching
/// [`Serialize`](https://docs.rs/serde/latest/serde/trait.Serialize.html).
///
/// Each non-null element can be raw bytes, a sequence of byte values (as in
/// JSON), or a UTF-8 string. `None` or unit elements become explicit NULL
/// fields.
#[cfg(any(test, feature = "serde"))]
impl<'de> Deserialize<'de> for ByteRecord {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        deserializer.deserialize_seq(ByteRecordVisitor)
    }
}

#[cfg(any(test, feature = "serde"))]
struct ByteRecordVisitor;

#[cfg(any(test, feature = "serde"))]
impl<'de> Visitor<'de> for ByteRecordVisitor {
    type Value = ByteRecord;

    fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("a sequence of byte fields or nulls")
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<ByteRecord, A::Error> {
        let hinted = bounded_sequence_hint(seq.size_hint());
        let mut record = ByteRecord::with_capacity(hinted, 0);
        let mut scratch = Vec::new();
        while seq
            .next_element_seed(ByteFieldSeed {
                record: &mut record,
                scratch: &mut scratch,
            })?
            .is_some()
        {}
        Ok(record)
    }
}

#[cfg(any(test, feature = "serde"))]
struct ByteFieldSeed<'a> {
    record: &'a mut ByteRecord,
    scratch: &'a mut Vec<u8>,
}

#[cfg(any(test, feature = "serde"))]
impl<'de> DeserializeSeed<'de> for ByteFieldSeed<'_> {
    type Value = ();

    fn deserialize<D: Deserializer<'de>>(self, deserializer: D) -> Result<(), D::Error> {
        deserializer.deserialize_option(self)
    }
}

#[cfg(any(test, feature = "serde"))]
impl<'de> Visitor<'de> for ByteFieldSeed<'_> {
    type Value = ();

    fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("a byte field or null")
    }

    fn visit_none<E: de::Error>(self) -> Result<(), E> {
        self.record.push_null();
        Ok(())
    }

    fn visit_unit<E: de::Error>(self) -> Result<(), E> {
        self.visit_none()
    }

    fn visit_some<D: Deserializer<'de>>(self, deserializer: D) -> Result<(), D::Error> {
        deserializer.deserialize_bytes(self)
    }

    fn visit_bytes<E: de::Error>(self, v: &[u8]) -> Result<(), E> {
        self.record.push_field(v);
        Ok(())
    }

    fn visit_str<E: de::Error>(self, v: &str) -> Result<(), E> {
        self.visit_bytes(v.as_bytes())
    }

    fn visit_seq<A: SeqAccess<'de>>(self, seq: A) -> Result<(), A::Error> {
        collect_byte_sequence_into(seq, self.scratch)?;
        self.record.push_field(self.scratch);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::panic;

    use super::*;
    use crate::span::{Source, Span, SpanSet};
    #[cfg(any(test, feature = "serde"))]
    #[test]
    fn sequence_hint_bounds_are_checked_before_any_allocation() {
        for (hint, expected) in [
            (None, 0),
            (Some(0), 0),
            (Some(3), 3),
            (Some(MAX_HINTED_FIELDS - 1), MAX_HINTED_FIELDS - 1),
            (Some(MAX_HINTED_FIELDS), MAX_HINTED_FIELDS),
            (Some(MAX_HINTED_FIELDS + 1), MAX_HINTED_FIELDS),
            (Some(usize::MAX), MAX_HINTED_FIELDS),
        ] {
            assert_eq!(bounded_sequence_hint(hint), expected);
        }
    }

    #[cfg(any(test, feature = "serde"))]
    #[test]
    fn deserialization_caps_untrusted_field_count_hints_without_dropping_fields() {
        struct Hinted {
            remaining: usize,
            hint: Option<usize>,
        }
        impl<'de> SeqAccess<'de> for Hinted {
            type Error = de::value::Error;

            fn next_element_seed<T: DeserializeSeed<'de>>(&mut self, seed: T) -> Result<Option<T::Value>, Self::Error> {
                if self.remaining == 0 {
                    return Ok(None);
                }
                self.remaining -= 1;
                seed.deserialize(de::value::UnitDeserializer::new()).map(Some)
            }

            fn size_hint(&self) -> Option<usize> {
                self.hint
            }
        }
        for remaining in [0, 3] {
            for hint in [None, Some(0), Some(1), Some(7), Some(MAX_HINTED_FIELDS + 1)] {
                let record = ByteRecordVisitor.visit_seq(Hinted { remaining, hint }).expect("nullable fields");
                assert_eq!(record.len(), remaining);
                assert!(record.field_capacity() <= MAX_HINTED_FIELDS);
                let reserved = hint.unwrap_or(0).min(MAX_HINTED_FIELDS);
                if reserved >= remaining {
                    assert_eq!(record.field_capacity(), reserved);
                }
                assert_eq!(record.byte_capacity(), 0);
                for index in 0..remaining {
                    assert_eq!(record.is_null(index), Some(true));
                }
            }
        }

        // The hint cap bounds only the initial reservation; sequences larger
        // than `MAX_HINTED_FIELDS` must still deserialize every field.
        let total = MAX_HINTED_FIELDS + 1;
        let record = ByteRecordVisitor
            .visit_seq(Hinted {
                remaining: total,
                hint: Some(usize::MAX),
            })
            .unwrap();
        assert_eq!(record.len(), total);
        assert_eq!(record.is_null(0), Some(true));
        assert_eq!(record.is_null(total - 1), Some(true));
    }

    #[cfg(any(test, feature = "serde"))]
    #[test]
    fn byte_sequence_fields_use_bounded_hints_for_their_temporary_buffer() {
        struct HintedBytes<'a> {
            bytes: &'a [u8],
            hint: usize,
        }
        impl<'de> SeqAccess<'de> for HintedBytes<'_> {
            type Error = de::value::Error;

            fn next_element_seed<T: DeserializeSeed<'de>>(&mut self, seed: T) -> Result<Option<T::Value>, Self::Error> {
                let Some((&byte, rest)) = self.bytes.split_first() else {
                    return Ok(None);
                };
                self.bytes = rest;
                seed.deserialize(de::value::U8Deserializer::new(byte)).map(Some)
            }

            fn size_hint(&self) -> Option<usize> {
                Some(self.hint)
            }
        }
        for bytes in [b"".as_slice(), b"hello"] {
            for (hint, reserved) in [(17, 17), (usize::MAX, 4096)] {
                let mut collected = Vec::new();
                collect_byte_sequence_into(HintedBytes { bytes, hint }, &mut collected).unwrap();
                assert_eq!(collected.as_slice(), bytes);
                assert_eq!(collected.capacity(), reserved);

                let mut record = ByteRecord::new();
                let mut scratch = Vec::new();
                ByteFieldSeed {
                    record: &mut record,
                    scratch: &mut scratch,
                }
                .visit_seq(HintedBytes { bytes, hint })
                .unwrap();
                assert_eq!(record.iter().collect::<Vec<_>>(), [bytes]);
                assert_eq!(record.is_null(0), Some(false));
            }
        }
    }

    #[cfg(any(test, feature = "serde"))]
    #[test]
    fn byte_sequence_fields_reuse_scratch_buffer_across_fields_and_propagate_errors() {
        struct BytesSeq<'a>(&'a [u8]);
        impl<'de> SeqAccess<'de> for BytesSeq<'_> {
            type Error = de::value::Error;

            fn next_element_seed<T: DeserializeSeed<'de>>(&mut self, seed: T) -> Result<Option<T::Value>, Self::Error> {
                let Some((&byte, rest)) = self.0.split_first() else {
                    return Ok(None);
                };
                self.0 = rest;
                seed.deserialize(de::value::U8Deserializer::new(byte)).map(Some)
            }
        }

        let mut record = ByteRecord::new();
        let mut scratch = Vec::with_capacity(16);
        let initial_ptr = scratch.as_ptr();
        let initial_cap = scratch.capacity();

        for field in [b"alpha".as_slice(), b"", b"0123456789abcdef", b"z"] {
            ByteFieldSeed {
                record: &mut record,
                scratch: &mut scratch,
            }
            .visit_seq(BytesSeq(field))
            .unwrap();
            assert_eq!(scratch.as_ptr(), initial_ptr);
            assert_eq!(scratch.capacity(), initial_cap);
        }
        assert_eq!(
            record.iter().collect::<Vec<_>>(),
            [b"alpha".as_slice(), b"", b"0123456789abcdef", b"z"]
        );

        // Multi-field JSON roundtrip exercises `ByteRecordVisitor::visit_seq` with
        // empty, non-empty, and null fields, plus error propagation on invalid bytes.
        let decoded: ByteRecord = serde_json::from_str("[[97,98],[],null,[122]]").unwrap();
        assert_eq!(decoded.iter().collect::<Vec<_>>(), [b"ab".as_slice(), b"", b"", b"z"]);
        assert_eq!(decoded.null_flags().collect::<Vec<_>>(), [false, false, true, false]);
        let _err = serde_json::from_str::<ByteRecord>("[[97,256]]").unwrap_err();
    }

    #[cfg(any(test, feature = "serde"))]
    #[test]
    fn serde_unit_fields_remain_distinct_from_empty_fields() {
        let mut record = ByteRecord::new();
        let mut scratch = Vec::new();
        ByteFieldSeed {
            record: &mut record,
            scratch: &mut scratch,
        }
        .visit_unit::<de::value::Error>()
        .expect("a unit field represents NULL");
        record.push_field(b"");
        assert_eq!(record.iter().collect::<Vec<_>>(), [b"", b""]);
        assert_eq!(record.null_flags().collect::<Vec<_>>(), [true, false]);
    }

    #[derive(Default)]
    struct RecordingHasher {
        writes: Vec<u8>,
    }

    impl Hasher for RecordingHasher {
        fn finish(&self) -> u64 {
            self.writes.len() as u64
        }

        fn write(&mut self, bytes: &[u8]) {
            self.writes.extend_from_slice(bytes);
        }
    }

    /// The owned form must move the buffer of the record into the iterator
    /// instead of copying it. Comparing the buffer address before and after
    /// proves the transfer because a clone allocates at a new address.
    #[test]
    fn owned_iteration_transfers_the_buffer_instead_of_cloning_it() {
        let mut record = ByteRecord::new();
        record.push_field("alpha");
        record.push_field("beta");
        record.push_field("gamma");

        let before = record.as_slice().as_ptr();
        let iter = record.into_iter();
        assert_eq!(
            iter.record.as_slice().as_ptr(),
            before,
            "the field bytes were reallocated, so the record was copied"
        );

        let fields: Vec<Vec<u8>> = iter.collect();
        assert_eq!(fields, vec![b"alpha".to_vec(), b"beta".to_vec(), b"gamma".to_vec()]);
    }

    #[test]
    fn byte_record_truncate_and_trim_preserve_null_flags() {
        let mut record = ByteRecord::new();
        record.push_field("  a  ");
        record.push_null();
        record.push_field("  b  ");

        record.trim_fields_ascii();
        assert_eq!(record.get(0), Some(b"a".as_slice()));
        assert_eq!(record.is_null(1), Some(true));
        assert_eq!(record.get(2), Some(b"b".as_slice()));

        record.truncate(2);
        assert_eq!(record.len(), 2);
        assert_eq!(record.is_null(1), Some(true));
    }

    #[test]
    fn byte_record_replace_from_propagates_null_metadata() {
        let mut scratch = Vec::new();
        let spans = SpanSet::from([
            Span::from_valid_range(Source::Scratch, 0..0, false),
            Span::from_valid_null(Source::Scratch, 0),
        ]);
        scratch.extend_from_slice(b"");
        let source = super::Record::new(spans.resolved(b"", &scratch), 0..0, 0).with_null_aware(true);

        let mut dest = ByteRecord::new();
        dest.replace_from(&source);

        assert!(dest.null_aware());
        assert_eq!(dest.len(), 2);
        assert_eq!(dest.is_null(0), Some(false));
        assert_eq!(dest.is_null(1), Some(true));
    }

    #[test]
    fn equality_and_hashing_reflect_field_content() {
        let left: ByteRecord = [b"alpha".as_slice(), b"beta"].into_iter().collect();
        let equal: ByteRecord = [b"alpha".as_slice(), b"beta"].into_iter().collect();
        let different: ByteRecord = [b"alpha".as_slice(), b"gamma"].into_iter().collect();

        assert_eq!(left, equal);
        assert_ne!(left, different);

        let mut hasher = RecordingHasher::default();
        left.hash(&mut hasher);
        assert!(
            !hasher.writes.is_empty(),
            "hashing a populated record must feed its field layout and bytes to the hasher"
        );
    }

    #[test]
    fn storage_round_trip_preserves_fields_and_location() {
        let mut storage = RecordStorage::new();
        storage.push_field(b"value", crate::field_ends::MAX_FIELD_OFFSET);
        storage.set_location(17..29, 41);
        let record = ByteRecord::from_storage(storage);
        assert_eq!(record.byte_range(), 17..29);
        assert_eq!(record.index(), 41);

        let storage = record.into_storage();
        assert_eq!(storage.get(0), Some(b"value".as_slice()));
        assert_eq!(storage.byte_range(), 17..29);
        assert_eq!(storage.index(), 41);
    }

    #[test]
    fn byte_record_types_preserve_auto_traits() {
        use core::panic::{RefUnwindSafe, UnwindSafe};

        const fn assert_traits<T: Send + Sync + Unpin + UnwindSafe + RefUnwindSafe>() {}

        assert_traits::<ByteRecord>();
        assert_traits::<ByteRecordIter<'_>>();
        assert_traits::<ByteRecordIntoIter>();
    }

    #[test]
    fn capacity_controls_change_both_record_buffers() {
        let mut reserved = ByteRecord::new();
        reserved.reserve(10, 100);
        assert!(reserved.field_capacity() >= 10);
        assert!(reserved.byte_capacity() >= 100);

        let collected: ByteRecord = [b"".as_slice(); 10].into_iter().collect();
        assert_eq!(collected.len(), 10);
        assert_eq!(
            collected.field_capacity(),
            10,
            "the exact iterator lower bound should be reserved before pushing endpoints"
        );
        assert_eq!(
            collected.byte_capacity(),
            0,
            "reserving endpoint capacity must not allocate a byte buffer for empty fields"
        );

        let mut shrunk = ByteRecord::with_capacity(64, 256);
        shrunk.push_field(b"x");
        let before_shrink = (shrunk.field_capacity(), shrunk.byte_capacity());
        shrunk.shrink_to_fit();
        assert!(shrunk.field_capacity() <= before_shrink.0);
        assert!(shrunk.byte_capacity() <= before_shrink.1);
        assert!(shrunk.field_capacity() >= shrunk.len());
        assert!(shrunk.byte_capacity() >= shrunk.bytes_len());

        let mut reclaimed = ByteRecord::with_capacity(100_000, 100_000);
        reclaimed.push_field(b"x");
        let before_reclaim = (reclaimed.field_capacity(), reclaimed.byte_capacity());
        reclaimed.reclaim();
        assert!(reclaimed.field_capacity() <= before_reclaim.0);
        assert!(reclaimed.byte_capacity() <= before_reclaim.1);
        assert!(reclaimed.field_capacity() >= reclaimed.len());
        assert!(reclaimed.byte_capacity() >= reclaimed.bytes_len());
    }

    fn assert_location_cleared(record: &ByteRecord) {
        assert_eq!(record.byte_range(), 0..0);
        assert_eq!(record.index(), 0);
    }

    fn located_record() -> ByteRecord {
        let mut record: ByteRecord = [b"abc".as_slice(), b"def"].into_iter().collect();
        record.set_location(100..120, 9);
        record
    }

    #[test]
    fn successful_content_mutations_invalidate_source_metadata() {
        let mut record = located_record();
        record.clear();
        assert!(record.is_empty());
        assert_location_cleared(&record);

        let mut record = located_record();
        record.push_field(b"ghi");
        assert_location_cleared(&record);

        let mut record = located_record();
        record.push_null();
        assert_location_cleared(&record);

        let mut record = located_record();
        assert!(record.set_field(0, b"xyz"));
        assert_location_cleared(&record);

        let mut record = located_record();
        assert!(record.set_field(0, b"longer"));
        assert_location_cleared(&record);

        let mut record = located_record();
        assert!(record.set_null(1));
        assert_location_cleared(&record);

        let mut record = located_record();
        record.truncate(1);
        assert_eq!(record.len(), 1);
        assert_location_cleared(&record);

        let mut record = located_record();
        record.invalidate_source_metadata();
        assert_location_cleared(&record);
    }

    fn ten_field_spans() -> SpanSet {
        SpanSet::from([
            Span::from_valid_range(Source::Scratch, 0..1, false),
            Span::from_valid_range(Source::Scratch, 1..2, false),
            Span::from_valid_range(Source::Scratch, 2..3, false),
            Span::from_valid_range(Source::Scratch, 3..4, false),
            Span::from_valid_range(Source::Scratch, 4..5, false),
            Span::from_valid_range(Source::Scratch, 5..6, false),
            Span::from_valid_range(Source::Scratch, 6..7, false),
            Span::from_valid_range(Source::Scratch, 7..8, false),
            Span::from_valid_range(Source::Scratch, 8..9, false),
            Span::from_valid_range(Source::Scratch, 9..10, false),
        ])
    }

    #[test]
    fn replace_from_reserves_exact_storage_and_copies_location() {
        let scratch = *b"abcdefghij";
        let spans = ten_field_spans();
        let source = Record::new(spans.resolved(b"", &scratch), 200..210, 12).with_null_aware(true);
        let mut destination = ByteRecord::new();
        destination.replace_from(&source);

        assert_eq!(destination.len(), 10);
        assert_eq!(destination.as_slice(), b"abcdefghij");
        assert_eq!(destination.field_capacity(), 10);
        assert_eq!(destination.byte_capacity(), 10);
        assert_eq!(destination.byte_range(), 200..210);
        assert_eq!(destination.index(), 12);
        assert!(destination.null_aware());
    }

    struct MaxFieldOffsetGuard(Option<usize>);

    impl MaxFieldOffsetGuard {
        fn shrink_to(bound: usize) -> Self {
            let previous = crate::field_ends::TEST_MAX_FIELD_OFFSET.with(|cell| cell.replace(Some(bound)));
            Self(previous)
        }
    }

    impl Drop for MaxFieldOffsetGuard {
        fn drop(&mut self) {
            crate::field_ends::TEST_MAX_FIELD_OFFSET.with(|cell| cell.set(self.0));
        }
    }

    fn panic_message(payload: &(dyn core::any::Any + Send)) -> &str {
        if let Some(message) = payload.downcast_ref::<&str>() {
            message
        } else if let Some(message) = payload.downcast_ref::<String>() {
            message.as_str()
        } else {
            ""
        }
    }

    #[test]
    fn replace_from_honors_the_testable_field_offset_bound() {
        let scratch_ok = *b"a";
        let spans_ok = SpanSet::from([Span::from_valid_range(Source::Scratch, 0..1, false)]);
        let source_ok = Record::new(spans_ok.resolved(b"", &scratch_ok), 0..1, 0);

        let scratch_overflow = *b"ab";
        let spans_overflow = SpanSet::from([Span::from_valid_range(Source::Scratch, 0..2, false)]);
        let source_overflow = Record::new(spans_overflow.resolved(b"", &scratch_overflow), 0..2, 0);

        let mut destination = ByteRecord::new();
        let _guard = MaxFieldOffsetGuard::shrink_to(1);

        // Inclusive bound: a 1-byte field fits at bound 1.
        destination.replace_from(&source_ok);
        assert_eq!(destination.get(0), Some(b"a".as_slice()));

        let error = panic::catch_unwind(panic::AssertUnwindSafe(|| {
            destination.replace_from(&source_overflow);
        }))
        .expect_err("copying a field past the endpoint bound must not corrupt the endpoint");
        assert!(
            panic_message(error.as_ref()).contains("field offset 2 exceeds effective max_offset bound 1"),
            "unexpected panic payload: {:?}",
            panic_message(error.as_ref())
        );
    }

    #[cfg(any(test, feature = "serde"))]
    #[test]
    fn append_field_honors_the_testable_field_offset_bound() {
        let mut record = ByteRecord::new();
        let _guard = MaxFieldOffsetGuard::shrink_to(1);

        // Inclusive bound: a 1-byte field fits at bound 1.
        record.append_field(b"a");
        assert_eq!(record.get(0), Some(b"a".as_slice()));

        record.clear();
        let error = panic::catch_unwind(panic::AssertUnwindSafe(|| {
            record.append_field(b"ab");
        }))
        .expect_err("appending a field past the endpoint bound must not corrupt the endpoint");
        assert!(
            panic_message(error.as_ref()).contains("field offset 2 exceeds effective max_offset bound 1"),
            "unexpected panic payload: {:?}",
            panic_message(error.as_ref())
        );
    }

    #[test]
    fn byte_record_and_iterators_debug_omit_raw_payloads() {
        let mut record = ByteRecord::new();
        record.push_field(b"SECRET_BYTE_RECORD_XYZ");
        record.push_field(b"tail");
        record.set_location(5..31, 3);

        let record_debug = format!("{record:?}");
        assert!(record_debug.contains("ByteRecord"), "{record_debug}");
        assert!(record_debug.contains("len: 2"), "{record_debug}");
        assert!(record_debug.contains("bytes_len: 26"), "{record_debug}");
        assert!(record_debug.contains("index: 3"), "{record_debug}");
        assert!(!record_debug.contains("SECRET_BYTE_RECORD_XYZ"), "{record_debug}");
        assert!(!record_debug.contains("83, 69, 67"), "{record_debug}");

        let iter_debug = format!("{:?}", record.iter());
        assert!(iter_debug.contains("ByteRecordIter"), "{iter_debug}");
        assert!(iter_debug.contains("remaining: 2"), "{iter_debug}");
        assert!(!iter_debug.contains("SECRET_BYTE_RECORD_XYZ"), "{iter_debug}");
        assert!(!iter_debug.contains("83, 69, 67"), "{iter_debug}");

        let into_iter_debug = format!("{:?}", record.into_iter());
        assert!(into_iter_debug.contains("ByteRecordIntoIter"), "{into_iter_debug}");
        assert!(!into_iter_debug.contains("SECRET_BYTE_RECORD_XYZ"), "{into_iter_debug}");
        assert!(!into_iter_debug.contains("83, 69, 67"), "{into_iter_debug}");
    }
}
