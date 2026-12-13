// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Behavioral coverage for the alloc-only crate surface.

#![cfg(not(feature = "std"))]

use core::panic::{RefUnwindSafe, UnwindSafe};

use bytesbuf::mem::testing::TransparentMemory;
#[cfg(feature = "compact_str")]
use compact_str::CompactString;
use coseva::config::{
    BlankRecords, EmitOptions, Escape, FieldCount, FormatOptions, Headers, InitialSpace, Limits, Nulls, ParseOptions, Quoting, ReadBom,
    RecordEnding, Recovery, Syntax, Whitespace, WriteBom, WriteHeaders,
};
use coseva::encoding::{ByteRecordRef, CollectVisitor, MappedRecord};
#[cfg(feature = "compact_str")]
use coseva::encoding::{DecodeField, EncodeField};
use coseva::format::{Csv, Dynamic};
use coseva::iter::{
    ByteRecordIntoIter, ByteRecordIter, ByteRecords, DecodedRecords, ProjectedFields, ProjectedTextFields, RecordIter, TextRecordIntoIter,
    TextRecordIter, TextRecords,
};
use coseva::stream::adapters::{BytesWriter, PendingBytesRecord, SliceReader};
use coseva::stream::{ByteReader, PendingRecord, ReaderItems, RecordWriter, WriterChunks};
use coseva::{ByteRecord, Column, Error, ErrorKind, FieldProjection, Line, Location, MatchKind, Predicate, Record, TextRecord};

const OUTLIER_BYTES: usize = 512 * 1024;

const fn assert_send_sync_unpin<T: Send + Sync + Unpin>() {}
const fn assert_unwind_safe<T: UnwindSafe + RefUnwindSafe>() {}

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

#[test]
fn alloc_only_public_types_preserve_auto_traits() {
    assert_send_sync_unpin::<ByteRecord>();
    assert_send_sync_unpin::<TextRecord>();
    assert_send_sync_unpin::<Record<'_>>();
    assert_send_sync_unpin::<Line<'_, Dynamic>>();
    assert_send_sync_unpin::<Line<'_, Csv>>();
    assert_send_sync_unpin::<RecordIter<'_>>();
    assert_send_sync_unpin::<ByteRecordIter<'_>>();
    assert_send_sync_unpin::<ByteRecordIntoIter>();
    assert_send_sync_unpin::<TextRecordIter<'_>>();
    assert_send_sync_unpin::<TextRecordIntoIter>();
    assert_send_sync_unpin::<ProjectedFields<'_, '_>>();
    assert_send_sync_unpin::<ProjectedTextFields<'_, '_>>();
    assert_send_sync_unpin::<ByteRecords<'_, SliceReader<'_, Csv>>>();
    assert_send_sync_unpin::<TextRecords<'_, SliceReader<'_, Csv>>>();
    assert_send_sync_unpin::<DecodedRecords<'_, SliceReader<'_, Csv>, String>>();
    assert_send_sync_unpin::<Error>();
    assert_send_sync_unpin::<ErrorKind>();
    assert_send_sync_unpin::<Location>();
    assert_send_sync_unpin::<Column>();
    assert_send_sync_unpin::<MatchKind>();
    assert_send_sync_unpin::<Predicate>();
    assert_send_sync_unpin::<FieldProjection>();
    assert_send_sync_unpin::<CollectVisitor>();
    assert_send_sync_unpin::<ByteRecordRef<'_>>();
    assert_send_sync_unpin::<MappedRecord<'_, '_, ByteRecordRef<'_>>>();
    assert_send_sync_unpin::<BlankRecords>();
    assert_send_sync_unpin::<EmitOptions>();
    assert_send_sync_unpin::<Escape>();
    assert_send_sync_unpin::<FieldCount>();
    assert_send_sync_unpin::<FormatOptions>();
    assert_send_sync_unpin::<Headers>();
    assert_send_sync_unpin::<InitialSpace>();
    assert_send_sync_unpin::<Limits>();
    assert_send_sync_unpin::<Nulls>();
    assert_send_sync_unpin::<ParseOptions>();
    assert_send_sync_unpin::<Quoting>();
    assert_send_sync_unpin::<ReadBom>();
    assert_send_sync_unpin::<RecordEnding>();
    assert_send_sync_unpin::<Recovery>();
    assert_send_sync_unpin::<Syntax>();
    assert_send_sync_unpin::<Whitespace>();
    assert_send_sync_unpin::<WriteBom>();
    assert_send_sync_unpin::<WriteHeaders>();
    assert_send_sync_unpin::<SliceReader<'_>>();
    assert_send_sync_unpin::<ByteReader>();
    assert_send_sync_unpin::<ReaderItems<'_, &[u8], Dynamic>>();
    assert_send_sync_unpin::<RecordWriter<'_>>();
    assert_send_sync_unpin::<WriterChunks<'_, '_, Dynamic>>();
    assert_send_sync_unpin::<PendingRecord<'_, '_, Dynamic>>();
    assert_send_sync_unpin::<BytesWriter<'_>>();
    assert_send_sync_unpin::<PendingBytesRecord<'_, '_, Dynamic>>();
}

#[test]
fn alloc_only_public_types_preserve_unwind_safety_contracts() {
    assert_unwind_safe::<ByteRecord>();
    assert_unwind_safe::<TextRecord>();
    assert_unwind_safe::<Record<'_>>();
    assert_unwind_safe::<ErrorKind>();
    assert_unwind_safe::<Location>();
    assert_unwind_safe::<Column>();
    assert_unwind_safe::<MatchKind>();
    assert_unwind_safe::<Predicate>();
    assert_unwind_safe::<FieldProjection>();
    assert_unwind_safe::<CollectVisitor>();
    assert_unwind_safe::<ByteRecordRef<'_>>();
    assert_unwind_safe::<MappedRecord<'_, '_, ByteRecordRef<'_>>>();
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
    assert_unwind_safe::<RecordIter<'_>>();
    assert_unwind_safe::<ByteRecordIter<'_>>();
    assert_unwind_safe::<ByteRecordIntoIter>();
    assert_unwind_safe::<TextRecordIter<'_>>();
    assert_unwind_safe::<TextRecordIntoIter>();
    assert_unwind_safe::<ProjectedFields<'_, '_>>();
    assert_unwind_safe::<ProjectedTextFields<'_, '_>>();
    <Error as AssertNotUnwindSafe<_>>::check();
    <Error as AssertNotRefUnwindSafe<_>>::check();
    <SliceReader<'_> as AssertNotUnwindSafe<_>>::check();
    <SliceReader<'_> as AssertNotRefUnwindSafe<_>>::check();
    <ByteReader as AssertNotUnwindSafe<_>>::check();
    <ByteReader as AssertNotRefUnwindSafe<_>>::check();
}

#[cfg(feature = "compact_str")]
#[test]
fn alloc_only_compact_strings_decode_and_encode() {
    let text = CompactString::decode_field(Some(b"short"), 0, "value").expect("decode compact string");
    assert_eq!(text, "short");
    let mut visitor = CollectVisitor::new();
    text.encode_to(0, "value", &mut visitor).expect("encode compact string");
    assert_eq!(visitor.fields(), &[b"short".to_vec()]);
}

#[cfg(feature = "multibyte")]
#[test]
fn alloc_only_multibyte_separators_round_trip() {
    let memory = TransparentMemory::new();
    let format = FormatOptions::CSV.delimiter_sequence(b"||").record_ending_sequence(b"<E>");
    let mut writer = BytesWriter::with_options(format, EmitOptions::new(), &memory).expect("valid writer");
    writer.push(["a||b", "c<E>d"]).expect("push record");
    let encoded = writer.finish_vec().expect("finish");
    assert_eq!(encoded, b"\"a||b\"||\"c<E>d\"<E>");
    let mut parser = SliceReader::with_options(&encoded, format, ParseOptions::new().headers(Headers::None)).expect("valid parser");
    let mut line = parser.next_line().expect("parse").expect("one record");
    assert_eq!(
        line.record().expect("fields").iter().collect::<Vec<_>>(),
        [b"a||b".as_slice(), b"c<E>d"]
    );
}

#[test]
fn alloc_only_slice_reader_preserves_dialect_metadata() {
    let mut reader = SliceReader::with_options(
        b",\"\",value\n",
        FormatOptions::POSTGRES_COPY_CSV,
        ParseOptions::new().headers(Headers::None),
    )
    .expect("valid alloc-only reader");
    let mut line = reader.next_line().expect("valid CSV").expect("one record");
    let record = line.record().expect("valid CSV");

    assert_eq!(record.get(0), Some(&b""[..]));
    assert_eq!(record.get(1), Some(&b""[..]));
    assert_eq!(record.get(2), Some(&b"value"[..]));
    assert_eq!(record.is_null(0), Some(true));
    assert_eq!(record.is_null(1), Some(false));
}

#[test]
fn alloc_only_bytes_writer_encodes_ordinary_csv() {
    let memory = TransparentMemory::new();
    let mut writer = BytesWriter::with_options(FormatOptions::CSV, EmitOptions::new(), &memory).expect("valid alloc-only writer");
    writer
        .push([b"city".as_slice(), b"population".as_slice()])
        .expect("record is encodable");
    assert_eq!(writer.finish_vec().expect("finish"), b"city,population\n");
}

#[test]
fn alloc_only_bytes_writer_rejects_unquoted_delimiter() {
    let memory = TransparentMemory::new();
    let mut unquoted = BytesWriter::with_options(FormatOptions::CSV.quoting(Quoting::Never), EmitOptions::new(), &memory)
        .expect("valid alloc-only writer");
    let error = unquoted
        .push([b"contains,delimiter".as_slice()])
        .expect_err("unquoted structural data must fail");
    assert_eq!(error.kind(), ErrorKind::Encode);
}

#[test]
fn alloc_only_record_writer_drop_pending_rolls_back_cleanly() {
    let memory = TransparentMemory::new();
    let mut writer = RecordWriter::<Csv>::new(EmitOptions::new(), &memory).expect("valid writer");
    let outlier = vec![b'x'; OUTLIER_BYTES];
    {
        let mut pending = writer.begin_record().expect("begin");
        pending.write_field(&outlier).expect("outlier field is accepted");
        // Drop without finishing -> rollback without failing writer.
    }
    drop(outlier);

    let mut pending = writer.begin_record().expect("begin after rollback");
    pending.write_field("after").expect("field");
    for _chunk in pending.finish().expect("finish pending") {}
    let tail = writer.finish().expect("finish").expect("bytes");
    assert_eq!(tail.first_slice(), b"after\n");
}

#[test]
fn alloc_only_slice_errors_keep_exact_positions() {
    let mut reader = SliceReader::with_options(b"ok\nbad\"quote\n", FormatOptions::CSV, ParseOptions::new().headers(Headers::None))
        .expect("valid options");
    let mut line = reader.next_line().expect("first record is valid").expect("first record exists");
    line.record().expect("first record is valid");
    let mut line = reader.next_line().expect("second record exists").expect("second record exists");
    let error = line.record().expect_err("second record contains an unexpected quote");
    assert_eq!(error.kind(), ErrorKind::UnexpectedQuote);
    assert_eq!(error.location().byte, 6);
    assert_eq!(error.location().line, 2);
}

#[test]
fn alloc_only_incremental_primitives_work() {
    let mut reader = ByteReader::with_options(FormatOptions::CSV, ParseOptions::new().headers(Headers::None)).expect("valid options");
    {
        let mut items = reader.push(b"a,b\nc").expect("push");
        let mut line = items
            .next_line()
            .expect("first record is complete")
            .expect("first record is complete");
        assert_eq!(line.record().expect("first record is valid").get(1), Some(&b"b"[..]));
        assert!(
            items.next_line().expect("the tail record is unterminated").is_none(),
            "the final record waits for the end of the stream"
        );
    }

    let mut items = reader.finish().expect("finish");
    let mut line = items.next_line().expect("final record is valid").expect("final record is valid");
    assert_eq!(line.record().expect("final record is valid").get(0), Some(&b"c"[..]));
    assert!(items.next_line().expect("the stream is exhausted").is_none());
}

#[test]
fn alloc_only_direct_owned_chunk_reads_work() {
    let options = || ParseOptions::new().headers(Headers::None);

    let mut bytes_reader = ByteReader::with_options(FormatOptions::CSV, options()).expect("valid options");
    let mut bytes = ByteRecord::new();
    {
        let mut items = bytes_reader.push(b"a,b\nc,d").expect("push");
        assert!(items.read_byte_record_into(&mut bytes).expect("first byte record"));
        assert_eq!(bytes.get(1), Some(&b"b"[..]));
        assert!(!items.read_byte_record_into(&mut bytes).expect("unterminated byte record waits"));
    }
    let mut items = bytes_reader.finish().expect("finish");
    assert!(items.read_byte_record_into(&mut bytes).expect("final byte record"));
    assert_eq!(bytes.get(1), Some(&b"d"[..]));
    assert!(!items.read_byte_record_into(&mut bytes).expect("exhausted"));

    let mut text_reader = ByteReader::with_options(FormatOptions::CSV, options()).expect("valid options");
    let mut text = TextRecord::new();
    {
        let mut items = text_reader.push(b"alpha,\xC3").expect("push");
        assert!(!items.read_text_record_into(&mut text).expect("split UTF-8 waits"));
    }
    {
        let mut items = text_reader.push(b"\xA9\n").expect("push");
        assert!(items.read_text_record_into(&mut text).expect("completed text record"));
        assert_eq!(text.get(1), Some("é"));
        assert!(!items.read_text_record_into(&mut text).expect("drained"));
    }

    let mut invalid_reader = ByteReader::with_options(FormatOptions::CSV, options()).expect("valid options");
    {
        let mut items = invalid_reader.push(b"alpha,\xC3").expect("push");
        assert!(
            !items
                .read_text_record_into(&mut text)
                .expect("incomplete UTF-8 is provisional before EOF")
        );
    }
    let mut items = invalid_reader.finish().expect("finish");
    let error = items
        .read_text_record_into(&mut text)
        .expect_err("incomplete UTF-8 is invalid at EOF");
    assert!(matches!(error.kind(), ErrorKind::InvalidUtf8(_)));
}

#[test]
fn alloc_only_projection_selects_fields() {
    let headers = ByteRecord::from(vec![b"city".to_vec(), b"population".to_vec()]);
    let projection = FieldProjection::from_headers(&headers, ["population", "city"]).expect("resolvable");
    let record = ByteRecord::from(vec![b"Boston".to_vec(), b"650706".to_vec()]);
    let fields: Vec<_> = record.project(&projection).collect();
    assert_eq!(fields, [Some(&b"650706"[..]), Some(&b"Boston"[..])]);
}

#[test]
fn alloc_only_predicate_filters_records() {
    let predicate = Predicate::equals("city", "Boston");
    let mut reader = SliceReader::with_options(
        b"city,population\nBoston,650706\nDenver,715522\nBoston,1\n",
        FormatOptions::CSV,
        ParseOptions::new().headers(Headers::FirstRecord),
    )
    .expect("valid alloc-only reader");

    let matched: Vec<ByteRecord> = reader
        .matching_byte_records(&predicate)
        .collect::<Result<_, _>>()
        .expect("valid CSV");

    // By content rather than by count: a predicate that matched everything, or
    // that resolved the name to the wrong column, would still return records.
    assert_eq!(matched.len(), 2);
    assert_eq!(matched[0].get(0), Some(&b"Boston"[..]));
    assert_eq!(matched[0].get(1), Some(&b"650706"[..]));
    assert_eq!(matched[1].get(0), Some(&b"Boston"[..]));
    assert_eq!(matched[1].get(1), Some(&b"1"[..]));
}

#[cfg(feature = "derive")]
#[derive(Debug, Eq, PartialEq, coseva::encoding::CsvDecode, coseva::encoding::CsvEncode)]
struct DerivedRow {
    city: String,
    population: u64,
}

#[cfg(feature = "derive")]
#[test]
fn alloc_only_derive_uses_core_paths() {
    let memory = TransparentMemory::new();
    let mut reader = SliceReader::with_options(b"Boston,650706\n", FormatOptions::CSV, ParseOptions::new().headers(Headers::None))
        .expect("valid alloc-only reader");
    let mut line = reader.next_line().expect("valid typed row").expect("one typed row");
    let row = line.decoded::<DerivedRow>().expect("valid typed row");
    assert_eq!(
        row,
        DerivedRow {
            city: "Boston".into(),
            population: 650_706,
        }
    );

    let mut writer = BytesWriter::with_options(FormatOptions::CSV, EmitOptions::new(), &memory).expect("valid alloc-only writer");
    writer.push_encoded(&row).expect("derived row is encodable");
    assert_eq!(writer.finish_vec().expect("finish"), b"Boston,650706\n");
}
