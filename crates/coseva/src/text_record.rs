// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! An independently owned CSV record whose fields are valid UTF-8.

#[cfg(all(not(any(test, feature = "std")), not(test)))]
use alloc::{borrow::ToOwned, string::String, vec::Vec};
#[cfg(any(test, feature = "serde"))]
use core::fmt;
use core::hash::{Hash, Hasher};
use core::ops::{Index, Range};
use core::str::{self, FromStr};

#[cfg(any(test, feature = "serde"))]
use ::serde::de::{DeserializeSeed, SeqAccess, Unexpected, Visitor};
#[cfg(any(test, feature = "serde"))]
use ::serde::ser::SerializeSeq as _;
#[cfg(target_arch = "x86_64")]
use coseva_unsafe::storage::CheckedRefill;
use coseva_unsafe::storage::{RecordStorage, Utf8FieldIter, Utf8FieldsRef, Utf8RecordError, Utf8RecordStorage};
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

#[cfg(any(test, feature = "serde"))]
use crate::byte_record::bounded_sequence_hint;
use crate::byte_record::field_index_out_of_bounds;
use crate::field_ends::max_field_offset;
use crate::field_projection::ProjectedTextFields;
use crate::{ByteRecord, Error, FieldProjection, Location, Record};
type ReplacedUtf8Error = (Utf8RecordError, Range<usize>, u64, usize);

/// An owned CSV record whose fields are valid UTF-8.
///
/// Like [`ByteRecord`], this type stores an owned record, and the reader
/// decodes UTF-8 once when reading the record. If fields are text, use
/// `TextRecord` so [`get`](Self::get) returns `&str` directly with no
/// per-access error handling.
///
/// Reuse one record across a read loop to avoid steady-state allocations.
/// [`Line::read_text_record_into`](crate::Line::read_text_record_into) refills
/// it in place when possible, though a refill may exchange its backing storage
/// and does not guarantee capacity preservation.
///
/// ```
/// use coseva::TextRecord;
/// use coseva::config::ParseOptions;
/// use coseva::format::Csv;
/// use coseva::stream::adapters::SliceReader;
///
/// let mut reader = SliceReader::<Csv>::new(
///     "city,country\nKøbenhavn,DK\n".as_bytes(),
///     ParseOptions::new(),
/// )?;
///
/// let mut record = TextRecord::new();
/// let mut line = reader
///     .next_line()?
///     .ok_or_else(|| std::io::Error::other("expected one record"))?;
/// line.read_text_record_into(&mut record)?;
///
/// assert_eq!(record.get(0), Some("København"));
/// assert_eq!(record.get(1), Some("DK"));
///
/// // Invalid UTF-8 is rejected when the record is read, not when it is used.
/// let mut reader = SliceReader::<Csv>::new(b"header\nh\xffi\n", ParseOptions::new())?;
/// let mut line = reader
///     .next_line()?
///     .ok_or_else(|| std::io::Error::other("expected one record"))?;
/// assert!(line.read_text_record_into(&mut record).is_err());
/// # Ok::<(), Box<dyn core::error::Error>>(())
/// ```
/// The record uses the same compact byte and endpoint storage as
/// [`ByteRecord`]. Bytes enter the record only after passing UTF-8 decoding,
/// so string accessors need no extra UTF-8 work.
#[derive(Clone, Debug, Default)]
pub struct TextRecord {
    inner: Utf8RecordStorage,
}

/// Compares decoded field text and explicit NULL markers, not the parser
/// metadata a record happens to carry.
///
/// Two records with the same fields and NULL markers are equal even from
/// different positions, so a parsed record can be compared directly against a
/// literal. An explicit NULL field is not equal to a non-NULL empty field.
impl PartialEq for TextRecord {
    fn eq(&self, other: &Self) -> bool {
        self.inner == other.inner
    }
}

impl Eq for TextRecord {}

impl Hash for TextRecord {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.inner.hash(state);
    }
}

impl TextRecord {
    /// Construct an empty record without allocating.
    ///
    /// ```
    /// use coseva::TextRecord;
    ///
    /// let record = TextRecord::new();
    /// assert_eq!(record.len(), 0);
    /// assert!(record.is_empty());
    /// ```
    #[inline]
    #[must_use]
    pub const fn new() -> Self {
        Self {
            inner: Utf8RecordStorage::new(),
        }
    }

    /// Construct an empty record with reusable capacity.
    ///
    /// ```
    /// use coseva::TextRecord;
    ///
    /// let record = TextRecord::with_capacity(4, 64);
    /// assert_eq!(record.len(), 0);
    /// assert!(record.is_empty());
    /// ```
    #[inline]
    #[must_use]
    pub fn with_capacity(fields: usize, bytes: usize) -> Self {
        Self {
            inner: Utf8RecordStorage::with_capacity(fields, bytes),
        }
    }

    /// Number of fields.
    #[inline]
    #[must_use]
    pub const fn len(&self) -> usize {
        self.inner.len()
    }

    /// Whether the record has no fields.
    #[inline]
    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.inner.is_empty()
    }

    /// Return one field.
    ///
    /// An explicit NULL field yields an empty slice, just like a non-NULL empty
    /// field. Use [`Self::is_null`] to tell them apart.
    #[must_use]
    #[inline(always)]
    #[expect(
        clippy::inline_always,
        reason = "inlining eliminates cross-method call overhead during projected field access"
    )]
    pub fn get(&self, index: usize) -> Option<&str> {
        self.inner.get(index)
    }

    /// Return the decoded-storage range occupied by one field.
    ///
    /// The returned range indexes [`Self::as_slice`].
    #[inline]
    #[must_use]
    pub fn range(&self, index: usize) -> Option<Range<usize>> {
        self.inner.range(index)
    }

    /// Whether a field is an explicit NULL rather than merely empty.
    #[inline]
    #[must_use]
    pub fn is_null(&self, index: usize) -> Option<bool> {
        self.inner.is_null(index)
    }

    /// Return all decoded fields as one contiguous string slice.
    ///
    /// Field boundaries are available through [`Self::range`].
    #[inline]
    #[must_use]
    pub fn as_slice(&self) -> &str {
        self.inner.as_str()
    }

    /// Return one field as bytes.
    #[inline]
    #[must_use]
    pub fn get_bytes(&self, index: usize) -> Option<&[u8]> {
        self.get(index).map(str::as_bytes)
    }

    /// Parse one field using [`FromStr`].
    ///
    /// An absent field (`index >= self.len()`) or an explicit NULL field yields
    /// `Ok(None)` without invoking [`FromStr::from_str`]. A present, non-NULL
    /// empty field (`""`) is passed to [`FromStr::from_str`], so numeric and
    /// other non-empty parsers return `Err`.
    ///
    /// ```
    /// use coseva::TextRecord;
    ///
    /// let mut record = TextRecord::new();
    /// record.push_field("650706");
    /// assert_eq!(record.parse::<u64>(0), Ok(Some(650_706)));
    /// assert_eq!(record.parse::<u64>(1), Ok(None));
    /// ```
    ///
    /// # Errors
    ///
    /// Returns the error from the target parser.
    pub fn parse<T: FromStr>(&self, index: usize) -> Result<Option<T>, T::Err> {
        if self.is_null(index) == Some(true) {
            return Ok(None);
        }
        self.get(index).map(str::parse).transpose()
    }

    #[inline]
    pub(crate) const fn storage(&self) -> &RecordStorage {
        self.inner.storage()
    }

    #[inline(always)]
    #[expect(clippy::inline_always, reason = "hoists raw storage pointers once per projected record")]
    pub(crate) fn fields_ref(&self) -> Utf8FieldsRef<'_> {
        self.inner.fields_ref()
    }

    /// Iterate over string fields.
    #[inline]
    #[must_use]
    pub const fn iter(&self) -> TextRecordIter<'_> {
        TextRecordIter { fields: self.inner.iter() }
    }

    /// Iterate over the fields selected by a projection, in projection order.
    ///
    /// Positions past the end of this record yield `None`.
    #[must_use]
    #[inline(always)]
    #[expect(clippy::inline_always, reason = "inlining keeps per-record text projection setup zero-overhead")]
    pub fn project<'projection, 'record>(
        &'record self,
        projection: &'projection FieldProjection,
    ) -> ProjectedTextFields<'projection, 'record> {
        ProjectedTextFields::new(projection, self)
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
    pub fn push_field(&mut self, field: impl AsRef<str>) {
        self.inner.push_field(field.as_ref(), max_field_offset());
        self.invalidate_source_metadata();
    }

    /// Append an explicit NULL field.
    ///
    /// NULL fields carry no bytes. [`Self::get`] and [`Self::iter`] yield an
    /// empty slice for them. Use [`Self::is_null`] to distinguish NULL from
    /// empty.
    pub fn push_null(&mut self) {
        self.inner.push_null(max_field_offset());
        self.invalidate_source_metadata();
    }

    /// Replace one field.
    ///
    /// The field is no longer NULL after this call, even when `field` is
    /// empty. Returns `false` when `index` is outside the record.
    ///
    /// # Panics
    ///
    /// Panics if replacing the field would make the record's total field bytes
    /// exceed `usize::MAX / 2`; storage checks the prospective length before
    /// mutating the record. On 64-bit targets this limit exceeds any possible
    /// allocation. On 32-bit targets it is 2 GiB, reachable only by growing a
    /// record by hand.
    pub fn set_field(&mut self, index: usize, field: impl AsRef<str>) -> bool {
        let field = field.as_ref();
        match self.inner.try_set_field_equal(index, field) {
            None => return false,
            Some(true) => {
                self.invalidate_source_metadata();
                return true;
            }
            Some(false) => {}
        }
        let updated = self.inner.set_field(index, field, max_field_offset());
        debug_assert!(updated, "a field that try_set_field_equal found must be replaceable");
        self.invalidate_source_metadata();
        true
    }

    /// Mark an existing field as an explicit NULL and discard its bytes.
    ///
    /// Returns `false` when `index` is outside the record.
    pub fn set_null(&mut self, index: usize) -> bool {
        if !self.inner.set_null(index, max_field_offset()) {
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
        self.inner.truncate(len);
        self.invalidate_source_metadata();
    }

    /// Remove all fields while retaining allocated capacity.
    pub fn clear(&mut self) {
        self.inner.clear();
    }

    /// Reserve capacity for additional fields and decoded UTF-8 bytes.
    pub fn reserve(&mut self, additional_fields: usize, additional_bytes: usize) {
        self.inner.reserve(additional_fields, additional_bytes);
    }

    /// Release capacity not needed by the current record.
    pub fn shrink_to_fit(&mut self) {
        self.inner.shrink_to_fit();
    }

    /// Current decoded-byte capacity.
    #[inline]
    #[must_use]
    pub const fn byte_capacity(&self) -> usize {
        self.inner.byte_capacity()
    }

    /// Current field-endpoint capacity.
    #[inline]
    #[must_use]
    pub const fn field_capacity(&self) -> usize {
        self.inner.field_capacity()
    }

    /// Raw byte range occupied by this record when parser-produced.
    #[must_use]
    #[inline]
    pub fn byte_range(&self) -> Range<usize> {
        self.inner.byte_range()
    }

    /// Zero-based record index.
    #[must_use]
    #[inline]
    pub const fn index(&self) -> u64 {
        self.inner.index()
    }

    /// Replace parser-origin metadata without changing field data.
    ///
    /// Ordinary field mutation clears this metadata.
    #[inline]
    pub fn set_location(&mut self, byte_range: Range<usize>, index: u64) {
        self.inner.set_location(byte_range, index);
    }

    #[inline]
    pub(crate) fn rebase_location(&mut self, consumed: usize) {
        let range = self.inner.byte_range();
        let index = self.inner.index();
        let rebased = match range.end.checked_add(consumed) {
            Some(end) => range.start + consumed..end,
            None => range.start.saturating_add(consumed)..range.end.saturating_add(consumed),
        };
        self.inner.set_location(rebased, index);
    }

    /// Lossily convert an owned byte record to UTF-8.
    ///
    /// Replaces invalid byte sequences independently within each field using
    /// `U+FFFD`. Valid input reuses the allocation of the byte record without
    /// copying and keeps parser-origin metadata.
    ///
    /// # Errors
    ///
    /// Returns [`ErrorKind::RecordTooLarge`](crate::ErrorKind::RecordTooLarge)
    /// if `U+FFFD` replacement expands the record past the maximum representable
    /// field byte offset.
    ///
    /// ```
    /// use coseva::{ByteRecord, TextRecord};
    ///
    /// let mut bytes = ByteRecord::new();
    /// bytes.push_field(&b"Bost\xffn"[..]);
    ///
    /// let text = TextRecord::from_byte_record_lossy(bytes)?;
    /// assert_eq!(text.get(0), Some("Bost\u{FFFD}n"));
    /// # Ok::<(), coseva::Error>(())
    /// ```
    #[inline(always)]
    #[expect(
        clippy::inline_always,
        reason = "inlining exposes the certified-ASCII zero-copy fast path to callers"
    )]
    pub fn from_byte_record_lossy(record: ByteRecord) -> Result<Self, Error> {
        Utf8RecordStorage::from_storage_lossy(record.into_storage(), max_field_offset())
            .map(|inner| Self { inner })
            .map_err(|overflow| {
                Error::new(
                    crate::ErrorKind::RecordTooLarge {
                        limit: overflow.max_offset(),
                    },
                    Location::UNKNOWN,
                )
            })
    }

    /// Whether any field of this record is an explicit NULL.
    #[must_use]
    pub(crate) const fn null_aware(&self) -> bool {
        self.inner.null_aware()
    }

    /// Copy this record into byte-oriented storage.
    ///
    /// ```
    /// use coseva::TextRecord;
    ///
    /// let mut text = TextRecord::new();
    /// text.push_field("Boston");
    ///
    /// let bytes = text.to_byte_record();
    /// assert_eq!(bytes.get(0), Some(&b"Boston"[..]));
    /// ```
    #[must_use]
    pub fn to_byte_record(&self) -> ByteRecord {
        ByteRecord::from_storage(self.inner.clone().into_storage())
    }

    pub(crate) fn into_storage(self) -> RecordStorage {
        self.inner.into_storage()
    }

    /// Convert a byte record to UTF-8 storage and reuse its buffers.
    ///
    /// Unlike [`TryFrom<ByteRecord>`](#impl-TryFrom%3CByteRecord%3E-for-TextRecord),
    /// which drops the input on failure, this method returns the original
    /// [`ByteRecord`] alongside the error so you can inspect or repair invalid
    /// UTF-8 records without cloning up front.
    ///
    /// ```
    /// use coseva::{ByteRecord, TextRecord};
    ///
    /// let mut bytes = ByteRecord::new();
    /// bytes.push_field("Boston");
    /// bytes.push_field(&b"Bost\xffn"[..]);
    ///
    /// let (bytes, error) = TextRecord::from_byte_record(bytes).expect_err("not UTF-8");
    /// assert_eq!(bytes.get(1), Some(&b"Bost\xffn"[..]));
    /// assert_eq!(error.location().field, 1);
    /// ```
    ///
    /// # Errors
    ///
    /// Returns the unchanged input together with an error naming the first
    /// field that is not valid UTF-8.
    pub fn from_byte_record(record: ByteRecord) -> Result<Self, (ByteRecord, Error)> {
        let storage = record.into_storage();
        match Utf8RecordStorage::try_from_storage(storage) {
            Ok(inner) => Ok(Self { inner }),
            Err((storage, _error)) => {
                let record = ByteRecord::from_storage(storage);
                let error = Self::field_utf8_error(&record);
                Err((record, error))
            }
        }
    }

    /// Attribute an already-detected UTF-8 failure to the field holding it.
    ///
    /// Runs only when the concatenated buffer fails UTF-8 decoding or a field
    /// boundary splits a sequence. Only the error path pays to walk individual
    /// fields.
    #[cold]
    #[inline(never)]
    fn field_utf8_error(source: &ByteRecord) -> Error {
        source
            .iter()
            .enumerate()
            .find_map(|(index, field)| {
                str::from_utf8(field)
                    .err()
                    .map(|error| Error::utf8(error, index, Location::UNKNOWN))
            })
            .expect("a record of individually valid fields concatenates to valid UTF-8")
    }

    #[cfg(test)]
    #[inline(always)]
    #[expect(clippy::inline_always, reason = "the refill closure must disappear from the owned-record hot path")]
    fn refill_with<E>(&mut self, refill: impl FnOnce(&mut RecordStorage) -> Result<(), E>) -> Result<Result<(), E>, Utf8RecordError> {
        self.inner.refill_with(refill)
    }

    /// Refill this record in place through an overwriting parser callback and
    /// validate UTF-8 before retaining the result.
    ///
    /// Unlike `refill_with`, this does not clear `self` before calling
    /// `refill`: whenever `refill` returns `Ok(())`, it must have completely
    /// overwritten all prior field bytes, endpoints, NULL flags, and location
    /// metadata. If `refill` returns `Err(e)`, panics, or writes invalid UTF-8,
    /// the storage is cleared on rollback to preserve the UTF-8 invariant.
    ///
    /// Returns:
    /// - `Ok(Ok(()))` when `refill` succeeded and the new bytes are valid UTF-8.
    /// - `Ok(Err(e))` when `refill` failed with caller error `e` (storage cleared).
    /// - `Err((error, byte_range, index, len))` when `refill` returned `Ok(())`
    ///   but UTF-8 validation failed, carrying the rejected record's metadata
    ///   captured before rollback cleared storage.
    #[inline(always)]
    #[expect(clippy::inline_always, reason = "the refill closure must disappear from the owned-record hot path")]
    pub(crate) fn refill_replaced<E>(
        &mut self,
        refill: impl FnOnce(&mut RecordStorage) -> Result<(), E>,
    ) -> Result<Result<(), E>, ReplacedUtf8Error> {
        self.inner.refill_replaced(refill)
    }

    /// Attempt a checked refill and validate UTF-8 before returning `Some(token)`.
    ///
    /// Rollback clears only this record's storage when `refill` returns `None`
    /// or UTF-8 validation fails; it does not undo external mutations. Callers
    /// must leave cursor and parser state uncommitted inside `refill` and apply
    /// the returned commit token only after `Some(token)` is returned.
    #[cfg(target_arch = "x86_64")]
    #[inline(always)]
    #[expect(
        clippy::inline_always,
        reason = "the transactional refill callback must disappear from the streaming text hot path"
    )]
    pub(crate) fn try_refill_checked_with<Ctx, T, R: CheckedRefill<Ctx, T>>(&mut self, ctx: Ctx, refill: R) -> Option<T> {
        self.inner.try_refill_checked_with(ctx, refill)
    }

    fn invalidate_source_metadata(&mut self) {
        self.inner.set_location(0..0, 0);
    }
}

/// Borrows a field by position.
///
/// # Panics
///
/// Panics if `index` is out of range. Use [`TextRecord::get`] to handle a
/// missing field without panicking.
impl Index<usize> for TextRecord {
    type Output = str;

    #[track_caller]
    fn index(&self, index: usize) -> &Self::Output {
        match self.get(index) {
            Some(field) => field,
            None => field_index_out_of_bounds(index, self.len()),
        }
    }
}

impl From<Vec<String>> for TextRecord {
    fn from(fields: Vec<String>) -> Self {
        let field_count = fields.len();
        let bytes = fields.iter().map(String::len).sum();
        let mut record = Self::with_capacity(field_count, bytes);
        for field in fields {
            record.push_field(field);
        }
        record
    }
}

impl<T: AsRef<str>> FromIterator<T> for TextRecord {
    fn from_iter<I: IntoIterator<Item = T>>(iter: I) -> Self {
        let mut record = Self::new();
        record.extend(iter);
        record
    }
}

impl<T: AsRef<str>> Extend<T> for TextRecord {
    fn extend<I: IntoIterator<Item = T>>(&mut self, iter: I) {
        let fields = iter.into_iter();
        self.reserve(fields.size_hint().0, 0);
        for field in fields {
            self.push_field(field);
        }
    }
}

impl From<TextRecord> for Vec<String> {
    fn from(record: TextRecord) -> Self {
        record.iter().map(str::to_owned).collect()
    }
}

/// Converts a byte record to UTF-8 storage.
///
/// ```
/// use coseva::{ByteRecord, TextRecord};
///
/// let mut record = ByteRecord::new();
/// record.push_field("Boston");
/// let text = TextRecord::try_from(&record)?;
/// assert_eq!(text.get(0), Some("Boston"));
/// # Ok::<(), coseva::Error>(())
/// ```
///
/// # Errors
///
/// Returns the first field that is not valid UTF-8.
impl TryFrom<&ByteRecord> for TextRecord {
    type Error = Error;

    fn try_from(record: &ByteRecord) -> Result<Self, Self::Error> {
        match Utf8RecordStorage::try_from_storage(record.storage.clone()) {
            Ok(inner) => Ok(Self { inner }),
            Err((_storage, _error)) => Err(Self::field_utf8_error(record)),
        }
    }
}

/// Converts a byte record to UTF-8 storage and reuses its buffers.
///
/// # Errors
///
/// Returns the first field that is not valid UTF-8 and drops the input. Use
/// [`TextRecord::from_byte_record`] to get the input back on failure.
impl TryFrom<ByteRecord> for TextRecord {
    type Error = Error;

    fn try_from(record: ByteRecord) -> Result<Self, Self::Error> {
        Self::from_byte_record(record).map_err(|(_record, error)| error)
    }
}

impl TryFrom<&Record<'_>> for TextRecord {
    type Error = Error;

    fn try_from(record: &Record<'_>) -> Result<Self, Self::Error> {
        let mut output = Self::with_capacity(record.len(), record.byte_range.len());
        for (index, field) in record.iter().enumerate() {
            if record.is_null(index) == Some(true) {
                output.inner.push_null(max_field_offset());
                continue;
            }
            let field = str::from_utf8(field).map_err(|error| Error::utf8(error, index, Location::UNKNOWN))?;
            output.inner.push_field(field, max_field_offset());
        }
        output.inner.set_null_aware(record.null_aware);
        output.set_location(record.byte_range(), record.index());
        Ok(output)
    }
}

/// Iterator over fields in a [`TextRecord`].
///
/// For a worked example, see [`TextRecord`].
#[derive(Clone, Debug)]
pub struct TextRecordIter<'record> {
    fields: Utf8FieldIter<'record>,
}

impl<'record> Iterator for TextRecordIter<'record> {
    type Item = &'record str;

    // gamma::skip(fn_value.some, reason = "returning a value without consuming a field made collection unbounded and exceeded the memory limit")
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

impl DoubleEndedIterator for TextRecordIter<'_> {
    // gamma::skip(fn_value.some, reason = "returning a value without consuming a field made collection unbounded and exceeded the memory limit")
    fn next_back(&mut self) -> Option<Self::Item> {
        self.fields.next_back()
    }
}

impl ExactSizeIterator for TextRecordIter<'_> {}

impl<'record> IntoIterator for &'record TextRecord {
    type Item = &'record str;
    type IntoIter = TextRecordIter<'record>;

    fn into_iter(self) -> Self::IntoIter {
        self.iter()
    }
}

/// Owning iterator over the fields of a [`TextRecord`].
///
/// Calling `into_iter` on a [`TextRecord`] moves its buffer into this
/// iterator without copying the whole record. Each yielded field allocates its
/// own `String`. If borrowed fields suffice, iterate over `&TextRecord`
/// instead. See [`TextRecord`] for a worked example.
#[derive(Debug)]
pub struct TextRecordIntoIter {
    record: TextRecord,
    index: usize,
}

impl Iterator for TextRecordIntoIter {
    type Item = String;

    fn next(&mut self) -> Option<Self::Item> {
        let field = self.record.get(self.index)?.to_owned();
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
        Some(field.to_owned())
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
impl DoubleEndedIterator for TextRecordIntoIter {
    fn next_back(&mut self) -> Option<Self::Item> {
        let last = self.record.len().checked_sub(1)?;
        if last < self.index {
            return None;
        }
        // #[gamma::skip(try.propagate_to_unwrap, reason = "last is len - 1 and was checked against the consumed prefix, so get(last) cannot be None")]
        let field = self.record.get(last)?.to_owned();
        self.record.inner.truncate(last);
        Some(field)
    }
}

impl ExactSizeIterator for TextRecordIntoIter {}

impl IntoIterator for TextRecord {
    type Item = String;
    type IntoIter = TextRecordIntoIter;

    fn into_iter(self) -> Self::IntoIter {
        TextRecordIntoIter { record: self, index: 0 }
    }
}

/// Serializes as a sequence with one element per field: `None` for a null
/// field and `Some(text)` otherwise, so [`push_null`](Self::push_null)
/// survives a round trip. The position in the source is not serialized.
#[cfg(any(test, feature = "serde"))]
impl Serialize for TextRecord {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut fields = serializer.serialize_seq(Some(self.len()))?;
        for (index, field) in self.iter().enumerate() {
            fields.serialize_element(&(self.is_null(index) != Some(true)).then_some(field))?;
        }
        fields.end()
    }
}

/// Accepts a sequence of optional fields matching
/// [`Serialize`](https://docs.rs/serde/latest/serde/trait.Serialize.html).
///
/// Each non-null element can be a string or valid UTF-8 bytes; `None` or unit
/// elements become explicit NULL fields.
#[cfg(any(test, feature = "serde"))]
impl<'de> Deserialize<'de> for TextRecord {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        deserializer.deserialize_seq(TextRecordVisitor)
    }
}

#[cfg(any(test, feature = "serde"))]
struct TextRecordVisitor;

#[cfg(any(test, feature = "serde"))]
impl<'de> Visitor<'de> for TextRecordVisitor {
    type Value = TextRecord;

    fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("a sequence of text fields or nulls")
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<TextRecord, A::Error> {
        let hinted = bounded_sequence_hint(seq.size_hint());
        let mut record = TextRecord::with_capacity(hinted, 0);
        while seq.next_element_seed(TextFieldSeed(&mut record))?.is_some() {}
        Ok(record)
    }
}

#[cfg(any(test, feature = "serde"))]
struct TextFieldSeed<'a>(&'a mut TextRecord);

#[cfg(any(test, feature = "serde"))]
impl<'de> DeserializeSeed<'de> for TextFieldSeed<'_> {
    type Value = ();

    fn deserialize<D: Deserializer<'de>>(self, deserializer: D) -> Result<(), D::Error> {
        deserializer.deserialize_option(self)
    }
}

#[cfg(any(test, feature = "serde"))]
impl<'de> Visitor<'de> for TextFieldSeed<'_> {
    type Value = ();

    fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("a text field or null")
    }

    fn visit_none<E: de::Error>(self) -> Result<(), E> {
        self.0.push_null();
        Ok(())
    }

    fn visit_unit<E: de::Error>(self) -> Result<(), E> {
        self.visit_none()
    }

    fn visit_some<D: Deserializer<'de>>(self, deserializer: D) -> Result<(), D::Error> {
        deserializer.deserialize_str(self)
    }

    fn visit_str<E: de::Error>(self, v: &str) -> Result<(), E> {
        self.0.push_field(v);
        Ok(())
    }

    fn visit_bytes<E: de::Error>(self, v: &[u8]) -> Result<(), E> {
        match str::from_utf8(v) {
            Ok(field) => self.visit_str(field),
            Err(_) => Err(E::invalid_value(Unexpected::Bytes(v), &self)),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::panic;

    use super::*;
    use crate::span::{Source, Span, SpanSet};

    #[test]
    fn try_from_byte_record_ref_handles_empty_valid_and_invalid_utf8() {
        let empty = ByteRecord::new();
        let empty_text = TextRecord::try_from(&empty).expect("empty byte record is valid UTF-8");
        assert!(empty_text.is_empty());
        assert_eq!((empty_text.field_capacity(), empty_text.byte_capacity()), (0, 0));

        let valid = ByteRecord::from(vec![b"hello".to_vec(), "東京".as_bytes().to_vec(), b"".to_vec()]);
        let text = TextRecord::try_from(&valid).expect("valid UTF-8");
        assert_eq!(text.iter().collect::<Vec<_>>(), ["hello", "東京", ""]);

        let invalid = ByteRecord::from(vec![b"ok".to_vec(), vec![0xFF, 0xFE]]);
        let error = TextRecord::try_from(&invalid).expect_err("invalid UTF-8 must fail");
        assert!(error.is_utf8());
        assert_eq!(error.location().field, 1);

        // A valid UTF-8 two-byte sequence split across two fields must fail on field 0.
        let split = ByteRecord::from(vec![vec![0xC3], vec![0xA9]]);
        let error = TextRecord::try_from(&split).expect_err("split UTF-8 sequence must fail");
        assert!(error.is_utf8());
        assert_eq!(error.location().field, 0);
    }

    #[cfg(any(test, feature = "serde"))]
    #[test]
    fn serde_unit_fields_remain_distinct_from_empty_fields() {
        let mut record = TextRecord::new();
        TextFieldSeed(&mut record)
            .visit_unit::<de::value::Error>()
            .expect("a unit field represents NULL");
        record.push_field("");
        assert_eq!(record.iter().collect::<Vec<_>>(), ["", ""]);
        assert_eq!(record.is_null(0), Some(true));
        assert_eq!(record.is_null(1), Some(false));
    }

    #[test]
    fn rebasing_saturates_locations_without_changing_fields_or_record_indices() {
        for (range, consumed, expected) in [
            (10..20, 3, 13..23),
            (usize::MAX - 10..usize::MAX - 5, 6, usize::MAX - 4..usize::MAX),
            (usize::MAX - 1..usize::MAX, 2, usize::MAX..usize::MAX),
            (0..1, usize::MAX, usize::MAX..usize::MAX),
        ] {
            let mut record = TextRecord::new();
            record.push_field("text");
            record.set_location(range, 7);
            record.rebase_location(consumed);
            assert_eq!(record.byte_range(), expected);
            assert_eq!(record.index(), 7);
            assert_eq!(record.iter().collect::<Vec<_>>(), ["text"]);
        }
    }

    #[test]
    fn every_field_mutation_invalidates_source_metadata_but_noop_truncate_does_not() {
        fn set_source(record: &mut TextRecord) {
            record.set_location(10..20, 7);
        }

        fn assert_invalidated(record: &TextRecord) {
            assert_eq!(record.byte_range(), 0..0);
            assert_eq!(record.index(), 0);
        }

        let mut record = TextRecord::from(vec!["a".to_owned(), "bb".to_owned()]);

        set_source(&mut record);
        record.push_field("ccc");
        assert_invalidated(&record);

        set_source(&mut record);
        record.push_null();
        assert_invalidated(&record);

        set_source(&mut record);
        assert!(record.set_field(0, "z"));
        assert_invalidated(&record);

        set_source(&mut record);
        assert!(record.set_field(0, "longer"));
        assert_invalidated(&record);

        set_source(&mut record);
        assert!(record.set_null(1));
        assert_invalidated(&record);

        set_source(&mut record);
        record.truncate(1);
        assert_invalidated(&record);

        set_source(&mut record);
        record.clear();
        assert_invalidated(&record);

        record.push_field("same");
        set_source(&mut record);
        record.truncate(record.len());
        assert_eq!(record.byte_range(), 10..20);
        assert_eq!(record.index(), 7);

        record.invalidate_source_metadata();
        assert_invalidated(&record);
    }

    /// The owned form must move the buffer of the record into the iterator
    /// instead of copying it. Comparing the buffer address before and after
    /// proves the transfer because a clone allocates at a new address.
    #[test]
    fn owned_iteration_transfers_the_buffer_instead_of_cloning_it() {
        let mut record = TextRecord::new();
        record.push_field("alpha");
        record.push_field("beta");

        let before = record.as_slice().as_ptr();
        let iter = record.into_iter();
        assert_eq!(
            iter.record.as_slice().as_ptr(),
            before,
            "the field bytes were reallocated, so the record was copied"
        );

        let fields: Vec<String> = iter.collect();
        assert_eq!(fields, vec!["alpha".to_owned(), "beta".to_owned()]);
    }

    #[test]
    fn lossy_conversion_preserves_null_awareness_without_a_null_field() {
        for (field, expected) in [(b"\xff".as_slice(), "\u{FFFD}"), (b"valid", "valid")] {
            let mut bytes = ByteRecord::new();
            bytes.push_null();
            assert!(bytes.set_field(0, field));
            assert_eq!(bytes.is_null(0), Some(false));
            assert!(bytes.null_aware());

            let text = TextRecord::from_byte_record_lossy(bytes).unwrap();
            assert_eq!(text.get(0), Some(expected));
            assert_eq!(text.is_null(0), Some(false));
            assert!(text.null_aware());
        }
    }

    #[test]
    fn try_from_record_for_string_record_preserves_null_flags() {
        let scratch = Vec::new();
        let spans = SpanSet::from([
            Span::from_valid_range(Source::Input, 0..1, false),
            Span::from_valid_null(Source::Input, 1),
            Span::from_valid_range(Source::Input, 1..2, false),
        ]);
        let input = b"ab";
        let record = super::Record::new(spans.resolved(input, &scratch), 10..20, 7).with_null_aware(true);

        let strings = TextRecord::try_from(&record).expect("valid UTF-8");
        assert!(strings.null_aware());
        assert_eq!(strings.len(), 3);
        assert_eq!(strings.is_null(0), Some(false));
        assert_eq!(strings.is_null(1), Some(true));
        assert_eq!(strings.is_null(2), Some(false));
        assert_eq!(strings.get(1), Some(""));
        assert_eq!(strings.get(2), Some("b"));
        assert_eq!(strings.byte_range(), 10..20);
        assert_eq!(strings.index(), 7);
    }

    #[test]
    fn try_from_record_preserves_null_awareness_without_a_null_field() {
        let scratch = Vec::new();
        let spans = SpanSet::from([
            Span::from_valid_range(Source::Input, 0..1, false),
            Span::from_valid_range(Source::Input, 1..2, false),
        ]);
        let record = super::Record::new(spans.resolved(b"ab", &scratch), 10..20, 7).with_null_aware(true);

        let strings = TextRecord::try_from(&record).expect("valid UTF-8");
        assert_eq!(strings.is_null(0), Some(false));
        assert_eq!(strings.is_null(1), Some(false));
        assert!(strings.null_aware());
    }

    #[test]
    fn panicking_refill_cannot_publish_invalid_utf8() {
        let mut record = TextRecord::with_capacity(2, 32);
        let capacity = record.byte_capacity();

        let panic = panic::catch_unwind(panic::AssertUnwindSafe(|| {
            let _ = record.refill_with::<()>(|storage| {
                storage.extend_bytes(&[0xff]);
                panic!("abort refill");
            });
        }));

        assert!(panic.is_err());
        assert_eq!(record.as_slice(), "");
        assert!(record.is_empty());
        assert_eq!(record.byte_capacity(), capacity);
    }

    #[test]
    fn text_record_set_field_handles_equal_different_and_out_of_range_indices() {
        let mut record = TextRecord::new();
        record.push_field("foo");
        assert!(record.set_field(0, "bar")); // equal length
        assert!(record.set_field(0, "bar")); // same exact content
        assert!(record.set_field(0, "longer_than_before")); // different length
        assert!(record.set_field(0, "longer_than_before")); // same exact content again
        assert_eq!(record.get(0), Some("longer_than_before"));
        assert!(!record.set_field(10, "baz")); // out of bounds
    }

    #[test]
    fn from_byte_record_lossy_preserves_null_flags_and_location() {
        let mut byte_rec = ByteRecord::new();
        byte_rec.push_field(&b"foo\xff"[..]);
        byte_rec.push_null();
        byte_rec.set_location(40..60, 13);
        let text_rec = TextRecord::from_byte_record_lossy(byte_rec).unwrap();
        assert_eq!(text_rec.len(), 2);
        assert_eq!(text_rec.get(0), Some("foo\u{FFFD}"));
        assert!(text_rec.is_null(1).unwrap());
        assert!(text_rec.null_aware());
        assert_eq!(text_rec.byte_range(), 40..60);
        assert_eq!(text_rec.index(), 13);
    }

    #[test]
    fn from_byte_record_lossy_returns_error_when_repair_exceeds_max_field_offset() {
        let mut byte_rec = ByteRecord::new();
        byte_rec.push_field(&b"\xff"[..]);
        let error = crate::field_ends::TEST_MAX_FIELD_OFFSET.with(|slot| {
            let previous = slot.replace(Some(2));
            let result = TextRecord::from_byte_record_lossy(byte_rec);
            slot.set(previous);
            result.expect_err("U+FFFD expansion should exceed the test limit")
        });
        assert_eq!(error.kind(), crate::ErrorKind::RecordTooLarge { limit: 2 });
    }

    #[test]
    fn text_record_types_preserve_auto_traits() {
        use core::panic::{RefUnwindSafe, UnwindSafe};

        const fn assert_traits<T: Send + Sync + Unpin + UnwindSafe + RefUnwindSafe>() {}

        assert_traits::<TextRecord>();
        assert_traits::<TextRecordIter<'_>>();
        assert_traits::<TextRecordIntoIter>();
    }

    #[test]
    fn debug_output_bounds_field_count_and_field_length() {
        let mut record = TextRecord::new();
        let long_field = format!("{}HIDDEN_SUFFIX", "a".repeat(80));
        record.push_field(&long_field);
        for i in 1..20 {
            record.push_field(format!("col{i}"));
        }
        let shown = format!("{record:?}");
        assert!(shown.contains("TextRecord"), "{shown}");
        assert!(shown.contains("... (93 bytes)"), "{shown}");
        assert!(!shown.contains("HIDDEN_SUFFIX"), "{shown}");
        assert!(shown.contains("\"col15\""), "{shown}");
        assert!(!shown.contains("\"col16\""), "{shown}");
        assert!(shown.contains(".."), "{shown}");
    }
}
