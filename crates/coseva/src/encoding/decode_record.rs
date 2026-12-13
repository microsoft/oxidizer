// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use core::fmt;

use crate::span::ResolvedSpans;
use crate::{ByteRecord, Record};

/// Byte-oriented field access used by native typed decoders.
///
/// Lending [`Record`] views implement this trait. So do two adapters:
/// [`ByteRecordRef`], which borrows an owned [`ByteRecord`], and
/// [`MappedRecord`], which reorders the fields of another implementation.
/// Generated decoding reads fields only through this trait, so one
/// implementation serves every source.
/// For a worked example, see [`super::CsvDecode`].
pub trait DecodeRecord<'record> {
    /// Return one decoded field.
    #[must_use]
    fn get_field(&self, index: usize) -> Option<&'record [u8]>;

    /// Report whether this record distinguishes explicit NULL fields from
    /// present-but-empty fields.
    ///
    /// The default implementation returns `false`. This matches ordinary CSV
    /// sources where an empty field is never treated as NULL. Record types that
    /// can carry explicit NULL metadata (for example database-flavored
    /// [`ByteRecord`]/[`Record`] sources) override this to report `true` once
    /// configured accordingly.
    #[must_use]
    fn is_null_aware(&self) -> bool {
        false
    }

    /// Report whether the field at `index` is an explicit NULL.
    ///
    /// The default implementation returns `false`. This is meaningful only when
    /// [`Self::is_null_aware`] returns `true`. Non-NULL-aware sources always
    /// report `false` here regardless of field content.
    #[must_use]
    fn is_field_null(&self, _index: usize) -> bool {
        false
    }
}

impl<'record> DecodeRecord<'record> for Record<'record> {
    #[inline]
    fn get_field(&self, index: usize) -> Option<&'record [u8]> {
        self.get(index)
    }

    fn is_null_aware(&self) -> bool {
        self.null_aware
    }

    fn is_field_null(&self, index: usize) -> bool {
        self.is_null(index).unwrap_or(false)
    }
}

/// Zero-indirection field view handed to fused decoding.
///
/// Unlike [`Record`], this carries only what a decode needs: the two buffers a
/// field can live in and the record spans. There is no byte range, no record
/// index, and no header permutation. The fused path runs only after the parser
/// establishes that file columns already match the declared field order of the
/// target type.
///
/// The parser constructs this type, and [`super::CsvDecode::fused_decode`]
/// receives it.
///
/// Hidden from the docs: its constructor is crate-private, so this type exists
/// in the public signature of a hidden trait method and nowhere else. Callers
/// decode through [`Record`] instead.
#[doc(hidden)]
#[derive(Clone, Copy)]
pub struct FusedFields<'record> {
    spans: ResolvedSpans<'record>,
    null_aware: bool,
}

impl fmt::Debug for FusedFields<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("FusedFields")
            .field("len", &self.len())
            .field("null_aware", &self.null_aware)
            .finish_non_exhaustive()
    }
}

impl<'record> FusedFields<'record> {
    pub(crate) const fn new(spans: ResolvedSpans<'record>, null_aware: bool) -> Self {
        Self { spans, null_aware }
    }

    /// Number of fields the record actually held.
    #[must_use]
    #[inline]
    pub const fn len(&self) -> usize {
        self.spans.len()
    }

    /// Report whether the record held no fields at all.
    #[must_use]
    #[inline]
    pub const fn is_empty(&self) -> bool {
        self.spans.is_empty()
    }
}

impl<'record> DecodeRecord<'record> for FusedFields<'record> {
    #[inline]
    fn get_field(&self, index: usize) -> Option<&'record [u8]> {
        self.spans.get(index)
    }

    #[inline]
    fn is_null_aware(&self) -> bool {
        self.null_aware
    }

    #[inline]
    fn is_field_null(&self, index: usize) -> bool {
        self.spans.field_is_null(index)
    }
}

/// Borrowed field-access adapter for an owned [`ByteRecord`].
///
/// [`ByteRecord::decode`] wraps the record in this adapter, so most callers
/// use that method. Use the adapter directly to read fields through
/// [`DecodeRecord`]:
///
/// ```
/// use coseva::ByteRecord;
/// use coseva::encoding::{ByteRecordRef, DecodeRecord};
///
/// let record = ByteRecord::from_iter(["Boston", "650706"]);
/// let fields = ByteRecordRef::new(&record);
/// assert_eq!(fields.get_field(1), Some(&b"650706"[..]));
/// assert_eq!(fields.get_field(2), None);
/// ```
#[derive(Clone, Copy)]
pub struct ByteRecordRef<'record> {
    record: &'record ByteRecord,
}

impl fmt::Debug for ByteRecordRef<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ByteRecordRef")
            .field("len", &self.record.len())
            .field("bytes_len", &self.record.bytes_len())
            .field("null_aware", &self.record.null_aware())
            .finish_non_exhaustive()
    }
}

impl<'record> ByteRecordRef<'record> {
    /// Borrow an owned record for native typed decoding.
    #[must_use]
    pub const fn new(record: &'record ByteRecord) -> Self {
        Self { record }
    }
}

impl<'record> DecodeRecord<'record> for ByteRecordRef<'record> {
    fn get_field(&self, index: usize) -> Option<&'record [u8]> {
        self.record.get(index)
    }

    fn is_null_aware(&self) -> bool {
        self.record.null_aware()
    }

    fn is_field_null(&self, index: usize) -> bool {
        self.record.is_null(index).unwrap_or(false)
    }
}

/// Field-access adapter that applies a resolved header permutation.
///
/// For a worked example, see [`super::CsvDecode`].
#[derive(Clone, Copy)]
pub struct MappedRecord<'record, 'mapping, R: ?Sized> {
    record: &'record R,
    mapping: &'mapping [usize],
}

impl<R: fmt::Debug + ?Sized> fmt::Debug for MappedRecord<'_, '_, R> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("MappedRecord")
            .field("mapping_len", &self.mapping.len())
            .finish_non_exhaustive()
    }
}

impl<'record, 'mapping, R: ?Sized> MappedRecord<'record, 'mapping, R> {
    /// Wrap a record with target-field-to-source-field positions.
    #[must_use]
    pub const fn new(record: &'record R, mapping: &'mapping [usize]) -> Self {
        Self { record, mapping }
    }
}

impl<'record, R> DecodeRecord<'record> for MappedRecord<'_, '_, R>
where
    R: DecodeRecord<'record> + ?Sized,
{
    fn get_field(&self, index: usize) -> Option<&'record [u8]> {
        self.mapping.get(index).and_then(|&source| self.record.get_field(source))
    }

    fn is_null_aware(&self) -> bool {
        self.record.is_null_aware()
    }

    fn is_field_null(&self, index: usize) -> bool {
        self.mapping.get(index).is_some_and(|&source| self.record.is_field_null(source))
    }
}

#[cfg(test)]
mod tests {
    use super::{ByteRecordRef, DecodeRecord, FusedFields};
    use crate::span::{Source, Span, SpanSet};
    use crate::{ByteRecord, Record};

    fn spans() -> SpanSet {
        SpanSet::from([
            Span::new(Source::Input, 0..2, false).expect("in range"),
            Span::from_valid_null(Source::Input, 2),
        ])
    }

    #[test]
    fn a_null_aware_record_reports_its_null_field_through_the_decode_trait() {
        let spans = spans();
        let record = Record::new(spans.resolved(b"ab", b""), 0..2, 0).with_null_aware(true);
        assert!(record.is_null_aware());
        assert!(!record.is_field_null(0));
        assert!(record.is_field_null(1));
        // Past the end there is no field to be null.
        assert!(!record.is_field_null(2));
    }

    #[test]
    fn a_record_that_does_not_track_nulls_reports_none() {
        // A parser with no NULL syntax never marks a span, so every field is
        // present-but-empty rather than NULL.
        let spans = SpanSet::from([
            Span::new(Source::Input, 0..2, false).expect("in range"),
            Span::new(Source::Input, 2..2, false).expect("in range"),
        ]);
        let record = Record::new(spans.resolved(b"ab", b""), 0..2, 0);
        assert!(!record.is_null_aware());
        assert!(!record.is_field_null(0));
        assert!(!record.is_field_null(1));
    }

    #[test]
    fn fused_fields_report_their_length() {
        let spans = spans();
        let fields = FusedFields::new(spans.resolved(b"ab", b""), false);
        assert_eq!(fields.len(), 2);
        assert!(!fields.is_empty());

        let empty_spans = SpanSet::new();
        let empty = FusedFields::new(empty_spans.resolved(b"", b""), false);
        assert_eq!(empty.len(), 0);
        assert!(empty.is_empty());
    }

    #[test]
    fn fused_and_owned_adapters_report_null_metadata_exactly() {
        let spans = spans();
        let fields = FusedFields::new(spans.resolved(b"ab", b""), true);
        assert!(fields.is_null_aware());
        assert!(!fields.is_field_null(0));
        assert!(fields.is_field_null(1));

        let mut record = ByteRecord::new();
        record.push_field(b"value");
        record.push_null();
        let borrowed = ByteRecordRef::new(&record);
        assert!(borrowed.is_null_aware());
        assert!(!borrowed.is_field_null(0));
        assert!(borrowed.is_field_null(1));
        assert!(!borrowed.is_field_null(99));
    }

    #[test]
    fn field_adapters_debug_print_metadata_without_raw_payloads() {
        let input = b"SECRET_PAYLOAD_XYZ";
        let span_set = SpanSet::from([Span::new(Source::Input, 0..input.len(), false).expect("in range")]);
        let fused = FusedFields::new(span_set.resolved(input, b"SECRET_SCRATCH_XYZ"), true);
        let fused_debug = format!("{fused:?}");
        assert!(fused_debug.contains("FusedFields"));
        assert!(fused_debug.contains("len: 1"));
        assert!(fused_debug.contains("null_aware: true"));
        assert!(!fused_debug.contains("SECRET_PAYLOAD_XYZ"));
        assert!(!fused_debug.contains("SECRET_SCRATCH_XYZ"));
        assert!(!fused_debug.contains("83, 69, 67"));

        let mut record = ByteRecord::new();
        record.push_field(b"SECRET_PAYLOAD_XYZ");
        record.push_null();
        let borrowed = ByteRecordRef::new(&record);
        let borrowed_debug = format!("{borrowed:?}");
        assert!(borrowed_debug.contains("ByteRecordRef"));
        assert!(borrowed_debug.contains("len: 2"));
        assert!(borrowed_debug.contains("bytes_len: 18"));
        assert!(borrowed_debug.contains("null_aware: true"));
        assert!(!borrowed_debug.contains("SECRET_PAYLOAD_XYZ"));
        assert!(!borrowed_debug.contains("83, 69, 67"));

        let mapping = [1_usize, 0];
        let mapped = super::MappedRecord::new(&borrowed, &mapping);
        let mapped_debug = format!("{mapped:?}");
        assert!(mapped_debug.contains("MappedRecord"));
        assert!(mapped_debug.contains("mapping_len: 2"));
        assert!(!mapped_debug.contains("SECRET_PAYLOAD_XYZ"));
        assert!(!mapped_debug.contains("83, 69, 67"));
    }
}
