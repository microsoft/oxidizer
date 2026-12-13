// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Compile-time guarantees about the traits the public types implement.
//!
//! These assertions fail at compile time, so an accidental loss of `Send`,
//! `Sync`, or `Unpin` on a public type is caught before it reaches users.

#![cfg(feature = "std")]

use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};

#[cfg(feature = "compact_str")]
use compact_str::CompactString;
use coseva::config::{
    BlankRecords, EmitOptions, Escape, FieldCount, FormatOptions, Headers, Limits, Nulls, ParseOptions, Quoting, ReadBom, RecordEnding,
    Recovery, Syntax, Whitespace, WriteBom,
};
use coseva::encoding::{CollectVisitor, EncodeField, EncodeVisitor};
use coseva::format::Csv;
use coseva::stream::adapters::{BytesWriter, IoReader, IoWriter, PendingBytesRecord, PendingIoRecord, SliceReader};
use coseva::stream::{ByteReader, PendingRecord, ReaderItems, RecordWriter, WriterChunks};
use coseva::{ByteRecord, Column, Error, ErrorKind, FieldProjection, Location, MatchKind, Predicate, Record, TextRecord};

const fn assert_send_sync<T: Send + Sync>() {}
const fn assert_unpin<T: Unpin>() {}
const fn assert_hash_key<T: Eq + Hash>() {}

#[test]
fn format_types_do_not_restrict_type_declarations() {
    fn holders<F>() {
        let _: Option<SliceReader<'_, F>> = None;
        let _: Option<IoReader<std::io::Empty, F>> = None;
        let _: Option<ByteReader<F>> = None;
        let _: Option<ReaderItems<'_, &[u8], F>> = None;
        let _: Option<coseva::Line<'_, F>> = None;
        let _: Option<RecordWriter<'_, F>> = None;
        let _: Option<WriterChunks<'_, '_, F>> = None;
        let _: Option<PendingRecord<'_, '_, F>> = None;
        let _: Option<BytesWriter<'_, F>> = None;
        let _: Option<PendingBytesRecord<'_, '_, F>> = None;
        let _: Option<IoWriter<'_, Vec<u8>, F>> = None;
        let _: Option<PendingIoRecord<'_, '_, Vec<u8>, F>> = None;
        #[cfg(feature = "parallel")]
        let _: Option<coseva::parallel::ParallelParser<F>> = None;
    }

    holders::<()>();
    assert_send_sync::<RecordWriter<'_, std::rc::Rc<()>>>();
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
    assert_send_sync::<Error>();
    assert_send_sync::<ErrorKind>();
    assert_send_sync::<Location>();
    assert_send_sync::<Column>();
    assert_send_sync::<MatchKind>();
    assert_send_sync::<Predicate>();
    assert_send_sync::<FieldProjection>();
    assert_send_sync::<FormatOptions>();
    assert_send_sync::<ParseOptions>();
    assert_send_sync::<EmitOptions>();
    assert_send_sync::<Limits>();
    assert_send_sync::<SliceReader<'_>>();
    assert_send_sync::<IoReader<std::io::Empty>>();
    assert_send_sync::<ByteReader>();
    assert_send_sync::<RecordWriter<'_>>();
    assert_send_sync::<BytesWriter<'_>>();
    assert_send_sync::<IoWriter<'_, Vec<u8>>>();
}

#[test]
fn public_types_are_unpin() {
    assert_unpin::<ByteRecord>();
    assert_unpin::<TextRecord>();
    assert_unpin::<Error>();
    assert_unpin::<SliceReader<'_>>();
    assert_unpin::<IoReader<std::io::Empty>>();
    assert_unpin::<ByteReader>();
    assert_unpin::<RecordWriter<'_>>();
    assert_unpin::<BytesWriter<'_>>();
    assert_unpin::<IoWriter<'_, Vec<u8>>>();
}

#[test]
fn options_compare_by_value() {
    assert_eq!(ParseOptions::new(), ParseOptions::default());
    assert_ne!(ParseOptions::new(), ParseOptions::new().buffer_capacity(1024));

    assert_eq!(EmitOptions::new(), EmitOptions::default());
    assert_ne!(
        EmitOptions::new(),
        EmitOptions::new().output_chunk_size(core::num::NonZeroUsize::new(1024).expect("nonzero"))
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

fn hash_of<T: Hash>(value: &T) -> u64 {
    let mut hasher = DefaultHasher::new();
    value.hash(&mut hasher);
    hasher.finish()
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
    #[cfg(feature = "index")]
    assert_hash_key::<coseva::index::IndexOptions>();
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
