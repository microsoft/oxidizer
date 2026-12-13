// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Compile-time guarantees about the traits the public types implement.
//!
//! These assertions fail at compile time, so an accidental loss of `Send`,
//! `Sync`, or `Unpin` on a public type is caught before it reaches users.

#![cfg(feature = "std")]

use std::cell::Cell;
use std::hash::{Hash, Hasher};
#[cfg(feature = "index")]
use std::io::Cursor;
use std::io::Empty;
use std::num::NonZeroUsize;
use std::panic::{RefUnwindSafe, UnwindSafe};
use std::rc::Rc;

#[cfg(feature = "compact_str")]
use compact_str::CompactString;
use coseva::config::{
    BlankRecords, EmitOptions, Escape, FieldCount, FormatOptions, Headers, InitialSpace, Limits, Nulls, ParseOptions, Quoting, ReadBom,
    RecordEnding, Recovery, Syntax, Whitespace, WriteBom, WriteHeaders,
};
use coseva::encoding::{ByteRecordRef, CollectVisitor, DecodeRecord, EncodeField, EncodeVisitor, MappedRecord};
use coseva::format::{Csv, Dynamic, StaticFormat};
#[cfg(feature = "index")]
use coseva::index::{BoundReader, BoundSource, CsvIndex, CsvIndexReader, IndexOptions};
#[cfg(feature = "serde")]
use coseva::iter::DeserializedRecords;
use coseva::iter::{
    ByteRecordIntoIter, ByteRecordIter, ByteRecords, DecodedRecords, ProjectedFields, ProjectedTextFields, RecordIter, TextRecordIntoIter,
    TextRecordIter, TextRecords,
};
#[cfg(feature = "parallel")]
use coseva::parallel::{ParallelParser, ParallelParserBuilder};
use coseva::stream::adapters::{BytesWriter, IoReader, IoWriter, PendingBytesRecord, PendingIoRecord, SliceReader};
use coseva::stream::{ByteReader, PendingRecord, ReaderItems, RecordWriter, WriterChunks};
use coseva::{ByteRecord, Column, Error, ErrorKind, FieldProjection, Line, Location, MatchKind, Predicate, Record, TextRecord};

const fn assert_send_sync<T: Send + Sync>() {}
const fn assert_unpin<T: Unpin>() {}
const fn assert_unwind_safe<T: UnwindSafe + RefUnwindSafe>() {}
const fn assert_hash_key<T: Eq + Hash>() {}
const fn assert_static_format<T: StaticFormat>() {}

trait AssertNotStaticFormat<Marker> {
    fn check() {}
}

impl<T: ?Sized> AssertNotStaticFormat<()> for T {}
impl<T: ?Sized + StaticFormat> AssertNotStaticFormat<u8> for T {}

trait AssertNotSend<Marker> {
    fn check() {}
}

impl<T: ?Sized> AssertNotSend<()> for T {}
impl<T: ?Sized + Send> AssertNotSend<u8> for T {}

trait AssertNotSync<Marker> {
    fn check() {}
}

impl<T: ?Sized> AssertNotSync<()> for T {}
impl<T: ?Sized + Sync> AssertNotSync<u8> for T {}

trait AssertNotUnwindSafe<Marker> {
    fn check() {}
}

impl<T: ?Sized> AssertNotUnwindSafe<()> for T {}
impl<T: ?Sized + UnwindSafe> AssertNotUnwindSafe<u8> for T {}

trait AssertNotRefUnwindSafe<Marker> {
    fn check() {}
}

impl<T: ?Sized> AssertNotRefUnwindSafe<()> for T {}
impl<T: ?Sized + RefUnwindSafe> AssertNotRefUnwindSafe<u8> for T {}

macro_rules! assert_not_unwind_safe {
    ($($ty:ty),+ $(,)?) => {
        $(
            <$ty as AssertNotUnwindSafe<_>>::check();
        )+
    };
}

macro_rules! assert_not_ref_unwind_safe {
    ($($ty:ty),+ $(,)?) => {
        $(
            <$ty as AssertNotRefUnwindSafe<_>>::check();
        )+
    };
}

struct CellBackedRecord(Cell<u8>);

impl<'record> DecodeRecord<'record> for CellBackedRecord {
    fn get_field(&self, _index: usize) -> Option<&'record [u8]> {
        let _ = self.0.get();
        None
    }
}

#[test]
fn format_types_do_not_restrict_type_declarations() {
    fn holders<F>() {
        let _: Option<SliceReader<'_, F>> = None;
        let _: Option<IoReader<Empty, F>> = None;
        let _: Option<ByteReader<F>> = None;
        let _: Option<ReaderItems<'_, (), F>> = None;
        let _: Option<Line<'_, F>> = None;
        let _: Option<RecordWriter<'_, F>> = None;
        let _: Option<WriterChunks<'_, '_, F>> = None;
        let _: Option<PendingRecord<'_, '_, F>> = None;
        let _: Option<BytesWriter<'_, F>> = None;
        let _: Option<PendingBytesRecord<'_, '_, F>> = None;
        let _: Option<IoWriter<'_, Vec<u8>, F>> = None;
        let _: Option<PendingIoRecord<'_, '_, (), F>> = None;
        #[cfg(feature = "parallel")]
        let _: Option<ParallelParser<F>> = None;
    }

    holders::<()>();
    assert_send_sync::<RecordWriter<'_, Rc<()>>>();
    assert_static_format::<Csv>();
    <Dynamic as AssertNotStaticFormat<_>>::check();
}

#[test]
fn borrowed_record_keys_ignore_provenance_but_preserve_nulls() {
    let mut first = SliceReader::<Csv>::new(b"head\n\"a\",b\n", ParseOptions::new()).expect("first parser");
    let mut second = SliceReader::<Csv>::new(b"long,header\na,b\n", ParseOptions::new()).expect("second parser");
    let mut first_line = first.next_line().expect("parse").expect("record");
    let mut second_line = second.next_line().expect("parse").expect("record");
    let first_record = first_line.record().expect("fields");
    let second_record = second_line.record().expect("fields");
    assert_eq!(first_record, second_record);
    assert_ne!(first_record.byte_range(), second_record.byte_range());
    assert_eq!(hash_of(&first_record), hash_of(&second_record));

    let options = ParseOptions::new().headers(Headers::None);
    let mut null = SliceReader::with_options(b"\\N\n", FormatOptions::MYSQL, options.clone()).expect("NULL parser");
    let mut empty = SliceReader::with_options(b"\n", FormatOptions::MYSQL, options).expect("empty parser");
    let mut null_line = null.next_line().expect("parse").expect("record");
    let mut empty_line = empty.next_line().expect("parse").expect("record");
    assert_ne!(null_line.record().expect("NULL fields"), empty_line.record().expect("empty fields"));
}

#[test]
fn public_value_types_support_standard_traits_and_conversions() {
    fn default_key<T: Default + Eq + Hash>() {}

    default_key::<FieldCount>();
    default_key::<Escape>();
    default_key::<RecordEnding>();
    default_key::<Quoting>();
    assert_hash_key::<Record<'_>>();
    assert_hash_key::<CollectVisitor>();

    let mut visitor = CollectVisitor::new();
    visitor.visit_field(0, "name", b"value").expect("field");
    assert_eq!(visitor.clone(), visitor);
    assert_eq!(visitor.as_ref(), &[b"value".to_vec()]);
    assert_eq!(Vec::<Vec<u8>>::from(visitor), [b"value".to_vec()]);

    let memory = bytesbuf::mem::GlobalPool::new();
    let mut writer = BytesWriter::<Csv>::new(EmitOptions::new(), &memory).expect("writer");
    writer.push(["a,b"]).expect("record");
    assert_eq!(writer.finish_vec().expect("finish"), b"\"a,b\"\n");
    assert_eq!(FieldProjection::new([2, 0]).as_ref(), &[2, 0]);
}

#[test]
fn error_predicates_distinguish_categories() {
    let io: Error = std::io::Error::other("failure").into();
    assert!(io.is_io());
    assert!(!io.is_syntax());
    let config = SliceReader::with_options(b"", FormatOptions::CSV.delimiter(b'"'), ParseOptions::new()).unwrap_err();
    assert!(config.is_configuration());
    assert!(!config.is_io());
    let mut parser = SliceReader::<Csv>::new(b"a\"b\n", ParseOptions::new().headers(Headers::None)).unwrap();
    let mut line = parser.next_line().unwrap().unwrap();
    let syntax = line.record().unwrap_err();
    assert!(syntax.is_syntax());
    assert!(!syntax.is_configuration());
    let mut parser = SliceReader::<Csv>::new(b"\xff\n", ParseOptions::new().headers(Headers::None)).unwrap();
    let mut line = parser.next_line().unwrap().unwrap();
    let record = line.record().unwrap();
    let utf8 = record.get_str(0).unwrap_err();
    assert!(utf8.is_utf8());
    assert!(!utf8.is_syntax());
}

#[cfg(feature = "derive")]
#[test]
fn derived_encoding_accepts_a_dynamic_visitor() {
    use coseva::encoding::CsvEncode;

    #[derive(CsvEncode)]
    struct Row {
        name: &'static str,
        count: u64,
        optional: Option<u32>,
    }

    let mut collected = CollectVisitor::new();
    let visitor: &mut dyn EncodeVisitor = &mut collected;
    Row {
        name: "value",
        count: 42,
        optional: None,
    }
    .csv_encode(visitor)
    .expect("encode through a dynamic visitor");
    assert_eq!(collected.fields(), &[b"value".to_vec(), b"42".to_vec(), Vec::new()]);
}

#[test]
fn public_types_are_send_and_sync() {
    assert_send_sync::<ByteRecord>();
    assert_send_sync::<TextRecord>();
    assert_send_sync::<Record<'_>>();
    assert_send_sync::<Line<'_, Dynamic>>();
    assert_send_sync::<Line<'_, Csv>>();
    assert_send_sync::<RecordIter<'_>>();
    assert_send_sync::<ByteRecordIter<'_>>();
    assert_send_sync::<ByteRecordIntoIter>();
    assert_send_sync::<TextRecordIter<'_>>();
    assert_send_sync::<TextRecordIntoIter>();
    assert_send_sync::<ProjectedFields<'_, '_>>();
    assert_send_sync::<ProjectedTextFields<'_, '_>>();
    assert_send_sync::<ByteRecords<'_, SliceReader<'_, Csv>>>();
    assert_send_sync::<TextRecords<'_, SliceReader<'_, Csv>>>();
    assert_send_sync::<DecodedRecords<'_, SliceReader<'_, Csv>, String>>();
    #[cfg(feature = "serde")]
    assert_send_sync::<DeserializedRecords<'_, SliceReader<'_, Csv>, String>>();
    assert_send_sync::<Error>();
    assert_send_sync::<ErrorKind>();
    assert_send_sync::<Location>();
    assert_send_sync::<Column>();
    assert_send_sync::<MatchKind>();
    assert_send_sync::<Predicate>();
    assert_send_sync::<FieldProjection>();
    assert_send_sync::<CollectVisitor>();
    assert_send_sync::<ByteRecordRef<'_>>();
    assert_send_sync::<MappedRecord<'_, '_, ByteRecordRef<'_>>>();
    assert_send_sync::<MappedRecord<'_, '_, Record<'_>>>();
    <MappedRecord<'_, '_, CellBackedRecord> as AssertNotSend<_>>::check();
    <MappedRecord<'_, '_, CellBackedRecord> as AssertNotSync<_>>::check();
    assert_send_sync::<BlankRecords>();
    assert_send_sync::<EmitOptions>();
    assert_send_sync::<Escape>();
    assert_send_sync::<FieldCount>();
    assert_send_sync::<FormatOptions>();
    assert_send_sync::<Headers>();
    assert_send_sync::<InitialSpace>();
    assert_send_sync::<Limits>();
    assert_send_sync::<Nulls>();
    assert_send_sync::<ParseOptions>();
    assert_send_sync::<Quoting>();
    assert_send_sync::<ReadBom>();
    assert_send_sync::<RecordEnding>();
    assert_send_sync::<Recovery>();
    assert_send_sync::<Syntax>();
    assert_send_sync::<Whitespace>();
    assert_send_sync::<WriteBom>();
    assert_send_sync::<WriteHeaders>();
    assert_send_sync::<SliceReader<'_>>();
    assert_send_sync::<IoReader<Empty>>();
    assert_send_sync::<ByteReader>();
    assert_send_sync::<ReaderItems<'_, &[u8], Dynamic>>();
    assert_send_sync::<ReaderItems<'_, &[u8], Csv>>();
    assert_send_sync::<RecordWriter<'_>>();
    assert_send_sync::<WriterChunks<'_, '_, Dynamic>>();
    assert_send_sync::<WriterChunks<'_, '_, Csv>>();
    assert_send_sync::<PendingRecord<'_, '_, Dynamic>>();
    assert_send_sync::<PendingRecord<'_, '_, Csv>>();
    assert_send_sync::<BytesWriter<'_>>();
    assert_send_sync::<PendingBytesRecord<'_, '_, Dynamic>>();
    assert_send_sync::<PendingBytesRecord<'_, '_, Csv>>();
    assert_send_sync::<IoWriter<'_, Vec<u8>>>();
    assert_send_sync::<PendingIoRecord<'_, '_, Vec<u8>, Dynamic>>();
    assert_send_sync::<PendingIoRecord<'_, '_, Vec<u8>, Csv>>();
    #[cfg(feature = "index")]
    {
        assert_send_sync::<CsvIndex>();
        assert_send_sync::<BoundSource<'_, '_>>();
        assert_send_sync::<IndexOptions>();
        assert_send_sync::<CsvIndexReader<Cursor<Vec<u8>>>>();
        assert_send_sync::<BoundReader<'_, Cursor<Vec<u8>>, Cursor<Vec<u8>>>>();
    }
    #[cfg(feature = "parallel")]
    {
        assert_send_sync::<ParallelParser<Dynamic>>();
        assert_send_sync::<ParallelParser<Csv>>();
        assert_send_sync::<ParallelParser<Rc<()>>>();
        assert_send_sync::<ParallelParserBuilder<Dynamic>>();
        assert_send_sync::<ParallelParserBuilder<Csv>>();
        assert_send_sync::<ParallelParserBuilder<Rc<()>>>();
    }
}

#[test]
fn public_types_are_unpin() {
    assert_unpin::<ByteRecord>();
    assert_unpin::<TextRecord>();
    assert_unpin::<Record<'_>>();
    assert_unpin::<Line<'_, Dynamic>>();
    assert_unpin::<Line<'_, Csv>>();
    assert_unpin::<RecordIter<'_>>();
    assert_unpin::<ByteRecordIter<'_>>();
    assert_unpin::<ByteRecordIntoIter>();
    assert_unpin::<TextRecordIter<'_>>();
    assert_unpin::<TextRecordIntoIter>();
    assert_unpin::<ProjectedFields<'_, '_>>();
    assert_unpin::<ProjectedTextFields<'_, '_>>();
    assert_unpin::<ByteRecords<'_, SliceReader<'_, Csv>>>();
    assert_unpin::<TextRecords<'_, SliceReader<'_, Csv>>>();
    assert_unpin::<DecodedRecords<'_, SliceReader<'_, Csv>, String>>();
    #[cfg(feature = "serde")]
    assert_unpin::<DeserializedRecords<'_, SliceReader<'_, Csv>, String>>();
    assert_unpin::<Error>();
    assert_unpin::<ErrorKind>();
    assert_unpin::<Location>();
    assert_unpin::<Column>();
    assert_unpin::<MatchKind>();
    assert_unpin::<Predicate>();
    assert_unpin::<FieldProjection>();
    assert_unpin::<CollectVisitor>();
    assert_unpin::<ByteRecordRef<'_>>();
    assert_unpin::<MappedRecord<'_, '_, ByteRecordRef<'_>>>();
    assert_unpin::<BlankRecords>();
    assert_unpin::<EmitOptions>();
    assert_unpin::<Escape>();
    assert_unpin::<FieldCount>();
    assert_unpin::<FormatOptions>();
    assert_unpin::<Headers>();
    assert_unpin::<InitialSpace>();
    assert_unpin::<Limits>();
    assert_unpin::<Nulls>();
    assert_unpin::<ParseOptions>();
    assert_unpin::<Quoting>();
    assert_unpin::<ReadBom>();
    assert_unpin::<RecordEnding>();
    assert_unpin::<Recovery>();
    assert_unpin::<Syntax>();
    assert_unpin::<Whitespace>();
    assert_unpin::<WriteBom>();
    assert_unpin::<WriteHeaders>();
    assert_unpin::<SliceReader<'_>>();
    assert_unpin::<IoReader<Empty>>();
    assert_unpin::<ByteReader>();
    assert_unpin::<ReaderItems<'_, &[u8], Dynamic>>();
    assert_unpin::<ReaderItems<'_, &[u8], Csv>>();
    assert_unpin::<RecordWriter<'_>>();
    assert_unpin::<WriterChunks<'_, '_, Dynamic>>();
    assert_unpin::<WriterChunks<'_, '_, Csv>>();
    assert_unpin::<PendingRecord<'_, '_, Dynamic>>();
    assert_unpin::<PendingRecord<'_, '_, Csv>>();
    assert_unpin::<BytesWriter<'_>>();
    assert_unpin::<PendingBytesRecord<'_, '_, Dynamic>>();
    assert_unpin::<PendingBytesRecord<'_, '_, Csv>>();
    assert_unpin::<IoWriter<'_, Vec<u8>>>();
    assert_unpin::<PendingIoRecord<'_, '_, Vec<u8>, Dynamic>>();
    assert_unpin::<PendingIoRecord<'_, '_, Vec<u8>, Csv>>();
    #[cfg(feature = "index")]
    {
        assert_unpin::<CsvIndex>();
        assert_unpin::<BoundSource<'_, '_>>();
        assert_unpin::<IndexOptions>();
        assert_unpin::<CsvIndexReader<Cursor<Vec<u8>>>>();
        assert_unpin::<BoundReader<'_, Cursor<Vec<u8>>, Cursor<Vec<u8>>>>();
    }
    #[cfg(feature = "parallel")]
    {
        assert_unpin::<ParallelParser<Dynamic>>();
        assert_unpin::<ParallelParser<Csv>>();
        assert_unpin::<ParallelParser<Rc<()>>>();
        assert_unpin::<ParallelParserBuilder<Dynamic>>();
        assert_unpin::<ParallelParserBuilder<Csv>>();
        assert_unpin::<ParallelParserBuilder<Rc<()>>>();
    }
}

#[test]
fn public_types_preserve_unwind_safety_contracts() {
    fn check<'a, 'm: 'a>() {
        assert_unwind_safe::<ByteRecord>();
        assert_unwind_safe::<TextRecord>();
        assert_unwind_safe::<Record<'a>>();
        assert_unwind_safe::<ErrorKind>();
        assert_unwind_safe::<Location>();
        assert_unwind_safe::<Column>();
        assert_unwind_safe::<MatchKind>();
        assert_unwind_safe::<Predicate>();
        assert_unwind_safe::<FieldProjection>();
        assert_unwind_safe::<CollectVisitor>();
        assert_unwind_safe::<ByteRecordRef<'a>>();
        assert_unwind_safe::<MappedRecord<'a, 'm, ByteRecordRef<'a>>>();
        assert_unwind_safe::<BlankRecords>();
        assert_unwind_safe::<EmitOptions>();
        assert_unwind_safe::<Escape>();
        assert_unwind_safe::<FieldCount>();
        assert_unwind_safe::<FormatOptions>();
        assert_unwind_safe::<Headers>();
        assert_unwind_safe::<InitialSpace>();
        assert_unwind_safe::<Limits>();
        assert_unwind_safe::<Nulls>();
        assert_unwind_safe::<ParseOptions>();
        assert_unwind_safe::<Quoting>();
        assert_unwind_safe::<ReadBom>();
        assert_unwind_safe::<RecordEnding>();
        assert_unwind_safe::<Recovery>();
        assert_unwind_safe::<Syntax>();
        assert_unwind_safe::<Whitespace>();
        assert_unwind_safe::<WriteBom>();
        assert_unwind_safe::<WriteHeaders>();
        assert_unwind_safe::<RecordIter<'a>>();
        assert_unwind_safe::<ByteRecordIter<'a>>();
        assert_unwind_safe::<ByteRecordIntoIter>();
        assert_unwind_safe::<TextRecordIter<'a>>();
        assert_unwind_safe::<TextRecordIntoIter>();
        assert_unwind_safe::<ProjectedFields<'a, 'm>>();
        assert_unwind_safe::<ProjectedTextFields<'a, 'm>>();
        #[cfg(feature = "index")]
        {
            assert_unwind_safe::<CsvIndex>();
            assert_unwind_safe::<BoundSource<'a, 'm>>();
            assert_unwind_safe::<IndexOptions>();
            assert_unwind_safe::<CsvIndexReader<Cursor<Vec<u8>>>>();
        }
        #[cfg(feature = "parallel")]
        {
            assert_unwind_safe::<ParallelParser<Dynamic>>();
            assert_unwind_safe::<ParallelParser<Csv>>();
            assert_unwind_safe::<ParallelParserBuilder<Dynamic>>();
            assert_unwind_safe::<ParallelParserBuilder<Csv>>();
        }

        // `Error` carries an `Arc<dyn Error + Send + Sync>` source (and readers
        // store a cached `Option<Error>` for error poisoning), so they are
        // intentionally neither `UnwindSafe` nor `RefUnwindSafe`.
        assert_not_unwind_safe!(Error, SliceReader<'a>, IoReader<Empty>, ByteReader);
        assert_not_ref_unwind_safe!(Error, SliceReader<'a>, IoReader<Empty>, ByteReader);
        #[cfg(feature = "index")]
        {
            assert_not_unwind_safe!(BoundReader<'a, Cursor<Vec<u8>>, Cursor<Vec<u8>>>);
            assert_not_ref_unwind_safe!(BoundReader<'a, Cursor<Vec<u8>>, Cursor<Vec<u8>>>);
        }

        assert_not_unwind_safe!(
            Line<'a, Dynamic>,
            Line<'a, Csv>,
            ReaderItems<'a, &'a [u8], Dynamic>,
            ReaderItems<'a, &'a [u8], Csv>,
            RecordWriter<'m, Dynamic>,
            RecordWriter<'m, Csv>,
            WriterChunks<'a, 'm, Dynamic>,
            WriterChunks<'a, 'm, Csv>,
            PendingRecord<'a, 'm, Dynamic>,
            PendingRecord<'a, 'm, Csv>,
            BytesWriter<'m, Dynamic>,
            BytesWriter<'m, Csv>,
            PendingBytesRecord<'a, 'm, Dynamic>,
            PendingBytesRecord<'a, 'm, Csv>,
            IoWriter<'m, Vec<u8>, Dynamic>,
            IoWriter<'m, Vec<u8>, Csv>,
            PendingIoRecord<'a, 'm, Vec<u8>, Dynamic>,
            PendingIoRecord<'a, 'm, Vec<u8>, Csv>,
            ByteRecords<'a, SliceReader<'a, Csv>>,
            TextRecords<'a, SliceReader<'a, Csv>>,
            DecodedRecords<'a, SliceReader<'a, Csv>, String>,
        );
        #[cfg(feature = "serde")]
        assert_not_unwind_safe!(DeserializedRecords<'a, SliceReader<'a, Csv>, String>);
    }

    check();
}

#[test]
fn options_compare_by_value() {
    assert_eq!(ParseOptions::new(), ParseOptions::default());
    assert_ne!(ParseOptions::new(), ParseOptions::new().buffer_capacity(1024));

    assert_eq!(EmitOptions::new(), EmitOptions::default());
    assert_ne!(
        EmitOptions::new(),
        EmitOptions::new().output_chunk_size(NonZeroUsize::new(1024).expect("nonzero"))
    );
}

#[test]
fn record_equality_ignores_parser_provenance() {
    let mut parser = SliceReader::<Csv>::new(b"a,b\n1,2\n3,4\n", ParseOptions::new()).expect("parser");
    let mut parsed = ByteRecord::new();

    let mut line = parser.next_line().expect("parses").expect("record");
    line.read_byte_record_into(&mut parsed).expect("reads");

    let literal = ByteRecord::from(vec![b"1".to_vec(), b"2".to_vec()]);

    assert_eq!(parsed, literal, "identical fields compare equal");
    assert_ne!(
        parsed.byte_range(),
        literal.byte_range(),
        "the records really do carry different provenance"
    );

    assert_eq!(hash_of(&parsed), hash_of(&literal));
}

#[test]
fn records_collect_and_extend() {
    let mut bytes: ByteRecord = [b"a".as_slice(), b"bb".as_slice()].into_iter().collect();
    bytes.extend([b"ccc".as_slice()]);
    assert_eq!(bytes.len(), 3);
    assert_eq!(bytes.get(2), Some(&b"ccc"[..]));

    let mut text: TextRecord = ["a", "bb"].into_iter().collect();
    text.extend(["ccc"]);
    assert_eq!(text.len(), 3);
    assert_eq!(text.get(2), Some("ccc"));

    assert_eq!(ByteRecord::from(&text), bytes);
}

#[test]
fn location_displays_position() {
    let location = Location {
        byte: 7,
        line: 2,
        record: 1,
        field: 0,
    };

    assert_eq!(location.to_string(), "byte 7, line 2, record 1, field 0");
    assert_eq!(Location::UNKNOWN.to_string(), "unknown location");
}

#[test]
fn unterminated_record_errors_display_append_context() {
    assert_eq!(
        ErrorKind::UnterminatedRecord.to_string(),
        "cannot append: file does not end between two records"
    );
}

#[test]
fn every_record_type_iterates_the_same_way() {
    let mut parser = SliceReader::<Csv>::new(b"a,b\n1,2\n", ParseOptions::new()).expect("parser");
    let mut line = parser.next_line().expect("parses").expect("record");
    let record = line.record().expect("decodes");

    let expected = [&b"1"[..], &b"2"[..]];
    assert_eq!(record.iter().collect::<Vec<_>>(), expected);
    assert_eq!((&record).into_iter().collect::<Vec<_>>(), expected);

    let bytes = ByteRecord::from(vec![b"1".to_vec(), b"2".to_vec()]);
    assert_eq!(bytes.iter().collect::<Vec<_>>(), expected);
    assert_eq!((&bytes).into_iter().collect::<Vec<_>>(), expected);

    let text = TextRecord::try_from(&bytes).expect("utf-8");
    assert_eq!(text.iter().collect::<Vec<_>>(), ["1", "2"]);
    assert_eq!((&text).into_iter().collect::<Vec<_>>(), ["1", "2"]);
}

#[test]
fn debug_formatting_omits_raw_payloads_for_visitors_headers_and_iterators() {
    struct DummyDecode;
    impl<'record> coseva::encoding::CsvDecode<'record> for DummyDecode {
        fn field_names() -> &'static [&'static str] {
            &["h"]
        }

        fn csv_decode<R>(_record: &R) -> Result<Self, Error>
        where
            R: coseva::encoding::DecodeRecord<'record> + ?Sized,
        {
            Ok(Self)
        }
    }

    // CON6: CollectVisitor
    let mut visitor = CollectVisitor::new();
    visitor.visit_field(0, "secret", b"SECRET_VISITOR_XYZ").expect("visit");
    let visitor_dbg = format!("{visitor:?}");
    assert!(visitor_dbg.contains("CollectVisitor"), "{visitor_dbg}");
    assert!(visitor_dbg.contains("len: 1"), "{visitor_dbg}");
    assert!(!visitor_dbg.contains("SECRET_VISITOR_XYZ"), "{visitor_dbg}");
    assert!(!visitor_dbg.contains("83, 69, 67"), "{visitor_dbg}");

    // CON7: Headers
    assert_eq!(format!("{:?}", Headers::None), "None");
    assert_eq!(format!("{:?}", Headers::FirstRecord), "FirstRecord");
    let provided = Headers::Provided(ByteRecord::from_iter(["SECRET_HEADER_XYZ", "col2"]));
    let provided_dbg = format!("{provided:?}");
    assert!(provided_dbg.contains("Provided"), "{provided_dbg}");
    assert!(provided_dbg.contains("len: 2"), "{provided_dbg}");
    assert!(!provided_dbg.contains("SECRET_HEADER_XYZ"), "{provided_dbg}");

    // CON12: record iterators
    let mut reader = SliceReader::<Csv>::new(b"h\nSECRET_ITER_XYZ\n", ParseOptions::new()).expect("reader");
    let byte_iter_dbg = format!("{:?}", reader.byte_records());
    assert!(byte_iter_dbg.contains("ByteRecords"), "{byte_iter_dbg}");
    assert!(!byte_iter_dbg.contains("SECRET_ITER_XYZ"), "{byte_iter_dbg}");
    let text_iter_dbg = format!("{:?}", reader.text_records());
    assert!(text_iter_dbg.contains("TextRecords"), "{text_iter_dbg}");
    assert!(!text_iter_dbg.contains("SECRET_ITER_XYZ"), "{text_iter_dbg}");
    let decoded_iter_dbg = format!("{:?}", reader.decoded_records::<DummyDecode>());
    assert!(decoded_iter_dbg.contains("DecodedRecords"), "{decoded_iter_dbg}");
    assert!(!decoded_iter_dbg.contains("SECRET_ITER_XYZ"), "{decoded_iter_dbg}");
    #[cfg(feature = "serde")]
    {
        let serde_iter_dbg = format!("{:?}", reader.deserialized_records::<Vec<String>>());
        assert!(serde_iter_dbg.contains("DeserializedRecords"), "{serde_iter_dbg}");
        assert!(!serde_iter_dbg.contains("SECRET_ITER_XYZ"), "{serde_iter_dbg}");
    }
}

#[test]
fn debug_formatting_omits_raw_payloads_for_streams_and_indexes() {
    use bytesbuf::mem::GlobalPool;

    // CON14: IoReader, BytesWriter, IoWriter
    let mut io_reader =
        IoReader::<_, Csv>::new(Cursor::new(b"h\nSECRET_IO_READER_XYZ\n".as_slice()), ParseOptions::new()).expect("io_reader");
    let _ = io_reader.next_line().expect("line");
    let io_reader_dbg = format!("{io_reader:?}");
    assert!(io_reader_dbg.contains("IoReader"), "{io_reader_dbg}");
    assert!(!io_reader_dbg.contains("SECRET_IO_READER_XYZ"), "{io_reader_dbg}");
    assert!(!io_reader_dbg.contains("83, 69, 67"), "{io_reader_dbg}");

    let pool = GlobalPool::new();
    let mut bytes_writer = BytesWriter::<Csv>::new(EmitOptions::new(), &pool).expect("bytes_writer");
    bytes_writer.push(["SECRET_BYTES_WRITER_XYZ"]).expect("push");
    let bytes_writer_dbg = format!("{bytes_writer:?}");
    assert!(bytes_writer_dbg.contains("BytesWriter"), "{bytes_writer_dbg}");
    assert!(!bytes_writer_dbg.contains("SECRET_BYTES_WRITER_XYZ"), "{bytes_writer_dbg}");
    assert!(!bytes_writer_dbg.contains("83, 69, 67"), "{bytes_writer_dbg}");

    let mut io_writer = IoWriter::<_, Csv>::new(Vec::new(), EmitOptions::new(), &pool).expect("io_writer");
    io_writer.push(["SECRET_IO_WRITER_XYZ"]).expect("push");
    let io_writer_dbg = format!("{io_writer:?}");
    assert!(io_writer_dbg.contains("IoWriter"), "{io_writer_dbg}");
    assert!(!io_writer_dbg.contains("SECRET_IO_WRITER_XYZ"), "{io_writer_dbg}");
    assert!(!io_writer_dbg.contains("83, 69, 67"), "{io_writer_dbg}");

    // CON15: ByteReader and ReaderItems
    let mut byte_reader = ByteReader::<Csv>::new(ParseOptions::new()).expect("byte_reader");
    {
        let mut items = byte_reader.push(b"h\nSECRET_BYTE_READER_XYZ").expect("push");
        let items_dbg = format!("{items:?}");
        assert!(items_dbg.contains("ReaderItems"), "{items_dbg}");
        assert!(!items_dbg.contains("SECRET_BYTE_READER_XYZ"), "{items_dbg}");
        assert!(!items_dbg.contains("83, 69, 67"), "{items_dbg}");
        while items.next_line().expect("line").is_some() {}
    }
    let byte_reader_dbg = format!("{byte_reader:?}");
    assert!(byte_reader_dbg.contains("ByteReader"), "{byte_reader_dbg}");
    assert!(!byte_reader_dbg.contains("SECRET_BYTE_READER_XYZ"), "{byte_reader_dbg}");
    assert!(!byte_reader_dbg.contains("83, 69, 67"), "{byte_reader_dbg}");

    // CON16: RecordWriter and WriterChunks
    let mut record_writer = RecordWriter::<Csv>::new(EmitOptions::new(), &pool).expect("record_writer");
    {
        let mut chunks = record_writer.push(["SECRET_RECORD_WRITER_XYZ"]).expect("push");
        let chunks_dbg = format!("{chunks:?}");
        assert!(chunks_dbg.contains("WriterChunks"), "{chunks_dbg}");
        assert!(!chunks_dbg.contains("SECRET_RECORD_WRITER_XYZ"), "{chunks_dbg}");
        assert!(!chunks_dbg.contains("83, 69, 67"), "{chunks_dbg}");
        for _chunk in &mut chunks {}
    }
    let record_writer_dbg = format!("{record_writer:?}");
    assert!(record_writer_dbg.contains("RecordWriter"), "{record_writer_dbg}");
    assert!(!record_writer_dbg.contains("SECRET_RECORD_WRITER_XYZ"), "{record_writer_dbg}");
    assert!(!record_writer_dbg.contains("83, 69, 67"), "{record_writer_dbg}");

    // CON8 & CON9: CsvIndex, BoundSource, CsvIndexReader (with populated CachedBlock)
    #[cfg(feature = "index")]
    {
        let csv = b"h\nSECRET_INDEX_PAYLOAD_XYZ\n";
        let index = CsvIndex::build(csv.as_slice(), IndexOptions::default()).expect("index");
        let index_dbg = format!("{index:?}");
        assert!(index_dbg.contains("CsvIndex"), "{index_dbg}");
        assert!(!index_dbg.contains("SECRET_INDEX_PAYLOAD_XYZ"), "{index_dbg}");

        let bound = index.bind(csv.as_slice()).expect("bound");
        let bound_dbg = format!("{bound:?}");
        assert!(bound_dbg.contains("BoundSource"), "{bound_dbg}");
        assert!(!bound_dbg.contains("SECRET_INDEX_PAYLOAD_XYZ"), "{bound_dbg}");
        assert!(!bound_dbg.contains("83, 69, 67"), "{bound_dbg}");

        let mut saved = Vec::new();
        index.save_to(&mut saved).expect("save");
        let mut reader = CsvIndexReader::new(Cursor::new(saved)).expect("open");
        let mut bound_reader = reader.bind_reader(Cursor::new(csv.as_slice())).expect("bind");
        let _ = bound_reader.parser_at(0).expect("parser");
        let bound_reader_dbg = format!("{bound_reader:?}");
        assert!(bound_reader_dbg.contains("BoundReader"), "{bound_reader_dbg}");
        assert!(bound_reader_dbg.contains("CachedBlock"), "{bound_reader_dbg}");
        assert!(bound_reader_dbg.contains("entries_capacity"), "{bound_reader_dbg}");
    }
}

fn alternate_ends<I>(mut fields: I, expected: &[I::Item])
where
    I: DoubleEndedIterator + ExactSizeIterator,
    I::Item: PartialEq + core::fmt::Debug,
{
    let (mut front, mut back) = (0, expected.len());
    while front < back {
        assert_eq!(fields.len(), back - front);
        if (back - front) % 2 == 0 {
            back -= 1;
            assert_eq!(fields.next_back().as_ref(), Some(&expected[back]));
        } else {
            assert_eq!(fields.next().as_ref(), Some(&expected[front]));
            front += 1;
        }
    }
    assert_eq!(fields.len(), 0);
    assert_eq!(fields.next_back(), None);
    assert_eq!(fields.next(), None);
}

#[test]
fn every_record_iterator_walks_from_both_ends() {
    let input = b"a,b,c,d,e\n1,\"q\"\"x\",,\"\",5\n";
    let mut parser = SliceReader::<Csv>::new(input, ParseOptions::new()).expect("parser");
    let mut line = parser.next_line().expect("parses").expect("record");
    let record = line.record().expect("decodes");
    let expected: [&[u8]; 5] = [b"1", b"q\"x", b"", b"", b"5"];
    let reversed: Vec<&[u8]> = expected.iter().rev().copied().collect();

    alternate_ends(record.iter(), &expected);
    assert_eq!(record.iter().rev().collect::<Vec<_>>(), reversed);

    let bytes = ByteRecord::from(&record);
    alternate_ends(bytes.iter(), &expected);
    assert_eq!(bytes.iter().rev().collect::<Vec<_>>(), reversed);
    let owned: Vec<Vec<u8>> = expected.iter().map(|field| field.to_vec()).collect();
    alternate_ends(bytes.clone().into_iter(), &owned);
    assert_eq!(
        bytes.clone().into_iter().rev().collect::<Vec<_>>(),
        owned.iter().rev().cloned().collect::<Vec<_>>()
    );

    let text = TextRecord::try_from(&bytes).expect("utf-8");
    let strings = ["1", "q\"x", "", "", "5"];
    alternate_ends(text.iter(), &strings);
    assert_eq!(text.iter().rev().collect::<Vec<_>>(), ["5", "", "", "q\"x", "1"]);
    let owned: Vec<String> = strings.iter().map(|&field| field.to_owned()).collect();
    alternate_ends(text.clone().into_iter(), &owned);
    assert_eq!(text.clone().into_iter().rev().collect::<Vec<_>>(), ["5", "", "", "q\"x", "1"]);

    let mut fields = bytes.into_iter();
    assert_eq!(fields.nth(1), Some(b"q\"x".to_vec()));
    assert_eq!(fields.next_back(), Some(b"5".to_vec()));
    assert_eq!(fields.len(), 2);
    assert_eq!(fields.nth(2), None);
    assert_eq!(fields.next_back(), None);
    let mut fields = text.into_iter();
    assert_eq!(fields.next_back(), Some("5".to_owned()));
    assert_eq!(fields.last(), Some(String::new()));
}

#[derive(Debug, Eq, PartialEq)]
enum Visit {
    Field(usize, &'static str, Vec<u8>),
    Null(usize, &'static str),
}

#[derive(Default)]
struct InspectVisitor {
    visits: Vec<Visit>,
}

impl EncodeVisitor for InspectVisitor {
    fn visit_field(&mut self, index: usize, name: &'static str, bytes: &[u8]) -> Result<(), Error> {
        self.visits.push(Visit::Field(index, name, bytes.to_vec()));
        Ok(())
    }

    fn visit_null(&mut self, index: usize, name: &'static str) -> Result<(), Error> {
        self.visits.push(Visit::Null(index, name));
        Ok(())
    }
}

#[test]
fn every_direct_encoding_forwards_the_exact_field_identity() {
    let mut visitor = InspectVisitor::default();
    <[u8] as EncodeField>::encode_to(b"slice", 10, "slice", &mut visitor).expect("slice encodes");
    <&[u8] as EncodeField>::encode_to(&b"ref".as_slice(), 11, "ref", &mut visitor).expect("slice reference encodes");
    Vec::<u8>::from(b"vec".as_slice())
        .encode_to(12, "vec", &mut visitor)
        .expect("vector encodes");
    <str as EncodeField>::encode_to("str", 13, "str", &mut visitor).expect("str encodes");
    <&str as EncodeField>::encode_to(&"borrowed", 14, "borrowed", &mut visitor).expect("str reference encodes");
    String::from("owned").encode_to(15, "owned", &mut visitor).expect("string encodes");
    true.encode_to(16, "bool", &mut visitor).expect("boolean encodes");
    Some(false).encode_to(17, "some", &mut visitor).expect("present option encodes");
    Option::<bool>::None
        .encode_to(18, "none", &mut visitor)
        .expect("absent option encodes");
    #[cfg(feature = "compact_str")]
    CompactString::from("compact")
        .encode_to(19, "compact", &mut visitor)
        .expect("compact string encodes");

    let expected = vec![
        Visit::Field(10, "slice", b"slice".to_vec()),
        Visit::Field(11, "ref", b"ref".to_vec()),
        Visit::Field(12, "vec", b"vec".to_vec()),
        Visit::Field(13, "str", b"str".to_vec()),
        Visit::Field(14, "borrowed", b"borrowed".to_vec()),
        Visit::Field(15, "owned", b"owned".to_vec()),
        Visit::Field(16, "bool", b"true".to_vec()),
        Visit::Field(17, "some", b"false".to_vec()),
        Visit::Null(18, "none"),
        #[cfg(feature = "compact_str")]
        Visit::Field(19, "compact", b"compact".to_vec()),
    ];
    assert_eq!(visitor.visits, expected);
}

#[derive(Default)]
struct DefaultNullVisitor {
    visit: Option<(usize, &'static str, Vec<u8>)>,
}

impl EncodeVisitor for DefaultNullVisitor {
    fn visit_field(&mut self, index: usize, name: &'static str, bytes: &[u8]) -> Result<(), Error> {
        self.visit = Some((index, name, bytes.to_vec()));
        Ok(())
    }
}

#[test]
fn default_null_forwarding_preserves_identity_and_uses_empty_bytes() {
    let mut visitor = DefaultNullVisitor::default();
    visitor.visit_null(7, "missing").expect("accepted");
    assert_eq!(visitor.visit, Some((7, "missing", Vec::new())));
}

#[test]
fn collect_visitor_new_is_empty() {
    const EMPTY: CollectVisitor = CollectVisitor::new();
    let visitor = EMPTY;
    assert!(visitor.is_empty());
    assert_eq!(visitor.len(), 0);
}

#[derive(Default)]
struct RecordingHasher(Vec<Vec<u8>>);

impl Hasher for RecordingHasher {
    fn finish(&self) -> u64 {
        0
    }

    fn write(&mut self, bytes: &[u8]) {
        self.0.push(bytes.to_vec());
    }
}

fn hash_of<T: Hash>(value: &T) -> Vec<Vec<u8>> {
    let mut hasher = RecordingHasher::default();
    value.hash(&mut hasher);
    hasher.0
}

#[test]
fn value_types_with_equality_can_be_hash_keys() {
    assert_hash_key::<ErrorKind>();
    assert_hash_key::<Column>();
    assert_hash_key::<MatchKind>();
    assert_hash_key::<Predicate>();
    assert_hash_key::<FieldProjection>();
    assert_hash_key::<BlankRecords>();
    assert_hash_key::<EmitOptions>();
    assert_hash_key::<Escape>();
    assert_hash_key::<FieldCount>();
    assert_hash_key::<FormatOptions>();
    assert_hash_key::<Headers>();
    assert_hash_key::<InitialSpace>();
    assert_hash_key::<Limits>();
    assert_hash_key::<Nulls>();
    assert_hash_key::<ParseOptions>();
    assert_hash_key::<Quoting>();
    assert_hash_key::<ReadBom>();
    assert_hash_key::<RecordEnding>();
    assert_hash_key::<Recovery>();
    assert_hash_key::<Syntax>();
    assert_hash_key::<Whitespace>();
    assert_hash_key::<WriteBom>();
    assert_hash_key::<WriteHeaders>();
    #[cfg(feature = "index")]
    assert_hash_key::<IndexOptions>();
}

#[test]
fn error_kinds_hash_what_they_compare() {
    let utf8 = |bytes: &[u8]| ErrorKind::InvalidUtf8(std::str::from_utf8(bytes).expect_err("invalid UTF-8"));
    assert_eq!(utf8(b"a\xff"), utf8(b"b\xff"));
    assert_eq!(hash_of(&utf8(b"a\xff")), hash_of(&utf8(b"b\xff")));
    assert_ne!(hash_of(&utf8(b"a\xff")), hash_of(&utf8(b"\xff")));
    assert_ne!(hash_of(&utf8(b"\xff")), hash_of(&utf8(b"\xe2\x82")));

    let mismatch = |expected, actual| ErrorKind::FieldCountMismatch { expected, actual };
    assert_eq!(hash_of(&mismatch(1, 2)), hash_of(&mismatch(1, 2)));
    assert_ne!(hash_of(&mismatch(1, 2)), hash_of(&mismatch(2, 1)));
    assert_ne!(
        hash_of(&ErrorKind::InvalidEscape(b'x')),
        hash_of(&ErrorKind::InvalidRecordEnding(b'x'))
    );
    for (left, right) in [
        (
            ErrorKind::Io(std::io::ErrorKind::BrokenPipe),
            ErrorKind::Io(std::io::ErrorKind::PermissionDenied),
        ),
        (ErrorKind::UnexpectedByteAfterQuote(b'x'), ErrorKind::UnexpectedByteAfterQuote(b'y')),
        (ErrorKind::RecordTooLarge { limit: 1 }, ErrorKind::RecordTooLarge { limit: 2 }),
        (ErrorKind::FieldTooLarge { limit: 1 }, ErrorKind::FieldTooLarge { limit: 2 }),
        (ErrorKind::TooManyFields { limit: 1 }, ErrorKind::TooManyFields { limit: 2 }),
        (ErrorKind::RecordOutOfRange { record: 1 }, ErrorKind::RecordOutOfRange { record: 2 }),
        (ErrorKind::Decode, ErrorKind::Encode),
    ] {
        assert_ne!(left, right);
        assert_eq!(hash_of(&left), hash_of(&left));
        assert_ne!(hash_of(&left), hash_of(&right));
    }
}
