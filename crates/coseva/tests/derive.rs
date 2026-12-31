// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Integration tests for the `CsvDecode` and `CsvEncode` derive macros.
//!
//! Covers direct derive-macro encoding and decoding, reader adapters,
//! whole-document CSV generation and format configuration, and append behavior.

use std::error::Error as StdError;
use std::io::Cursor;
use std::num::NonZeroUsize;

use bytesbuf::mem::GlobalPool;
use coseva::config::{EmitOptions, FieldCount, FormatOptions, Headers, Limits, ParseOptions, RecordEnding, WriteBom};
use coseva::encoding::{CollectVisitor, CsvDecode, CsvDecodeOwned, CsvEncode, DecodeField};
use coseva::format::Csv;
#[cfg(feature = "serde")]
use coseva::serde::{deserialize_from_slice, serialize_to_path, serialize_to_vec, serialize_to_writer};
use coseva::stream::ByteReader;
use coseva::stream::adapters::{BytesWriter, IoReader, SliceReader};
use coseva::{
    Error, ErrorKind, decode_from_slice, encode_append_path, encode_append_writer, encode_to_path, encode_to_segments,
    encode_to_segments_with, encode_to_vec, encode_to_writer,
};

mod common;

use common::{FailingSink, temp_file, unheaded};

/// Parse the first data record from a static byte slice.
///
/// The `T: CsvDecodeOwned` bound ensures no field borrows from the record,
/// so the decoded value can outlive the local reader.
fn first_record_decode<T: CsvDecodeOwned>(input: &'static [u8]) -> Result<T, Error> {
    let mut reader = unheaded(input);
    let mut line = reader.next_line().expect("reader ok").expect("record present");
    let record = line.record().expect("reader ok");
    T::csv_decode(&record)
}

#[derive(Debug, CsvDecode, PartialEq)]
struct SparseTypedRow {
    ordinal: u32,
    active: bool,
}

#[derive(Debug, CsvDecode, PartialEq)]
struct SparseBorrowedRow<'row> {
    name: &'row str,
    active: bool,
}

#[test]
fn typed_projection_decodes_only_mapped_fields() -> Result<(), Box<dyn StdError>> {
    let input = b"ignored_a,active,ignored_b,ordinal\n\
                  \"say \"\"hello\"\"\",true,\"more \"\"ignored\"\"\",42\n";
    let mut reader = SliceReader::with_options(input, FormatOptions::CSV, ParseOptions::new().headers(Headers::FirstRecord))?;
    assert_eq!(
        {
            let mut line = reader.next_line()?.expect("record");
            line.decoded::<SparseTypedRow>()?
        },
        SparseTypedRow { ordinal: 42, active: true }
    );
    Ok(())
}

#[test]
fn typed_projection_preserves_borrowed_selected_escapes() -> Result<(), Box<dyn StdError>> {
    let input = b"ignored,active,name,unused\n\
                  \"say \"\"ignored\"\"\",false,\"hello \"\"world\"\"\",tail\n";
    let mut reader = SliceReader::with_options(input, FormatOptions::CSV, ParseOptions::new().headers(Headers::FirstRecord))?;
    let _: () = {
        let mut line = reader.next_line()?.expect("record");
        let row = line.decoded::<SparseBorrowedRow<'_>>()?;
        assert_eq!(
            row,
            SparseBorrowedRow {
                name: "hello \"world\"",
                active: false,
            }
        );
    };
    Ok(())
}

#[test]
fn streaming_typed_projection_decodes_mapped_fields() -> Result<(), Box<dyn StdError>> {
    let input = b"ignored_a,active,ignored_b,ordinal\n\
                  \"say \"\"hello\"\"\",true,\"more \"\"ignored\"\"\",42\n";
    let mut reader = IoReader::with_options(
        Cursor::new(input),
        FormatOptions::CSV,
        ParseOptions::new().headers(Headers::FirstRecord),
    )?;
    assert_eq!(
        {
            let mut line = reader.next_line()?.expect("record");
            line.decoded::<SparseTypedRow>()?
        },
        SparseTypedRow { ordinal: 42, active: true }
    );
    Ok(())
}

#[test]
fn unheaded_typed_decode_iterator_maps_fields_positionally() -> Result<(), Box<dyn StdError>> {
    let mut reader = SliceReader::with_options(
        b"42,true\n7,false\n",
        FormatOptions::CSV,
        ParseOptions::new().headers(Headers::None),
    )?;
    let rows = reader.decoded_records::<SparseTypedRow>().collect::<Result<Vec<_>, _>>()?;

    assert_eq!(
        rows,
        [
            SparseTypedRow { ordinal: 42, active: true },
            SparseTypedRow { ordinal: 7, active: false },
        ]
    );
    Ok(())
}

#[test]
fn unheaded_streaming_typed_decode_iterator_maps_fields_positionally() -> Result<(), Box<dyn StdError>> {
    let mut reader = IoReader::with_options(
        Cursor::new(b"42,true\n7,false\n"),
        FormatOptions::CSV,
        ParseOptions::new().headers(Headers::None),
    )?;
    let rows = reader.decoded_records::<SparseTypedRow>().collect::<Result<Vec<_>, _>>()?;

    assert_eq!(
        rows,
        [
            SparseTypedRow { ordinal: 42, active: true },
            SparseTypedRow { ordinal: 7, active: false },
        ]
    );
    Ok(())
}

#[test]
fn projected_decode_iterators_and_reusable_output() -> Result<(), Box<dyn StdError>> {
    let input = b"ignored,active,ordinal\n\"x\"\"x\",true,1\n\"y\"\"y\",false,2";
    let mut slice = SliceReader::with_options(input, FormatOptions::CSV, ParseOptions::new().headers(Headers::FirstRecord))?;
    let rows = slice.decoded_records::<SparseTypedRow>().collect::<Result<Vec<_>, _>>()?;
    assert_eq!(
        rows,
        [
            SparseTypedRow { ordinal: 1, active: true },
            SparseTypedRow { ordinal: 2, active: false },
        ]
    );

    let mut streaming = IoReader::with_options(
        Cursor::new(input),
        FormatOptions::CSV,
        ParseOptions::new().headers(Headers::FirstRecord).buffer_capacity(7),
    )?;
    let rows = streaming.decoded_records::<SparseTypedRow>().collect::<Result<Vec<_>, _>>()?;
    assert_eq!(
        rows,
        [
            SparseTypedRow { ordinal: 1, active: true },
            SparseTypedRow { ordinal: 2, active: false },
        ]
    );

    let mut reusable = SparseTypedRow { ordinal: 0, active: false };
    let mut slice = SliceReader::with_options(input, FormatOptions::CSV, ParseOptions::new().headers(Headers::FirstRecord))?;
    let mut line = slice.next_line()?.expect("record");
    line.decode_into(&mut reusable)?;
    assert_eq!(reusable, SparseTypedRow { ordinal: 1, active: true });
    assert_eq!(line.record()?.get(0), Some(b"x\"x".as_slice()));
    Ok(())
}

#[test]
fn sparse_iterator_validates_omitted_escapes_like_a_full_record() -> Result<(), Error> {
    for omitted in ["\"12345678\"\"x\"", "\"a\"\"1234567\"", "\"a\"\"b\"x", "\"a\"\"b"] {
        let input = format!("ignored,ordinal,active\n{omitted},42,true\n");
        let options = ParseOptions::new().limits(Limits::new(128, 8, 3));
        let mut full = SliceReader::<Csv>::new(&input, options.clone())?;
        let expected = full.next_line()?.unwrap().record().unwrap_err();
        let mut sparse = SliceReader::<Csv>::new(&input, options)?;
        let error = sparse.decoded_records::<SparseTypedRow>().next().unwrap().unwrap_err();
        assert_eq!(error.kind(), expected.kind());
        assert_eq!(error.location(), expected.location());
    }
    Ok(())
}

#[test]
fn typed_projection_still_rejects_invalid_ignored_fields() -> Result<(), Box<dyn StdError>> {
    let input = b"ignored,ordinal,active\nbad\"quote,42,true\n";
    let mut reader = SliceReader::with_options(input, FormatOptions::CSV, ParseOptions::new().headers(Headers::FirstRecord))?;
    let mut line = reader.next_line()?.expect("record");
    let error = line
        .decoded::<SparseTypedRow>()
        .expect_err("ignored fields still require valid CSV syntax");
    assert_eq!(error.kind(), ErrorKind::UnexpectedQuote);
    assert_eq!(error.location().field, 0);
    assert_eq!(error.location().line, 2);

    let mut reader = IoReader::with_options(
        Cursor::new(input),
        FormatOptions::CSV,
        ParseOptions::new().headers(Headers::FirstRecord),
    )?;
    let mut line = reader.next_line()?.expect("record");
    let error = line
        .decoded::<SparseTypedRow>()
        .expect_err("streaming ignored fields still require valid CSV syntax");
    assert_eq!(error.kind(), ErrorKind::UnexpectedQuote);
    assert_eq!(error.location().field, 0);
    assert_eq!(error.location().line, 2);
    Ok(())
}

#[test]
fn streaming_typed_projection_preserves_field_count_errors() -> Result<(), Box<dyn StdError>> {
    let input = b"ignored,active,ordinal\nx,true,1,extra\n";
    let mut reader = IoReader::with_options(
        Cursor::new(input),
        FormatOptions::CSV,
        ParseOptions::new().headers(Headers::FirstRecord).field_count(FieldCount::Exact(3)),
    )?;
    let mut line = reader.next_line()?.expect("record");
    let error = line
        .decoded::<SparseTypedRow>()
        .expect_err("the projected parser must count ignored fields");
    assert_eq!(error.kind(), ErrorKind::FieldCountMismatch { expected: 3, actual: 4 });
    assert_eq!(error.location().byte, input.len());
    Ok(())
}

#[derive(Debug, CsvDecode, CsvEncode, PartialEq)]
struct City {
    name: String,
    population: u64,
}

#[test]
fn decode_named_owned() -> Result<(), Box<dyn StdError>> {
    let city: City = first_record_decode(b"Boston,650706\n")?;
    assert_eq!(city.name, "Boston");
    assert_eq!(city.population, 650_706);
    Ok(())
}

#[test]
fn decode_integer_boundaries_directly_from_bytes() -> Result<(), Box<dyn StdError>> {
    assert_eq!(i8::decode_field(Some(b"-128"), 0, "i8")?, i8::MIN);
    assert_eq!(i8::decode_field(Some(b"+127"), 0, "i8")?, i8::MAX);
    assert_eq!(i32::decode_field(Some(b"-2147483648"), 0, "i32")?, i32::MIN);
    assert_eq!(
        i128::decode_field(Some(b"-170141183460469231731687303715884105728"), 0, "i128")?,
        i128::MIN
    );
    assert_eq!(u8::decode_field(Some(b"+255"), 0, "u8")?, u8::MAX);
    assert_eq!(
        u128::decode_field(Some(b"340282366920938463463374607431768211455"), 0, "u128")?,
        u128::MAX
    );
    Ok(())
}

#[test]
fn integer_decode_reports_precise_error_kinds() {
    let overflow = i8::decode_field(Some(b"128"), 0, "value").expect_err("i8 overflow");
    assert_eq!(overflow.kind(), ErrorKind::OutOfRange);
    assert_eq!(overflow.location().field, 0);

    let invalid = i32::decode_field(Some(b"12x"), 0, "value").expect_err("invalid digit");
    assert_eq!(invalid.kind(), ErrorKind::InvalidDigit);
    assert_eq!(invalid.location().field, 0);

    // A non-ASCII-digit byte is reported as an invalid digit, matching the
    // byte-oriented `FromBytes` integer parsers.
    let non_digit = i32::decode_field(Some(b"\xFF"), 0, "value").expect_err("invalid digit");
    assert_eq!(non_digit.kind(), ErrorKind::InvalidDigit);
    assert_eq!(non_digit.location().field, 0);
}

#[test]
fn encode_named_owned() -> Result<(), Box<dyn StdError>> {
    let city = City {
        name: "Boston".to_owned(),
        population: 650_706,
    };
    let mut v = CollectVisitor::new();
    city.csv_encode(&mut v)?;
    assert_eq!(v.fields(), [b"Boston".as_slice(), b"650706".as_slice()]);
    Ok(())
}

#[test]
fn field_names_named() {
    assert_eq!(<City as CsvDecode>::field_names(), &["name", "population"]);
    assert_eq!(<City as CsvEncode>::field_names(), &["name", "population"]);
}

#[derive(Debug, CsvDecode, CsvEncode, PartialEq)]
struct RenameRow {
    #[csv(rename = "city_name")]
    name: String,
    #[csv(rename = "pop")]
    population: u64,
}

#[test]
fn decode_renamed_fields() -> Result<(), Box<dyn StdError>> {
    let row: RenameRow = first_record_decode(b"London,8982000\n")?;
    assert_eq!(row.name, "London");
    assert_eq!(row.population, 8_982_000);
    Ok(())
}

#[test]
fn field_names_renamed() {
    assert_eq!(<RenameRow as CsvDecode>::field_names(), &["city_name", "pop"]);
}

#[derive(Clone, Debug, CsvDecode, CsvEncode, PartialEq)]
struct WithOptional {
    name: String,
    score: Option<f64>,
}

#[test]
fn decode_option_present() -> Result<(), Box<dyn StdError>> {
    let row: WithOptional = first_record_decode(b"Alice,9.5\n")?;
    assert_eq!(row.name, "Alice");
    assert!((row.score.expect("score") - 9.5_f64).abs() < f64::EPSILON);
    Ok(())
}

#[test]
fn decode_option_empty() -> Result<(), Box<dyn StdError>> {
    let row: WithOptional = first_record_decode(b"Bob,\n")?;
    assert_eq!(row.name, "Bob");
    assert_eq!(row.score, None);
    Ok(())
}

#[test]
fn decode_option_absent() -> Result<(), Box<dyn StdError>> {
    let row: WithOptional = first_record_decode(b"Carol\n")?;
    assert_eq!(row.name, "Carol");
    assert_eq!(row.score, None);
    Ok(())
}

#[test]
fn encode_option_some() -> Result<(), Box<dyn StdError>> {
    let row = WithOptional {
        name: "Alice".to_owned(),
        score: Some(9.5),
    };
    let mut v = CollectVisitor::new();
    row.csv_encode(&mut v)?;
    assert_eq!(v.fields()[0], b"Alice");
    // f64 Display format is implementation-defined; just check it round-trips.
    let encoded = std::str::from_utf8(&v.fields()[1])?;
    let decoded: f64 = encoded.parse()?;
    assert!((decoded - 9.5_f64).abs() < f64::EPSILON);
    Ok(())
}

/// One `f64` and one `f32` column, written and read by both the native and
/// the Serde front ends.
#[derive(Debug, Clone, Copy, CsvEncode, CsvDecode)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
struct FloatPair {
    wide: f64,
    narrow: f32,
}

/// Zeros of both signs, the smallest normal and subnormal values, the largest
/// finite values, both infinities, NaN, a value with no exact binary form, and
/// one large enough that a fixed-point spelling would need exponent notation.
fn float_extremes() -> Vec<FloatPair> {
    [
        (0.0, 0.0),
        (-0.0, -0.0),
        (f64::MIN_POSITIVE, f32::MIN_POSITIVE),
        (f64::from_bits(1), f32::from_bits(1)),
        (f64::MAX, f32::MAX),
        (f64::MIN, f32::MIN),
        (f64::INFINITY, f32::INFINITY),
        (f64::NEG_INFINITY, f32::NEG_INFINITY),
        (f64::NAN, f32::NAN),
        (0.1, 0.1),
        (1e21, 1e21),
    ]
    .into_iter()
    .map(|(wide, narrow)| FloatPair { wide, narrow })
    .collect()
}

#[track_caller]
fn assert_same_f64(expected: f64, actual: f64, route: &str) {
    if expected.is_nan() {
        assert!(actual.is_nan(), "{route}: NaN became {actual:?}");
    } else {
        assert_eq!(expected.to_bits(), actual.to_bits(), "{route}: {expected:?} became {actual:?}");
    }
}

#[track_caller]
fn assert_same_f32(expected: f32, actual: f32, route: &str) {
    if expected.is_nan() {
        assert!(actual.is_nan(), "{route}: NaN became {actual:?}");
    } else {
        assert_eq!(expected.to_bits(), actual.to_bits(), "{route}: {expected:?} became {actual:?}");
    }
}

#[test]
fn float_extremes_round_trip_bit_for_bit_through_every_writer_and_reader() -> Result<(), Box<dyn StdError>> {
    let rows = float_extremes();
    let written = [
        (
            "encode_to_vec",
            encode_to_vec(rows.iter().copied(), FormatOptions::CSV, EmitOptions::new())?,
        ),
        #[cfg(feature = "serde")]
        ("serialize_to_vec", serialize_to_vec(&rows, FormatOptions::CSV, EmitOptions::new())?),
    ];
    for (writer, document) in &written {
        let decoded: Vec<FloatPair> = decode_from_slice(document, FormatOptions::CSV, ParseOptions::new())?.collect::<Result<_, _>>()?;
        #[cfg(feature = "serde")]
        let deserialized: Vec<FloatPair> =
            deserialize_from_slice(document, FormatOptions::CSV, ParseOptions::new())?.collect::<Result<_, _>>()?;
        for (reader, read) in [
            ("decode_from_slice", decoded),
            #[cfg(feature = "serde")]
            ("deserialize_from_slice", deserialized),
        ] {
            let route = format!("{writer} then {reader}");
            assert_eq!(read.len(), rows.len(), "{route}");
            for (expected, actual) in rows.iter().zip(&read) {
                assert_same_f64(expected.wide, actual.wide, &route);
                assert_same_f32(expected.narrow, actual.narrow, &route);
            }
        }
    }

    // A bare float is a one-field record, written by Serde's record-level
    // serializer rather than its field-level one.
    #[cfg(feature = "serde")]
    {
        let headerless = ParseOptions::new().headers(Headers::None);
        let wide: Vec<f64> = rows.iter().map(|row| row.wide).collect();
        let document = serialize_to_vec(&wide, FormatOptions::CSV, EmitOptions::new())?;
        let read: Vec<f64> = deserialize_from_slice(&document, FormatOptions::CSV, headerless.clone())?.collect::<Result<_, _>>()?;
        assert_eq!(read.len(), wide.len());
        for (expected, actual) in wide.iter().zip(&read) {
            assert_same_f64(*expected, *actual, "serialize_to_vec of bare f64");
        }
        let narrow: Vec<f32> = rows.iter().map(|row| row.narrow).collect();
        let document = serialize_to_vec(&narrow, FormatOptions::CSV, EmitOptions::new())?;
        let read: Vec<f32> = deserialize_from_slice(&document, FormatOptions::CSV, headerless)?.collect::<Result<_, _>>()?;
        assert_eq!(read.len(), narrow.len());
        for (expected, actual) in narrow.iter().zip(&read) {
            assert_same_f32(*expected, *actual, "serialize_to_vec of bare f32");
        }
    }
    Ok(())
}

#[test]
fn encode_option_none() -> Result<(), Box<dyn StdError>> {
    let row = WithOptional {
        name: "Bob".to_owned(),
        score: None,
    };
    let mut v = CollectVisitor::new();
    row.csv_encode(&mut v)?;
    assert_eq!(v.fields()[1], b"");
    Ok(())
}

#[test]
fn database_presets_round_trip_native_options() -> Result<(), Box<dyn StdError>> {
    let row = WithOptional {
        name: "Bob".to_owned(),
        score: None,
    };
    for (writer_preset, reader_preset, expected) in [
        (
            FormatOptions::POSTGRES_COPY_CSV,
            FormatOptions::POSTGRES_COPY_CSV,
            b"Bob,\n".as_slice(),
        ),
        (FormatOptions::MYSQL, FormatOptions::MYSQL, b"Bob\t\\N\n".as_slice()),
    ] {
        let memory = GlobalPool::new();
        let mut writer = BytesWriter::with_options(
            writer_preset,
            EmitOptions::new().headers(coseva::config::WriteHeaders::None),
            &memory,
        )?;
        writer.push_encoded(&row)?;
        let encoded = writer.finish_vec()?;
        assert_eq!(encoded, expected);

        let mut reader = SliceReader::with_options(&encoded, reader_preset, ParseOptions::new().headers(Headers::None))?;
        let mut line = reader.next_line()?.expect("record");
        assert_eq!(line.decoded::<WithOptional>()?, row.clone());
    }
    Ok(())
}

#[derive(Debug, CsvDecode, CsvEncode, PartialEq)]
struct WithBool {
    flag: bool,
}

#[test]
fn decode_bool_true() -> Result<(), Box<dyn StdError>> {
    let row: WithBool = first_record_decode(b"true\n")?;
    assert!(row.flag);
    Ok(())
}

#[test]
fn decode_bool_zero() -> Result<(), Box<dyn StdError>> {
    let row: WithBool = first_record_decode(b"0\n")?;
    assert!(!row.flag);
    Ok(())
}

#[test]
fn decode_bool_error() {
    let err = first_record_decode::<WithBool>(b"maybe\n").expect_err("should fail");
    assert_eq!(err.location().field, 0);
    assert_eq!(err.kind(), ErrorKind::InvalidValue);
}

#[test]
fn encode_bool() -> Result<(), Box<dyn StdError>> {
    let row = WithBool { flag: true };
    let mut v = CollectVisitor::new();
    row.csv_encode(&mut v)?;
    assert_eq!(v.fields()[0], b"true");
    Ok(())
}

#[derive(Debug, CsvDecode, PartialEq)]
struct WithDefault {
    name: String,
    #[csv(default)]
    count: u32,
}

#[test]
fn decode_default_when_empty() -> Result<(), Box<dyn StdError>> {
    let row: WithDefault = first_record_decode(b"hello,\n")?;
    assert_eq!(row.name, "hello");
    assert_eq!(row.count, 0);
    Ok(())
}

#[test]
fn decode_default_when_absent() -> Result<(), Box<dyn StdError>> {
    let row: WithDefault = first_record_decode(b"hello\n")?;
    assert_eq!(row.name, "hello");
    assert_eq!(row.count, 0);
    Ok(())
}

#[test]
fn decode_default_when_present() -> Result<(), Box<dyn StdError>> {
    let row: WithDefault = first_record_decode(b"hello,42\n")?;
    assert_eq!(row.name, "hello");
    assert_eq!(row.count, 42);
    Ok(())
}

#[derive(Debug, Default, CsvDecode, PartialEq)]
struct TwoStrings {
    a: String,
    b: String,
}

#[derive(Debug, Default, CsvDecode, PartialEq)]
struct TwoByteVecs {
    a: Vec<u8>,
    b: Vec<u8>,
}

#[derive(Debug, CsvDecode, PartialEq)]
struct TwoBorrowed<'row> {
    a: &'row str,
    b: &'row [u8],
}

#[derive(Debug, CsvDecode, PartialEq)]
struct DefaultedText {
    a: String,
    #[csv(default)]
    b: String,
}

fn assert_b_missing(error: &Error) {
    assert_eq!(error.kind(), ErrorKind::EmptyField, "{error}");
    assert_eq!(error.location().field, 1);
    assert_eq!(error.field_name(), Some("b"));
}

fn parser_for<'input>(input: &'input [u8], headers: &Headers) -> SliceReader<'input> {
    SliceReader::with_options(input, FormatOptions::CSV, ParseOptions::new().headers(headers.clone())).expect("valid options")
}

/// Decode the single record of `input` through the fused iterator, the
/// record path, and the in-place path, and require each to report `b` missing.
fn assert_owned_b_missing<T>(input: &[u8], headers: &Headers)
where
    T: CsvDecodeOwned + Default + std::fmt::Debug,
{
    let mut parser = parser_for(input, headers);
    let error = parser
        .decoded_records::<T>()
        .next()
        .expect("one record")
        .expect_err("field b is missing");
    assert_b_missing(&error);

    let mut parser = parser_for(input, headers);
    let mut line = parser.next_line().expect("parses").expect("one record");
    let record = line.record().expect("parses");
    assert_b_missing(&T::csv_decode(&record).expect_err("field b is missing"));

    let mut parser = parser_for(input, headers);
    let mut line = parser.next_line().expect("parses").expect("one record");
    let mut output = T::default();
    assert_b_missing(&line.decode_into(&mut output).expect_err("field b is missing"));
}

#[test]
fn missing_text_and_byte_fields_are_errors() {
    for (input, headers) in [(&b"x\n"[..], Headers::None), (&b"a,b\nx\n"[..], Headers::FirstRecord)] {
        assert_owned_b_missing::<TwoStrings>(input, &headers);
        assert_owned_b_missing::<TwoByteVecs>(input, &headers);

        let mut parser = parser_for(input, &headers);
        let mut line = parser.next_line().expect("parses").expect("one record");
        assert_b_missing(&line.decoded::<TwoBorrowed<'_>>().expect_err("field b is missing"));

        let mut parser = parser_for(input, &headers);
        let mut line = parser.next_line().expect("parses").expect("one record");
        let row: DefaultedText = line.decoded().expect("default fills the missing field");
        assert_eq!(row.a, "x");
        assert_eq!(row.b, "");
    }
}

#[test]
fn present_empty_text_and_byte_fields_decode_as_empty() -> Result<(), Box<dyn StdError>> {
    assert_eq!(
        first_record_decode::<TwoStrings>(b"x,\n")?,
        TwoStrings {
            a: "x".to_owned(),
            b: String::new(),
        }
    );
    assert_eq!(
        first_record_decode::<TwoByteVecs>(b"x,\n")?,
        TwoByteVecs {
            a: b"x".to_vec(),
            b: Vec::new(),
        }
    );
    Ok(())
}

#[derive(Debug, CsvDecode, CsvEncode, PartialEq)]
struct WithSkip {
    first: String,
    #[csv(skip)]
    internal: u32,
    second: u64,
}

#[test]
fn skip_does_not_consume_csv_column() -> Result<(), Box<dyn StdError>> {
    // CSV has two columns; `internal` is not a CSV column.
    let row: WithSkip = first_record_decode(b"hello,99\n")?;
    assert_eq!(row.first, "hello");
    assert_eq!(row.internal, 0); // Default::default()
    assert_eq!(row.second, 99);
    Ok(())
}

#[test]
fn skip_field_not_encoded() -> Result<(), Box<dyn StdError>> {
    let row = WithSkip {
        first: "hello".to_owned(),
        internal: 999,
        second: 42,
    };
    let mut v = CollectVisitor::new();
    row.csv_encode(&mut v)?;
    // Only two fields in output; `internal` is skipped.
    assert_eq!(v.len(), 2);
    assert_eq!(v.fields()[0], b"hello");
    assert_eq!(v.fields()[1], b"42");
    Ok(())
}

#[test]
fn skip_field_not_in_field_names() {
    assert_eq!(<WithSkip as CsvDecode>::field_names(), &["first", "second"]);
    assert_eq!(<WithSkip as CsvEncode>::field_names(), &["first", "second"]);
}

#[derive(Debug)]
struct HexError;

impl std::fmt::Display for HexError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("field is not a hexadecimal integer")
    }
}

impl StdError for HexError {}

fn parse_hex(input: &[u8]) -> Result<u32, HexError> {
    let input = std::str::from_utf8(input).map_err(|_error| HexError)?;
    u32::from_str_radix(input.trim_start_matches("0x"), 16).map_err(|_error| HexError)
}

#[derive(Debug, CsvDecode, PartialEq)]
struct WithParseWith {
    label: String,
    #[csv(parse_with = "parse_hex")]
    value: u32,
}

#[test]
fn parse_with_custom_fn() -> Result<(), Box<dyn StdError>> {
    let row: WithParseWith = first_record_decode(b"test,0xff\n")?;
    assert_eq!(row.label, "test");
    assert_eq!(row.value, 255);
    Ok(())
}

#[test]
fn parse_with_error_carries_field_info() {
    let err = first_record_decode::<WithParseWith>(b"test,notHex!\n").expect_err("should fail");
    assert_eq!(err.location().field, 1);
    assert_eq!(err.field_name(), Some("value"));
}

#[test]
fn parse_with_reports_a_missing_field_without_calling_the_parser() {
    let err = first_record_decode::<WithParseWith>(b"test\n").expect_err("value is missing");
    assert_eq!(err.kind(), ErrorKind::EmptyField);
    assert_eq!(err.location().field, 1);
    assert_eq!(err.field_name(), Some("value"));
}

#[expect(
    clippy::trivially_copy_pass_by_ref,
    reason = "format_with callbacks receive references so they also support non-Copy fields"
)]
fn format_hex(val: &u32) -> Vec<u8> {
    format!("0x{val:02x}").into_bytes()
}

#[derive(Debug, CsvEncode)]
struct WithFormatWith {
    label: String,
    #[csv(format_with = "format_hex")]
    value: u32,
}

#[test]
fn format_with_custom_fn() -> Result<(), Box<dyn StdError>> {
    let row = WithFormatWith {
        label: "test".to_owned(),
        value: 255,
    };
    let mut v = CollectVisitor::new();
    row.csv_encode(&mut v)?;
    assert_eq!(v.fields()[0], b"test");
    assert_eq!(v.fields()[1], b"0xff");
    Ok(())
}

#[derive(Debug, CsvDecode, CsvEncode, PartialEq)]
struct TupleRow(String, u64, Option<f32>);

#[test]
fn decode_tuple_struct() -> Result<(), Box<dyn StdError>> {
    let row: TupleRow = first_record_decode(b"hello,42,3.14\n")?;
    assert_eq!(row.0, "hello");
    assert_eq!(row.1, 42);
    assert!(row.2.is_some());
    Ok(())
}

#[test]
fn decode_tuple_option_none() -> Result<(), Box<dyn StdError>> {
    let row: TupleRow = first_record_decode(b"hello,42,\n")?;
    assert_eq!(row.2, None);
    Ok(())
}

#[test]
fn encode_tuple_struct() -> Result<(), Box<dyn StdError>> {
    let row = TupleRow("world".to_owned(), 7, None);
    let mut v = CollectVisitor::new();
    row.csv_encode(&mut v)?;
    assert_eq!(v.fields()[0], b"world");
    assert_eq!(v.fields()[1], b"7");
    assert_eq!(v.fields()[2], b"");
    Ok(())
}

#[test]
fn tuple_field_names_are_positional() {
    assert_eq!(<TupleRow as CsvDecode>::field_names(), &["0", "1", "2"]);
    assert_eq!(<TupleRow as CsvEncode>::field_names(), &["0", "1", "2"]);
}

#[derive(Debug, CsvDecode)]
struct BorrowedRow<'a> {
    name: &'a str,
    data: &'a [u8],
}

#[test]
fn decode_borrowed_fields() -> Result<(), Box<dyn StdError>> {
    let mut reader = unheaded(b"Boston,abc\n");
    let _: () = {
        let mut line = reader.next_line()?.expect("record");
        let record = line.record()?;
        let row = BorrowedRow::csv_decode(&record)?;
        assert_eq!(row.name, "Boston");
        assert_eq!(row.data, b"abc");
    };
    Ok(())
}

#[test]
fn slice_reader_decodes_borrowed_and_owned_rows() -> Result<(), Box<dyn StdError>> {
    let mut reader = unheaded(b"Boston,abc\n");
    let _: () = {
        let mut line = reader.next_line()?.expect("missing borrowed row");
        let row = line.decoded::<BorrowedRow<'_>>()?;
        assert_eq!(row.name, "Boston");
        assert_eq!(row.data, b"abc");
    };

    let mut reader = unheaded(b"Boston,650706\nLondon,8982000\n");
    let rows = reader.decoded_records::<City>().collect::<Result<Vec<_>, _>>()?;
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[1].name, "London");
    Ok(())
}

#[test]
fn streaming_reader_decodes_typed_rows() -> Result<(), Box<dyn StdError>> {
    let input = b"name,population\nBoston,650706\nLondon,8982000\n";
    let mut reader = IoReader::<_, Csv>::new(Cursor::new(input), ParseOptions::new()).expect("parser");
    let mut line = reader.next_line()?.expect("missing first city");
    let first = line.decoded::<City>()?;
    assert_eq!(first.name, "Boston");

    let mut second = City {
        name: String::new(),
        population: 0,
    };
    let mut line = reader.next_line()?.expect("record");
    line.decode_into(&mut second)?;
    assert_eq!(second.population, 8_982_000);
    Ok(())
}

#[derive(Debug, CsvDecode)]
struct BorrowedCity<'a> {
    name: &'a str,
    population: u64,
}

#[test]
fn push_reader_decodes_typed_rows() -> Result<(), Box<dyn StdError>> {
    let input = b"name,population\nBoston,650706\nLondon,8982000\n";
    let mut parser = ByteReader::<Csv>::new(ParseOptions::new()).expect("parser");
    {
        let mut items = parser.push(input)?;

        let _: () = {
            let mut line = items.next_line()?.expect("missing first city");
            let first = line.decoded::<BorrowedCity<'_>>()?;
            assert_eq!(first.name, "Boston");
            assert_eq!(first.population, 650_706);
        };

        let mut second = City {
            name: String::new(),
            population: 0,
        };
        let mut line = items.next_line()?.expect("record");
        line.decode_into(&mut second)?;
        assert_eq!(second.name, "London");
        assert_eq!(second.population, 8_982_000);

        assert!(items.next_line()?.is_none());
    }

    assert_eq!(parser.headers().map(|headers| headers.get(0)), Some(Some(b"name".as_slice())));
    assert_eq!(parser.header_index("population"), Some(1));
    let mut finish = parser.finish()?;
    assert!(finish.next_line()?.is_none());
    Ok(())
}

#[test]
fn typed_reader_resolves_renamed_headers_once() -> Result<(), Box<dyn StdError>> {
    let input = b"pop,city_name\n8982000,London\n";
    let mut reader = IoReader::<_, Csv>::new(Cursor::new(input), ParseOptions::new()).expect("parser");
    let mut line = reader.next_line()?.expect("missing renamed row");
    let row = line.decoded::<RenameRow>()?;
    assert_eq!(row.name, "London");
    assert_eq!(row.population, 8_982_000);
    Ok(())
}

#[test]
fn typed_reader_rejects_duplicate_required_headers() {
    let input = b"name,name,population\nBoston,Cambridge,650706\n";
    let mut reader = IoReader::<_, Csv>::new(Cursor::new(input), ParseOptions::new()).expect("parser");
    let mut line = reader.next_line().expect("reader ok").expect("record");
    let error = line.decoded::<City>().expect_err("duplicate header should fail");
    assert_eq!(error.kind(), ErrorKind::DuplicateHeader);
    assert_eq!(error.field_name(), Some("name"));
}

//
// A struct whose field count times the header width passes the scan threshold
// resolves its column mapping through the indexed path instead of scanning
// every header once per field. These tests pin that the indexed path lands
// each field on its own column and preserves the duplicate and missing-column
// errors of the scan.

/// Twelve fields whose names occur among a hundred columns, so `12 × 100`
/// crosses the scan threshold and the mapping resolves through the index.
#[derive(Debug, CsvDecode, PartialEq)]
struct WideSelection {
    c3: u32,
    c7: u32,
    c11: u32,
    c19: u32,
    c23: u32,
    c31: u32,
    c47: u32,
    c59: u32,
    c63: u32,
    c64: u32,
    c88: u32,
    c99: u32,
}

/// A `columns`-wide CSV named `c0..cN`, whose data rows carry each column's own
/// index as its value, repeated over `rows` records.
fn wide_csv(columns: usize, rows: usize) -> String {
    let header = (0..columns).map(|column| format!("c{column}")).collect::<Vec<_>>().join(",");
    let row = (0..columns).map(|column| column.to_string()).collect::<Vec<_>>().join(",");
    let mut csv = header;
    for _ in 0..rows {
        csv.push('\n');
        csv.push_str(&row);
    }
    csv.push('\n');
    csv
}

#[test]
fn wide_typed_mapping_resolves_through_the_indexed_path() -> Result<(), Box<dyn StdError>> {
    // Two rows confirm the mapping cached from the first is reused on the
    // second, both resolved through the indexed path.
    let csv = wide_csv(100, 2);
    let mut reader = SliceReader::with_options(
        csv.as_bytes(),
        FormatOptions::CSV,
        ParseOptions::new().headers(Headers::FirstRecord),
    )?;

    let expected = WideSelection {
        c3: 3,
        c7: 7,
        c11: 11,
        c19: 19,
        c23: 23,
        c31: 31,
        c47: 47,
        c59: 59,
        c63: 63,
        c64: 64,
        c88: 88,
        c99: 99,
    };
    let mut rows = 0;
    while let Some(mut line) = reader.next_line()? {
        assert_eq!(line.decoded::<WideSelection>()?, expected);
        rows += 1;
    }
    assert_eq!(rows, 2);
    Ok(())
}

#[test]
fn wide_typed_mapping_rejects_a_duplicate_on_the_indexed_path() {
    // Column 63 is renamed to repeat column 3's name, so the field named `c3`
    // resolves to two columns and the mapping is ambiguous on the indexed path.
    let mut header: Vec<String> = (0..100).map(|column| format!("c{column}")).collect();
    header[63] = "c3".to_owned();
    let row: Vec<String> = (0..100).map(|column| column.to_string()).collect();
    let csv = format!("{}\n{}\n", header.join(","), row.join(","));

    let mut reader = SliceReader::with_options(
        csv.as_bytes(),
        FormatOptions::CSV,
        ParseOptions::new().headers(Headers::FirstRecord),
    )
    .expect("parser");
    let mut line = reader.next_line().expect("reader ok").expect("record");
    let error = line.decoded::<WideSelection>().expect_err("a duplicated column is ambiguous");
    assert_eq!(error.kind(), ErrorKind::DuplicateHeader);
}

#[test]
fn wide_typed_mapping_reports_a_missing_column_on_the_indexed_path() {
    // A hundred-column header that lacks `c99`: the struct names it, so the
    // mapping fails as a missing required column on the indexed path.
    let header: Vec<String> = (0..99)
        .map(|column| format!("c{column}"))
        .chain(std::iter::once("filler".to_owned()))
        .collect();
    let row: Vec<String> = (0..100).map(|column| column.to_string()).collect();
    let csv = format!("{}\n{}\n", header.join(","), row.join(","));

    let mut reader = SliceReader::with_options(
        csv.as_bytes(),
        FormatOptions::CSV,
        ParseOptions::new().headers(Headers::FirstRecord),
    )
    .expect("parser");
    let mut line = reader.next_line().expect("reader ok").expect("record");
    let error = line.decoded::<WideSelection>().expect_err("a missing column fails the mapping");
    assert_eq!(error.kind(), ErrorKind::MissingHeader);
}

#[test]
fn typed_writer_generates_headers_and_rows() -> Result<(), Box<dyn StdError>> {
    let city = City {
        name: "Boston".to_owned(),
        population: 650_706,
    };
    let memory = GlobalPool::new();
    let mut writer = BytesWriter::with_options(FormatOptions::CSV, EmitOptions::new(), &memory)?;
    writer.push_header::<City>()?;
    writer.push_encoded(&city)?;
    assert_eq!(writer.finish_vec()?, b"name,population\nBoston,650706\n",);
    Ok(())
}

#[derive(Debug, CsvDecode)]
struct Strict {
    value: i32,
}

#[test]
fn decode_error_field_index_and_name() {
    let err = first_record_decode::<Strict>(b"notanumber\n").expect_err("should fail");
    assert_eq!(err.location().field, 0);
    assert_eq!(err.field_name(), Some("value"));
    assert_eq!(err.kind(), ErrorKind::InvalidDigit);
    // Display impl should mention the field.
    let display = err.to_string();
    assert!(display.contains("value"), "display: {display}");
}

#[derive(Debug, CsvDecode, CsvEncode, PartialEq)]
struct AllNumerics {
    a: i8,
    b: i16,
    c: i32,
    d: i64,
    e: u8,
    f: u16,
    g: u32,
    h: u64,
    i: f32,
    j: f64,
}

#[test]
fn decode_all_numeric_types() -> Result<(), Box<dyn StdError>> {
    let row: AllNumerics = first_record_decode(b"-1,2,-3,4,5,6,7,8,1.5,2.5\n")?;
    assert_eq!(row.a, -1_i8);
    assert_eq!(row.b, 2_i16);
    assert_eq!(row.c, -3_i32);
    assert_eq!(row.d, 4_i64);
    assert_eq!(row.e, 5_u8);
    assert_eq!(row.f, 6_u16);
    assert_eq!(row.g, 7_u32);
    assert_eq!(row.h, 8_u64);
    assert!((row.i - 1.5_f32).abs() < f32::EPSILON);
    assert!((row.j - 2.5_f64).abs() < f64::EPSILON);
    Ok(())
}

#[test]
fn encode_all_numeric_types() -> Result<(), Box<dyn StdError>> {
    let row = AllNumerics {
        a: -1,
        b: 2,
        c: -3,
        d: 4,
        e: 5,
        f: 6,
        g: 7,
        h: 8,
        i: 1.5,
        j: 2.5,
    };
    let mut v = CollectVisitor::new();
    row.csv_encode(&mut v)?;
    assert_eq!(v.len(), 10);
    let expected: &[&[u8]] = &[b"-1", b"2", b"-3", b"4", b"5", b"6", b"7", b"8", b"1.5", b"2.5"];
    assert_eq!(v.fields(), expected);
    Ok(())
}

#[derive(Debug, CsvDecode, CsvEncode)]
struct WithBytes {
    raw: Vec<u8>,
}

#[test]
fn decode_vec_u8() -> Result<(), Box<dyn StdError>> {
    let row: WithBytes = first_record_decode(b"hello\n")?;
    assert_eq!(row.raw, b"hello");
    Ok(())
}

#[test]
fn encode_vec_u8() -> Result<(), Box<dyn StdError>> {
    let row = WithBytes { raw: b"world".to_vec() };
    let mut v = CollectVisitor::new();
    row.csv_encode(&mut v)?;
    assert_eq!(v.fields()[0], b"world");
    Ok(())
}

#[test]
fn multi_record_decode() -> Result<(), Box<dyn StdError>> {
    let input = b"Alice,100\nBob,200\nCarol,300\n";
    let mut reader = unheaded(input);
    let mut results = Vec::new();
    while let Some(mut line) = reader.next_line()? {
        let record = line.record()?;
        results.push(City::csv_decode(&record)?);
    }
    assert_eq!(results.len(), 3);
    assert_eq!(results[0].name, "Alice");
    assert_eq!(results[1].population, 200);
    assert_eq!(results[2].name, "Carol");
    Ok(())
}

#[derive(Debug, Default, CsvDecode)]
struct Reusable {
    name: String,
    raw: Vec<u8>,
    note: Option<String>,
    count: u32,
}

/// `decode_into` must overwrite the caller's heap buffers rather than
/// replacing them, so a value whose buffers are already large enough performs
/// no reallocation across records.
#[test]
fn decoding_into_reuses_field_allocations() -> Result<(), Box<dyn StdError>> {
    let input = b"alpha,aaaa,note-a,1\nbravo,bbbb,note-b,2\ncharlie,cccc,note-c,3\n";
    let mut parser = SliceReader::with_options(input, FormatOptions::new(), ParseOptions::new().headers(Headers::None))?;

    let mut value = Reusable {
        name: String::with_capacity(64),
        raw: Vec::with_capacity(64),
        note: Some(String::with_capacity(64)),
        count: 0,
    };
    let name_ptr = value.name.as_ptr();
    let raw_ptr = value.raw.as_ptr();
    let note_ptr = value.note.as_ref().expect("seeded").as_ptr();

    let mut seen = 0;
    while let Some(mut line) = parser.next_line()? {
        line.decode_into(&mut value)?;
        seen += 1;
        assert_eq!(value.name.as_ptr(), name_ptr, "name buffer was replaced");
        assert_eq!(value.raw.as_ptr(), raw_ptr, "raw buffer was replaced");
        assert_eq!(value.note.as_ref().expect("present").as_ptr(), note_ptr, "note buffer was replaced");
    }

    assert_eq!(seen, 3);
    assert_eq!(value.name, "charlie");
    assert_eq!(value.raw, b"cccc");
    assert_eq!(value.note.as_deref(), Some("note-c"));
    assert_eq!(value.count, 3);
    Ok(())
}

/// Reuse must not change decoded values: an absent or empty optional field
/// still clears a previously populated `Option`.
#[test]
fn decoding_into_clears_stale_optional_fields() -> Result<(), Box<dyn StdError>> {
    let input = b"alpha,aaaa,note-a,1\nbravo,bbbb,,2\n";
    let mut parser = SliceReader::with_options(input, FormatOptions::new(), ParseOptions::new().headers(Headers::None))?;

    let mut value = Reusable::default();
    let mut line = parser.next_line()?.expect("record");
    line.decode_into(&mut value)?;
    assert_eq!(value.note.as_deref(), Some("note-a"));
    let mut line = parser.next_line()?.expect("record");
    line.decode_into(&mut value)?;
    assert_eq!(value.note, None);
    assert_eq!(value.name, "bravo");
    Ok(())
}

#[derive(CsvEncode, Clone)]
struct GeneratedCity {
    name: &'static str,
    pop: u32,
}

const GENERATED_CITIES: [GeneratedCity; 2] = [
    GeneratedCity {
        name: "Boston",
        pop: 650_706,
    },
    GeneratedCity {
        name: "London",
        pop: 8_982_000,
    },
];

const GENERATED_CSV: &[u8] = b"name,pop\nBoston,650706\nLondon,8982000\n";

#[test]
fn to_vec_writes_a_complete_document() -> Result<(), Box<dyn StdError>> {
    assert_eq!(
        encode_to_vec(GENERATED_CITIES.clone(), FormatOptions::CSV, EmitOptions::new())?,
        GENERATED_CSV
    );
    Ok(())
}

#[test]
fn to_writer_matches_to_vec_and_flushes() -> Result<(), Box<dyn StdError>> {
    // The entry point owns finalization and must call `Write::flush` on the
    // supplied sink before returning.
    let mut sink = FailingSink::new();
    encode_to_writer(&mut sink, GENERATED_CITIES.clone(), FormatOptions::CSV, EmitOptions::new())?;
    assert_eq!(sink.bytes(), GENERATED_CSV);
    assert!(sink.flush_calls() >= 1, "encode_to_writer must flush the supplied sink");
    Ok(())
}

#[test]
#[cfg_attr(
    miri,
    ignore = "filesystem integration runs natively and under cargo careful; in-memory reader and writer tests are the manual Miri targets"
)]
fn to_path_writes_a_complete_file() -> Result<(), Box<dyn StdError>> {
    let path = temp_file("to_path");
    encode_to_path(&path, GENERATED_CITIES.clone(), FormatOptions::CSV, EmitOptions::new())?;
    let written = std::fs::read(&path)?;
    assert_eq!(written, GENERATED_CSV);
    Ok(())
}

#[test]
#[cfg_attr(
    miri,
    ignore = "filesystem integration runs natively and under cargo careful; in-memory reader and writer tests are the manual Miri targets"
)]
fn to_path_honors_the_configured_format() -> Result<(), Box<dyn StdError>> {
    let path = temp_file("to_path_opts");
    encode_to_path(
        &path,
        GENERATED_CITIES.clone(),
        FormatOptions::TSV,
        EmitOptions::new().headers(coseva::config::WriteHeaders::None),
    )?;
    let written = std::fs::read(&path)?;
    assert_eq!(written, b"Boston\t650706\nLondon\t8982000\n");
    Ok(())
}

#[test]
fn generation_headers_can_be_disabled() -> Result<(), Box<dyn StdError>> {
    let encoded = encode_to_vec(
        GENERATED_CITIES.clone(),
        FormatOptions::CSV,
        EmitOptions::new().headers(coseva::config::WriteHeaders::None),
    )?;
    assert_eq!(encoded, b"Boston,650706\nLondon,8982000\n");
    Ok(())
}

#[test]
fn generation_writes_a_header_only_document_for_an_empty_iterator() -> Result<(), Box<dyn StdError>> {
    // The column names are known statically, so an empty run still describes
    // its own schema rather than producing an empty file.
    let encoded = encode_to_vec(Vec::<GeneratedCity>::new(), FormatOptions::CSV, EmitOptions::new())?;
    assert_eq!(encoded, b"name,pop\n");
    Ok(())
}

#[test]
fn generation_honors_format_and_field_count_options() -> Result<(), Box<dyn StdError>> {
    let mut output = Vec::new();
    encode_to_writer(
        &mut output,
        GENERATED_CITIES.clone(),
        FormatOptions::TSV,
        EmitOptions::new().field_count(FieldCount::Exact(2)),
    )?;
    assert_eq!(output, b"name\tpop\nBoston\t650706\nLondon\t8982000\n");
    Ok(())
}

#[test]
fn generation_reports_a_field_count_violation() {
    let error = encode_to_vec(
        GENERATED_CITIES.clone(),
        FormatOptions::CSV,
        EmitOptions::new().field_count(FieldCount::Exact(3)),
    )
    .expect_err("a two-field record must be rejected");
    assert!(matches!(error.kind(), ErrorKind::FieldCountMismatch { .. }));
}

#[test]
#[cfg_attr(
    miri,
    ignore = "filesystem integration runs natively and under cargo careful; in-memory reader and writer tests are the manual Miri targets"
)]
fn to_path_reports_an_unopenable_destination() {
    let directory = common::temp_dir("derive-unopenable").expect("temporary directory");
    let error = encode_to_path(
        directory.path().join("missing").join("city.csv"),
        GENERATED_CITIES.clone(),
        FormatOptions::CSV,
        EmitOptions::new(),
    )
    .expect_err("an unopenable path must fail");
    assert!(matches!(error.kind(), ErrorKind::Io(_)));
}

#[test]
fn to_writer_propagates_a_sink_failure() {
    let many = std::iter::repeat_n(GENERATED_CITIES[0].clone(), 10_000);
    let error = encode_to_writer(
        FailingSink::new().fail_after_bytes(0, std::io::ErrorKind::Other),
        many,
        FormatOptions::CSV,
        EmitOptions::new(),
    )
    .expect_err("a broken sink must fail");
    assert!(matches!(error.kind(), ErrorKind::Io(_)));
}

#[test]
fn to_writer_bounds_flush_chunk_size_across_a_growing_record_count() -> Result<(), Box<dyn StdError>> {
    // Verify that the largest single write (flush-chunk size) stays bounded
    // near the configured output chunk size as the record count grows.
    let mut options = EmitOptions::new();
    if cfg!(miri) {
        options = options.output_chunk_size(NonZeroUsize::new(256).unwrap());
    }
    let mut max_chunk_writes = Vec::new();
    for records in [common::iterations(10_000, 64), common::iterations(100_000, 640)] {
        let mut sink = FailingSink::new();
        encode_to_writer(
            &mut sink,
            std::iter::repeat_n(GENERATED_CITIES[0].clone(), records),
            FormatOptions::CSV,
            options,
        )?;
        assert!(sink.total() > records, "every record must reach the sink");
        max_chunk_writes.push(sink.peak());
    }
    // Both record counts cross the output chunk boundary.
    let bound = 64 * 1024 + 256;
    assert!(
        max_chunk_writes[1] <= bound,
        "flush-chunk write size {} exceeded the drain threshold plus one record",
        max_chunk_writes[1]
    );
    assert!(
        max_chunk_writes[1].abs_diff(max_chunk_writes[0]) < 256,
        "flush-chunk write size grew with the record count: {max_chunk_writes:?}"
    );
    Ok(())
}

#[test]
fn to_writer_consumes_input_incrementally() -> Result<(), Box<dyn StdError>> {
    let total_records = common::iterations(4_000, 128);
    let yielded = std::cell::Cell::new(0usize);
    let mut sink = common::ProgressSink::new(&yielded);
    let options = EmitOptions::new().output_chunk_size(NonZeroUsize::new(256).unwrap());
    let records = std::iter::repeat_n(GENERATED_CITIES[0].clone(), total_records).inspect(|_| {
        yielded.set(yielded.get() + 1);
    });
    encode_to_writer(&mut sink, records, FormatOptions::CSV, options)?;
    assert_eq!(yielded.get(), total_records);
    assert!(sink.total_bytes() > total_records);
    let observations = sink.yielded_at_writes();
    assert!(observations.len() > 2, "expected multiple incremental writes, got {observations:?}");
    assert!(
        observations[0] < total_records,
        "first sink write waited until the entire iterator was drained ({} of {total_records})",
        observations[0]
    );
    assert!(
        observations.windows(2).any(|pair| pair[0] < pair[1]),
        "iterator progress did not advance across sink writes: {observations:?}"
    );
    Ok(())
}

#[cfg(feature = "serde")]
mod serde_generation {
    use super::*;

    #[derive(serde::Serialize, Clone)]
    struct SerializedCity {
        name: &'static str,
        pop: u32,
    }

    const SERIALIZED_CITIES: [SerializedCity; 2] = [
        SerializedCity {
            name: "Boston",
            pop: 650_706,
        },
        SerializedCity {
            name: "London",
            pop: 8_982_000,
        },
    ];

    #[test]
    fn serialize_to_vec_writes_a_complete_document() -> Result<(), Box<dyn StdError>> {
        assert_eq!(
            serialize_to_vec(SERIALIZED_CITIES.clone(), FormatOptions::CSV, EmitOptions::new())?,
            GENERATED_CSV
        );
        Ok(())
    }

    #[test]
    fn serialize_to_vec_matches_the_native_generation_path() -> Result<(), Box<dyn StdError>> {
        // The two paths describe the same records, so they must agree byte for
        // byte whenever both can emit a header.
        assert_eq!(
            serialize_to_vec(SERIALIZED_CITIES.clone(), FormatOptions::CSV, EmitOptions::new())?,
            encode_to_vec(GENERATED_CITIES.clone(), FormatOptions::CSV, EmitOptions::new())?
        );
        Ok(())
    }

    #[test]
    fn serialize_to_writer_matches_serialize_to_vec_and_flushes() -> Result<(), Box<dyn StdError>> {
        let mut sink = FailingSink::new();
        serialize_to_writer(&mut sink, SERIALIZED_CITIES.clone(), FormatOptions::CSV, EmitOptions::new())?;
        assert_eq!(sink.bytes(), GENERATED_CSV);
        assert!(sink.flush_calls() >= 1, "serialize_to_writer must flush the supplied sink");
        Ok(())
    }

    #[test]
    #[cfg_attr(
        miri,
        ignore = "filesystem integration runs natively and under cargo careful; in-memory reader and writer tests are the manual Miri targets"
    )]
    fn serialize_to_path_writes_a_complete_file() -> Result<(), Box<dyn StdError>> {
        let path = temp_file("serialize_to_path");
        serialize_to_path(&path, SERIALIZED_CITIES.clone(), FormatOptions::CSV, EmitOptions::new())?;
        let written = std::fs::read(&path)?;
        assert_eq!(written, GENERATED_CSV);
        Ok(())
    }

    #[test]
    #[cfg_attr(
        miri,
        ignore = "filesystem integration runs natively and under cargo careful; in-memory reader and writer tests are the manual Miri targets"
    )]
    fn serialize_to_path_honors_the_configured_format() -> Result<(), Box<dyn StdError>> {
        let path = temp_file("serialize_to_path_opts");
        serialize_to_path(
            &path,
            SERIALIZED_CITIES.clone(),
            FormatOptions::TSV,
            EmitOptions::new().headers(coseva::config::WriteHeaders::None),
        )?;
        let written = std::fs::read(&path)?;
        assert_eq!(written, b"Boston\t650706\nLondon\t8982000\n");
        Ok(())
    }

    #[test]
    fn serialize_generation_headers_can_be_disabled() -> Result<(), Box<dyn StdError>> {
        let encoded = serialize_to_vec(
            SERIALIZED_CITIES.clone(),
            FormatOptions::CSV,
            EmitOptions::new().headers(coseva::config::WriteHeaders::None),
        )?;
        assert_eq!(encoded, b"Boston,650706\nLondon,8982000\n");
        Ok(())
    }

    #[test]
    fn serialize_generation_writes_nothing_for_an_empty_iterator() -> Result<(), Box<dyn StdError>> {
        // Serde header names come from the first value serialized rather than from
        // the type, so unlike the native path there is nothing to write. This
        // asymmetry is documented rather than papered over.
        assert_eq!(
            serialize_to_vec(Vec::<SerializedCity>::new(), FormatOptions::CSV, EmitOptions::new())?,
            [] as [u8; 0]
        );
        assert_eq!(
            encode_to_vec(Vec::<GeneratedCity>::new(), FormatOptions::CSV, EmitOptions::new())?,
            b"name,pop\n"
        );
        Ok(())
    }

    #[test]
    fn serialize_generation_reports_the_first_field_count_error() {
        #[derive(serde::Serialize)]
        struct Wide {
            a: u32,
            b: u32,
            c: u32,
        }

        let mut output = Vec::new();
        let error = serialize_to_writer(
            &mut output,
            [Wide { a: 1, b: 2, c: 3 }],
            FormatOptions::CSV,
            EmitOptions::new().field_count(FieldCount::Exact(2)),
        )
        .expect_err("a three-field record must be rejected");
        assert_eq!(error.kind(), ErrorKind::FieldCountMismatch { expected: 2, actual: 3 });
    }

    #[test]
    fn serialize_to_writer_bounds_flush_chunk_size() -> Result<(), Box<dyn StdError>> {
        // Check that the maximum single write (flush-chunk size) does not scale
        // with the record count.
        let mut options = EmitOptions::new();
        if cfg!(miri) {
            options = options.output_chunk_size(NonZeroUsize::new(256).unwrap());
        }
        let mut max_chunk_writes = Vec::new();
        for records in [common::iterations(10_000, 64), common::iterations(100_000, 640)] {
            let mut sink = FailingSink::new();
            let values = (0..records).map(|i| SerializedCity {
                name: "Boston",
                pop: u32::try_from(i % 1_000).expect("fits"),
            });
            serialize_to_writer(&mut sink, values, FormatOptions::CSV, options)?;
            max_chunk_writes.push(sink.peak());
        }
        assert!(
            max_chunk_writes[1].abs_diff(max_chunk_writes[0]) < 256,
            "flush-chunk write size grew with the record count: {max_chunk_writes:?}"
        );
        Ok(())
    }

    #[test]
    fn serialize_to_writer_consumes_input_incrementally() -> Result<(), Box<dyn StdError>> {
        let total_records = common::iterations(4_000, 128);
        let yielded = std::cell::Cell::new(0usize);
        let mut sink = common::ProgressSink::new(&yielded);
        let options = EmitOptions::new().output_chunk_size(NonZeroUsize::new(256).unwrap());
        let values = (0..total_records).map(|i| {
            yielded.set(yielded.get() + 1);
            SerializedCity {
                name: "Boston",
                pop: u32::try_from(i % 1_000).expect("fits"),
            }
        });
        serialize_to_writer(&mut sink, values, FormatOptions::CSV, options)?;
        assert_eq!(yielded.get(), total_records);
        assert!(sink.total_bytes() > total_records);
        let observations = sink.yielded_at_writes();
        assert!(observations.len() > 2, "expected multiple incremental writes, got {observations:?}");
        assert!(
            observations[0] < total_records,
            "first sink write waited until the entire iterator was drained ({} of {total_records})",
            observations[0]
        );
        assert!(
            observations.windows(2).any(|pair| pair[0] < pair[1]),
            "iterator progress did not advance across sink writes: {observations:?}"
        );
        Ok(())
    }
}

fn temp_path(tag: &str) -> common::TempFile {
    temp_file(tag)
}

#[test]
#[cfg_attr(
    miri,
    ignore = "filesystem integration runs natively and under cargo careful; in-memory reader and writer tests are the manual Miri targets"
)]
fn append_path_creates_a_file_with_a_header() -> Result<(), Box<dyn StdError>> {
    let path = temp_path("append_new");
    let _ = std::fs::remove_file(&path);
    encode_append_path(&path, GENERATED_CITIES.clone(), FormatOptions::CSV, EmitOptions::new())?;
    let written = std::fs::read(&path)?;
    std::fs::remove_file(&path)?;
    // Nothing to resume, so this is an ordinary document.
    assert_eq!(written, GENERATED_CSV);
    Ok(())
}

#[test]
#[cfg_attr(
    miri,
    ignore = "filesystem integration runs natively and under cargo careful; in-memory reader and writer tests are the manual Miri targets"
)]
fn append_path_resumes_without_repeating_the_header() -> Result<(), Box<dyn StdError>> {
    let path = temp_path("append_resume");
    let _ = std::fs::remove_file(&path);
    encode_append_path(&path, GENERATED_CITIES.clone(), FormatOptions::CSV, EmitOptions::new())?;
    encode_append_path(&path, GENERATED_CITIES.clone(), FormatOptions::CSV, EmitOptions::new())?;
    let written = std::fs::read(&path)?;
    std::fs::remove_file(&path)?;
    assert_eq!(written, b"name,pop\nBoston,650706\nLondon,8982000\nBoston,650706\nLondon,8982000\n");
    Ok(())
}

#[test]
#[cfg_attr(
    miri,
    ignore = "filesystem integration runs natively and under cargo careful; in-memory reader and writer tests are the manual Miri targets"
)]
fn appending_in_many_runs_matches_one_run() -> Result<(), Box<dyn StdError>> {
    // Resuming is only useful if the result is indistinguishable from having
    // generated the whole document at once.
    let path = temp_path("append_equiv");
    let _ = std::fs::remove_file(&path);
    for city in GENERATED_CITIES.clone() {
        encode_append_path(&path, [city], FormatOptions::CSV, EmitOptions::new())?;
    }
    let written = std::fs::read(&path)?;
    std::fs::remove_file(&path)?;
    assert_eq!(
        written,
        encode_to_vec(GENERATED_CITIES.clone(), FormatOptions::CSV, EmitOptions::new())?
    );
    Ok(())
}

#[test]
#[cfg_attr(
    miri,
    ignore = "filesystem integration runs natively and under cargo careful; in-memory reader and writer tests are the manual Miri targets"
)]
fn appending_refuses_a_file_with_an_unterminated_final_record() -> Result<(), Box<dyn StdError>> {
    // Appending here would fuse the new first record onto the truncated one,
    // silently corrupting the document, so it is refused.
    let path = temp_path("append_unterminated");
    std::fs::write(&path, b"name,pop\nBoston,650706")?;
    let error = encode_append_path(&path, GENERATED_CITIES.clone(), FormatOptions::CSV, EmitOptions::new())
        .expect_err("truncated tail must be refused");
    let untouched = std::fs::read(&path)?;
    std::fs::remove_file(&path)?;
    assert_eq!(error.kind(), ErrorKind::UnterminatedRecord);
    assert_eq!(untouched, b"name,pop\nBoston,650706");
    Ok(())
}

#[test]
#[cfg_attr(
    miri,
    ignore = "filesystem integration runs natively and under cargo careful; in-memory reader and writer tests are the manual Miri targets"
)]
fn appending_refuses_a_bare_line_feed_tail_under_crlf() -> Result<(), Box<dyn StdError>> {
    // Under `CrLf` a record is terminated by the two-byte `\r\n`, so a lone
    // line feed leaves the last record unterminated. Checking only the final
    // byte would accept it and emit a document that mixes both endings, which
    // a strict `CrLf` parse then rejects.
    let path = temp_path("append_crlf_bare_lf");
    std::fs::write(&path, b"name,pop\r\nBoston,650706\n")?;
    let format = FormatOptions::CSV.record_ending(RecordEnding::CrLf);
    let error = encode_append_path(&path, GENERATED_CITIES.clone(), format, EmitOptions::new())
        .expect_err("a bare line feed does not terminate a CrLf record");
    let untouched = std::fs::read(&path)?;
    std::fs::remove_file(&path)?;
    assert_eq!(error.kind(), ErrorKind::UnterminatedRecord);
    assert_eq!(untouched, b"name,pop\r\nBoston,650706\n");
    Ok(())
}

#[test]
#[cfg_attr(
    miri,
    ignore = "filesystem integration runs natively and under cargo careful; in-memory reader and writer tests are the manual Miri targets"
)]
fn appending_resumes_a_crlf_terminated_file() -> Result<(), Box<dyn StdError>> {
    // The counterpart to the test above: a genuine `\r\n` tail is terminated,
    // so the append proceeds and does not repeat the header.
    let path = temp_path("append_crlf_terminated");
    std::fs::write(&path, b"name,pop\r\nBoston,650706\r\n")?;
    let format = FormatOptions::CSV.record_ending(RecordEnding::CrLf);
    encode_append_path(&path, GENERATED_CITIES.clone(), format, EmitOptions::new())?;
    let written = std::fs::read(&path)?;
    std::fs::remove_file(&path)?;
    assert!(written.starts_with(b"name,pop\r\nBoston,650706\r\n"));
    assert_eq!(
        written.windows(8).filter(|w| *w == b"name,pop").count(),
        1,
        "the header was repeated"
    );
    Ok(())
}

#[test]
#[cfg_attr(
    miri,
    ignore = "filesystem integration runs natively and under cargo careful; in-memory reader and writer tests are the manual Miri targets"
)]
fn appending_to_a_single_byte_file_is_refused_under_crlf() -> Result<(), Box<dyn StdError>> {
    // A one-byte file is shorter than a `CrLf` terminator, so it cannot end
    // with one. Reading two bytes must not seek before the start of the file.
    let path = temp_path("append_crlf_one_byte");
    std::fs::write(&path, b"x")?;
    let format = FormatOptions::CSV.record_ending(RecordEnding::CrLf);
    let error = encode_append_path(&path, GENERATED_CITIES.clone(), format, EmitOptions::new())
        .expect_err("a one-byte file cannot end with a CrLf terminator");
    std::fs::remove_file(&path)?;
    assert_eq!(error.kind(), ErrorKind::UnterminatedRecord);
    Ok(())
}

#[test]
#[cfg_attr(
    miri,
    ignore = "filesystem integration runs natively and under cargo careful; in-memory reader and writer tests are the manual Miri targets"
)]
fn appending_to_a_bom_only_file_writes_a_header_without_a_second_mark() -> Result<(), Box<dyn StdError>> {
    // A file holding nothing but a byte-order mark is a started document with
    // no records in it: the mark must not be repeated, but the header it never
    // got still belongs there.
    let path = temp_path("append_bom_only");
    std::fs::write(&path, b"\xEF\xBB\xBF")?;
    let format = FormatOptions::CSV.write_bom(WriteBom::Emit);
    encode_append_path(&path, GENERATED_CITIES.clone(), format, EmitOptions::new())?;
    let written = std::fs::read(&path)?;
    std::fs::remove_file(&path)?;
    let mut expected = b"\xEF\xBB\xBF".to_vec();
    expected.extend_from_slice(GENERATED_CSV);
    assert_eq!(written, expected);
    Ok(())
}

#[test]
#[cfg_attr(
    miri,
    ignore = "filesystem integration runs natively and under cargo careful; in-memory reader and writer tests are the manual Miri targets"
)]
fn appending_to_an_empty_file_writes_a_header() -> Result<(), Box<dyn StdError>> {
    // An empty file has no unterminated record, so it starts a document.
    let path = temp_path("append_empty");
    std::fs::write(&path, b"")?;
    encode_append_path(&path, GENERATED_CITIES.clone(), FormatOptions::CSV, EmitOptions::new())?;
    let written = std::fs::read(&path)?;
    std::fs::remove_file(&path)?;
    assert_eq!(written, GENERATED_CSV);
    Ok(())
}

#[test]
#[cfg_attr(
    miri,
    ignore = "filesystem integration runs natively and under cargo careful; in-memory reader and writer tests are the manual Miri targets"
)]
fn appending_does_not_repeat_the_byte_order_mark() -> Result<(), Box<dyn StdError>> {
    // A BOM belongs at the start of a document, never in the middle of one.
    let path = temp_path("append_bom");
    let _ = std::fs::remove_file(&path);
    let format = FormatOptions::CSV.write_bom(WriteBom::Emit);
    encode_append_path(&path, GENERATED_CITIES.clone(), format, EmitOptions::new())?;
    encode_append_path(&path, GENERATED_CITIES.clone(), format, EmitOptions::new())?;
    let written = std::fs::read(&path)?;
    std::fs::remove_file(&path)?;
    assert!(written.starts_with(b"\xEF\xBB\xBF"));
    assert!(
        !written[3..].windows(3).any(|w| w == b"\xEF\xBB\xBF"),
        "a second byte-order mark was written mid-document"
    );
    Ok(())
}

#[test]
#[cfg_attr(
    miri,
    ignore = "filesystem integration runs natively and under cargo careful; in-memory reader and writer tests are the manual Miri targets"
)]
fn appending_honors_a_configured_record_ending() -> Result<(), Box<dyn StdError>> {
    // The terminator check has to use the configured ending, not a hard-coded
    // newline, or CRLF documents would be rejected or corrupted.
    let path = temp_path("append_crlf");
    let _ = std::fs::remove_file(&path);
    let format = FormatOptions::CSV.record_ending(RecordEnding::CrLf);
    let options = EmitOptions::new().headers(coseva::config::WriteHeaders::None);
    encode_append_path(&path, GENERATED_CITIES.clone(), format, options)?;
    encode_append_path(&path, GENERATED_CITIES.clone(), format, options)?;
    let written = std::fs::read(&path)?;
    std::fs::remove_file(&path)?;
    assert_eq!(written, b"Boston,650706\r\nLondon,8982000\r\nBoston,650706\r\nLondon,8982000\r\n");
    Ok(())
}

#[test]
#[cfg_attr(
    miri,
    ignore = "filesystem integration runs natively and under cargo careful; in-memory reader and writer tests are the manual Miri targets"
)]
fn an_appended_document_reparses_to_the_original_records() -> Result<(), Box<dyn StdError>> {
    let path = temp_path("append_roundtrip");
    let _ = std::fs::remove_file(&path);
    encode_append_path(&path, GENERATED_CITIES.clone(), FormatOptions::CSV, EmitOptions::new())?;
    encode_append_path(&path, GENERATED_CITIES.clone(), FormatOptions::CSV, EmitOptions::new())?;
    let written = std::fs::read(&path)?;
    std::fs::remove_file(&path)?;

    // The header is consumed by the default policy, so only data records
    // remain: the second run must not have injected another header row.
    let mut parser = SliceReader::<Csv>::new(&written, ParseOptions::new()).expect("parser");
    let mut names = Vec::new();
    while let Some(mut line) = parser.next_line()? {
        let record = line.record()?;
        names.push(record.get_str(0)?.expect("a name field").to_string());
    }
    assert_eq!(names, ["Boston", "London", "Boston", "London"]);
    Ok(())
}

/// Ten cities, enough to span several parts at small size bounds.
fn many_cities() -> Vec<GeneratedCity> {
    (0..10)
        .map(|i| GeneratedCity {
            name: "Boston",
            pop: 1_000 + i,
        })
        .collect()
}

fn segment_namer(directory: &common::TempDir) -> impl FnMut(usize) -> std::path::PathBuf + '_ {
    move |index| directory.path().join(format!("{index}.csv"))
}

fn read_and_remove(paths: &[std::path::PathBuf]) -> Result<Vec<Vec<u8>>, Box<dyn StdError>> {
    let mut contents = Vec::new();
    for path in paths {
        contents.push(std::fs::read(path)?);
        std::fs::remove_file(path)?;
    }
    Ok(contents)
}

#[test]
#[cfg_attr(
    miri,
    ignore = "filesystem integration runs natively and under cargo careful; in-memory reader and writer tests are the manual Miri targets"
)]
fn segments_split_on_the_size_bound() -> Result<(), Box<dyn StdError>> {
    let directory = common::temp_dir("seg_split").expect("temporary directory");
    let paths = encode_to_segments(64, many_cities(), FormatOptions::CSV, EmitOptions::new(), segment_namer(&directory))?;
    let contents = read_and_remove(&paths)?;
    assert!(paths.len() > 1, "ten records must not fit in one 64-byte part");
    for part in &contents {
        assert!(part.len() <= 64, "part exceeded the size bound: {} bytes", part.len());
    }
    Ok(())
}

#[test]
#[cfg_attr(
    miri,
    ignore = "filesystem integration runs natively and under cargo careful; in-memory reader and writer tests are the manual Miri targets"
)]
fn every_segment_repeats_the_header() -> Result<(), Box<dyn StdError>> {
    let directory = common::temp_dir("seg_header").expect("temporary directory");
    // Each part has to stand alone, which means carrying its own header.
    let paths = encode_to_segments(64, many_cities(), FormatOptions::CSV, EmitOptions::new(), segment_namer(&directory))?;
    let contents = read_and_remove(&paths)?;
    for part in &contents {
        assert!(part.starts_with(b"name,pop\n"), "part lost its header");
    }
    Ok(())
}

#[test]
#[cfg_attr(
    miri,
    ignore = "filesystem integration runs natively and under cargo careful; in-memory reader and writer tests are the manual Miri targets"
)]
fn segments_concatenate_to_the_whole_document() -> Result<(), Box<dyn StdError>> {
    let directory = common::temp_dir("seg_concat").expect("temporary directory");
    // Dropping each part's header must recover exactly the one-file document.
    let paths = encode_to_segments(64, many_cities(), FormatOptions::CSV, EmitOptions::new(), segment_namer(&directory))?;
    let contents = read_and_remove(&paths)?;

    let mut rejoined = b"name,pop\n".to_vec();
    for part in &contents {
        rejoined.extend_from_slice(&part["name,pop\n".len()..]);
    }
    assert_eq!(rejoined, encode_to_vec(many_cities(), FormatOptions::CSV, EmitOptions::new())?);
    Ok(())
}

#[test]
#[cfg_attr(
    miri,
    ignore = "filesystem integration runs natively and under cargo careful; in-memory reader and writer tests are the manual Miri targets"
)]
fn each_segment_parses_on_its_own() -> Result<(), Box<dyn StdError>> {
    let directory = common::temp_dir("seg_parse").expect("temporary directory");
    let paths = encode_to_segments(64, many_cities(), FormatOptions::CSV, EmitOptions::new(), segment_namer(&directory))?;
    let contents = read_and_remove(&paths)?;

    let mut populations = Vec::new();
    for part in &contents {
        let mut parser = SliceReader::<Csv>::new(part, ParseOptions::new()).expect("parser");
        while let Some(mut line) = parser.next_line()? {
            let record = line.record()?;
            populations.push(record.get_str(1)?.expect("a pop field").to_string());
        }
    }
    let expected: Vec<String> = many_cities().iter().map(|c| c.pop.to_string()).collect();
    assert_eq!(populations, expected);
    Ok(())
}

#[test]
#[cfg_attr(
    miri,
    ignore = "filesystem integration runs natively and under cargo careful; in-memory reader and writer tests are the manual Miri targets"
)]
fn a_generous_bound_produces_a_single_segment() -> Result<(), Box<dyn StdError>> {
    let directory = common::temp_dir("seg_single").expect("temporary directory");
    let paths = encode_to_segments(
        1 << 20,
        many_cities(),
        FormatOptions::CSV,
        EmitOptions::new(),
        segment_namer(&directory),
    )?;
    let contents = read_and_remove(&paths)?;
    assert_eq!(paths.len(), 1);
    assert_eq!(contents[0], encode_to_vec(many_cities(), FormatOptions::CSV, EmitOptions::new())?);
    Ok(())
}

#[test]
#[cfg_attr(
    miri,
    ignore = "filesystem integration runs natively and under cargo careful; in-memory reader and writer tests are the manual Miri targets"
)]
fn a_record_larger_than_the_bound_gets_its_own_oversized_segment() -> Result<(), Box<dyn StdError>> {
    let directory = common::temp_dir("seg_oversized").expect("temporary directory");
    // Splitting a record would corrupt it, so the bound yields instead. Each
    // part must still hold exactly one record.
    let paths = encode_to_segments(1, many_cities(), FormatOptions::CSV, EmitOptions::new(), segment_namer(&directory))?;
    let contents = read_and_remove(&paths)?;
    assert_eq!(paths.len(), many_cities().len());
    for (part, city) in contents.iter().zip(many_cities()) {
        // Header plus exactly one record, and nothing else.
        assert_eq!(part, &format!("name,pop\nBoston,{}\n", city.pop).into_bytes());
    }
    Ok(())
}

#[test]
#[cfg_attr(
    miri,
    ignore = "filesystem integration runs natively and under cargo careful; in-memory reader and writer tests are the manual Miri targets"
)]
fn an_empty_iterator_produces_one_header_only_segment() -> Result<(), Box<dyn StdError>> {
    let directory = common::temp_dir("seg_empty").expect("temporary directory");
    let paths = encode_to_segments(
        64,
        Vec::<GeneratedCity>::new(),
        FormatOptions::CSV,
        EmitOptions::new(),
        segment_namer(&directory),
    )?;
    let contents = read_and_remove(&paths)?;
    assert_eq!(paths.len(), 1);
    assert_eq!(contents[0], b"name,pop\n");
    Ok(())
}

#[test]
#[cfg_attr(
    miri,
    ignore = "filesystem integration runs natively and under cargo careful; in-memory reader and writer tests are the manual Miri targets"
)]
fn segments_can_omit_headers() -> Result<(), Box<dyn StdError>> {
    let directory = common::temp_dir("seg_noheader").expect("temporary directory");
    let paths = encode_to_segments(
        64,
        many_cities(),
        FormatOptions::CSV,
        EmitOptions::new().headers(coseva::config::WriteHeaders::None),
        segment_namer(&directory),
    )?;
    let contents = read_and_remove(&paths)?;
    for part in &contents {
        assert!(!part.starts_with(b"name,pop"));
    }
    Ok(())
}

#[test]
#[cfg_attr(
    miri,
    ignore = "filesystem integration runs natively and under cargo careful; in-memory reader and writer tests are the manual Miri targets"
)]
fn every_segment_repeats_the_byte_order_mark() -> Result<(), Box<dyn StdError>> {
    let directory = common::temp_dir("seg_bom").expect("temporary directory");
    // A part that is a standalone document needs its own mark, so a consumer
    // reading only part three still detects the encoding.
    let paths = encode_to_segments(
        80,
        many_cities(),
        FormatOptions::CSV.write_bom(WriteBom::Emit),
        EmitOptions::new(),
        segment_namer(&directory),
    )?;
    let contents = read_and_remove(&paths)?;
    assert!(paths.len() > 1);
    for part in &contents {
        assert!(part.starts_with(b"\xEF\xBB\xBFname,pop\n"));
    }
    Ok(())
}

#[test]
#[cfg_attr(
    miri,
    ignore = "filesystem integration runs natively and under cargo careful; in-memory reader and writer tests are the manual Miri targets"
)]
fn a_zero_segment_size_is_rejected() {
    let directory = common::temp_dir("seg_zero").expect("temporary directory");
    let error = encode_to_segments(0, many_cities(), FormatOptions::CSV, EmitOptions::new(), segment_namer(&directory))
        .expect_err("a zero bound cannot be satisfied");
    assert_eq!(error.kind(), ErrorKind::Configuration);
}

#[test]
#[cfg_attr(
    miri,
    ignore = "filesystem integration runs natively and under cargo careful; in-memory reader and writer tests are the manual Miri targets"
)]
fn segments_honor_a_configured_format() -> Result<(), Box<dyn StdError>> {
    let directory = common::temp_dir("seg_tsv").expect("temporary directory");
    let paths = encode_to_segments(64, many_cities(), FormatOptions::TSV, EmitOptions::new(), segment_namer(&directory))?;
    let contents = read_and_remove(&paths)?;
    for part in &contents {
        assert!(part.starts_with(b"name\tpop\n"));
    }
    Ok(())
}

#[test]
#[cfg_attr(
    miri,
    ignore = "filesystem integration runs natively and under cargo careful; in-memory reader and writer tests are the manual Miri targets"
)]
fn segments_with_fill_in_memory_parts_as_files_would() -> Result<(), Box<dyn StdError>> {
    let directory = common::temp_dir("seg_with").expect("temporary directory");
    for format in [FormatOptions::CSV, FormatOptions::TSV.write_bom(WriteBom::Emit)] {
        let paths = encode_to_segments(64, many_cities(), format, EmitOptions::new(), segment_namer(&directory))?;
        let files = read_and_remove(&paths)?;

        // One spare slot shows no part is opened beyond those written.
        let mut parts = vec![Vec::new(); files.len() + 1];
        let mut opened = Vec::new();
        let mut slots = parts.iter_mut();
        let count = encode_to_segments_with(64, many_cities(), format, EmitOptions::new(), |index| {
            opened.push(index);
            slots.next().ok_or_else(|| std::io::Error::other("out of parts"))
        })?;

        assert_eq!(count, files.len());
        assert_eq!(opened, (0..count).collect::<Vec<_>>());
        assert_eq!(parts.pop(), Some(Vec::new()));
        assert_eq!(parts, files);
    }
    Ok(())
}

#[test]
fn segments_with_report_a_failing_opener_or_part() {
    let denied = ErrorKind::Io(std::io::ErrorKind::PermissionDenied);

    let mut first = Vec::new();
    let mut slot = Some(&mut first);
    let error = encode_to_segments_with(64, many_cities(), FormatOptions::CSV, EmitOptions::new(), |_| {
        slot.take()
            .ok_or_else(|| std::io::Error::new(std::io::ErrorKind::PermissionDenied, "no second part"))
    })
    .expect_err("ten records need a second part");
    assert_eq!(error.kind(), denied);
    assert!(first.starts_with(b"name,pop\nBoston,1000\n"));

    let error = encode_to_segments_with(64, many_cities(), FormatOptions::CSV, EmitOptions::new(), |_| {
        Ok(FailingSink::new().fail_after_bytes(0, std::io::ErrorKind::PermissionDenied))
    })
    .expect_err("every part refuses its writes");
    assert_eq!(error.kind(), denied);

    // Each finished part is flushed, verifying that sink flush errors propagate.
    let error = encode_to_segments_with(1 << 20, many_cities(), FormatOptions::CSV, EmitOptions::new(), |_| {
        Ok(FailingSink::new().fail_flush(std::io::ErrorKind::PermissionDenied))
    })
    .expect_err("the only part refuses its flush");
    assert_eq!(error.kind(), denied);
}

#[test]
fn append_writer_resumes_an_in_memory_document() -> Result<(), Box<dyn StdError>> {
    let twice = || GENERATED_CITIES.iter().chain(&GENERATED_CITIES).cloned();
    for format in [FormatOptions::CSV, FormatOptions::TSV.write_bom(WriteBom::Emit)] {
        let mut document = Cursor::new(Vec::new());
        encode_append_writer(&mut document, GENERATED_CITIES.clone(), format, EmitOptions::new())?;
        encode_append_writer(&mut document, GENERATED_CITIES.clone(), format, EmitOptions::new())?;
        // Resuming must be indistinguishable from one whole-document run.
        assert_eq!(document.into_inner(), encode_to_vec(twice(), format, EmitOptions::new())?);
    }
    Ok(())
}

#[test]
fn append_writer_reports_a_failing_or_unterminated_stream() {
    let unwritable = FailingSink::with_bytes(GENERATED_CSV.to_vec()).fail_after_bytes(0, std::io::ErrorKind::PermissionDenied);
    let error = encode_append_writer(unwritable, GENERATED_CITIES.clone(), FormatOptions::CSV, EmitOptions::new())
        .expect_err("the stream refuses every write");
    assert_eq!(error.kind(), ErrorKind::Io(std::io::ErrorKind::PermissionDenied));

    let mut truncated = Cursor::new(b"name,pop\nBoston".to_vec());
    let error = encode_append_writer(&mut truncated, GENERATED_CITIES.clone(), FormatOptions::CSV, EmitOptions::new())
        .expect_err("the document ends inside a record");
    assert_eq!(error.kind(), ErrorKind::UnterminatedRecord);
    assert_eq!(truncated.into_inner(), b"name,pop\nBoston");
}

/// Names a subset of the file's columns, and in a non-contiguous order, so
/// resolving it against the header yields a mapping rather than the identity.
#[derive(Debug, CsvDecode)]
struct Subset {
    left: String,
    count: u32,
}

/// A subset decode reads through the same vectorized parser as a full one, so
/// the record ending must already be trimmed by the time the mapping selects
/// its columns.
#[test]
fn a_subset_decode_trims_crlf_record_endings() -> Result<(), Box<dyn StdError>> {
    let mut parser = SliceReader::with_options(
        "left,middle,count\r\nplain,ignored,1\r\nsecond,ignored,2\r\n",
        FormatOptions::CSV,
        ParseOptions::new().headers(Headers::FirstRecord),
    )?;

    let mut seen = Vec::new();
    while let Some(mut line) = parser.next_line()? {
        let row: Subset = line.decoded()?;
        seen.push((row.left, row.count));
    }
    assert_eq!(
        seen,
        [("plain".to_owned(), 1), ("second".to_owned(), 2)],
        "a trailing CR must not survive into the selected field",
    );
    Ok(())
}

/// A second decode view of a poisoned line replays the original parse failure
/// consistently on the typed decode path.
#[test]
fn a_second_view_of_a_poisoned_line_replays_the_original_failure_on_the_decode_path() -> Result<(), Box<dyn StdError>> {
    let mut parser = SliceReader::with_options(
        b"left,middle,count\nplain,ignored,1\n\"unterminated",
        FormatOptions::CSV,
        ParseOptions::new().headers(Headers::FirstRecord),
    )?;

    let mut line = parser.next_line()?.expect("the first, well-formed record");
    let row: Subset = line.decoded()?;
    assert_eq!(row.left, "plain");

    let mut line = parser.next_line()?.expect("the unterminated record");
    let first = line.decoded::<Subset>().expect_err("the quoted field is never closed");
    assert_eq!(first.kind(), ErrorKind::UnterminatedQuotedField);
    let again = line
        .decoded::<Subset>()
        .expect_err("a second view of the same poisoned line replays the original failure");
    assert_eq!(again.kind(), ErrorKind::UnterminatedQuotedField);
    assert_eq!(again.location(), first.location());
    Ok(())
}

/// Names the file's columns in declaration order, so it decodes through the
/// fused path.
#[derive(Debug, Default, CsvDecode)]
struct Fused {
    left: String,
    count: u32,
}

/// A fused decode that fails must still report where it failed. The fused
/// in-place path attributes the error itself, separately from the by-value one.
#[test]
fn a_failing_fused_decode_into_is_located() -> Result<(), Box<dyn StdError>> {
    let mut parser = SliceReader::with_options(
        b"left,count\nplain,1\nplain,notanumber\n",
        FormatOptions::CSV,
        ParseOptions::new().headers(Headers::FirstRecord),
    )?;

    let mut value = Fused::default();
    let mut line = parser.next_line()?.expect("the first record");
    line.decode_into(&mut value)?;
    assert_eq!(value.count, 1);

    let mut line = parser.next_line()?.expect("the malformed record");
    let error = line.decode_into(&mut value).expect_err("`notanumber` is not a u32");
    assert_eq!(error.location().record, 2, "{error}");
    Ok(())
}

#[derive(CsvDecode, CsvEncode, Clone, Debug, PartialEq)]
#[csv(rename_all = "PascalCase")]
struct PascalCity {
    city_name: String,
    total_population: u64,
    #[csv(rename = "ZIP")]
    zip_code: String,
}

/// `rename_all` supplies the column name every field would otherwise take
/// from its own identifier, and an explicit `rename` still wins over it.
#[test]
fn rename_all_names_the_columns_and_rename_overrides_it() -> Result<(), Box<dyn StdError>> {
    let mut parser = SliceReader::with_options(
        b"CityName,TotalPopulation,ZIP\nBoston,650706,02108\n",
        FormatOptions::CSV,
        ParseOptions::new(),
    )?;
    let cities: Vec<PascalCity> = parser.decoded_records().collect::<Result<_, _>>()?;
    assert_eq!(
        cities,
        [PascalCity {
            city_name: "Boston".to_owned(),
            total_population: 650_706,
            zip_code: "02108".to_owned(),
        }]
    );
    Ok(())
}

/// Encoding uses the same names, so a document round-trips through the pair.
#[test]
fn rename_all_round_trips_through_encode() -> Result<(), Box<dyn StdError>> {
    let original = PascalCity {
        city_name: "Denver".to_owned(),
        total_population: 715_522,
        zip_code: "80202".to_owned(),
    };
    let encoded = encode_to_vec([original.clone()], FormatOptions::CSV, EmitOptions::new())?;
    assert_eq!(
        core::str::from_utf8(&encoded)?,
        "CityName,TotalPopulation,ZIP\nDenver,715522,80202\n"
    );

    let mut parser = SliceReader::with_options(&encoded, FormatOptions::CSV, ParseOptions::new())?;
    let decoded: Vec<PascalCity> = parser.decoded_records().collect::<Result<_, _>>()?;
    assert_eq!(decoded, [original]);
    Ok(())
}

/// The field identifier no longer names a column once `rename_all` applies.
#[test]
fn the_unrenamed_header_no_longer_binds() -> Result<(), Box<dyn StdError>> {
    let mut parser = SliceReader::with_options(
        b"city_name,total_population,ZIP\nBoston,650706,02108\n",
        FormatOptions::CSV,
        ParseOptions::new(),
    )?;
    let result: Result<Vec<PascalCity>, _> = parser.decoded_records().collect();
    let error = result.expect_err("`city_name` is not a column of this type");
    assert_eq!(error.kind(), ErrorKind::MissingHeader);
    Ok(())
}

#[derive(CsvDecode, Debug, PartialEq)]
#[csv(rename_all = "kebab-case")]
struct KebabRow {
    first_name: String,
    last_name: String,
}

/// Each rule is checked against Serde's spelling in the macro crate's unit
/// tests; this confirms one of them survives the whole decode path.
#[test]
fn kebab_case_headers_bind() -> Result<(), Box<dyn StdError>> {
    let mut parser = SliceReader::with_options(b"first-name,last-name\nAda,Lovelace\n", FormatOptions::CSV, ParseOptions::new())?;
    let rows: Vec<KebabRow> = parser.decoded_records().collect::<Result<_, _>>()?;
    assert_eq!(
        rows,
        [KebabRow {
            first_name: "Ada".to_owned(),
            last_name: "Lovelace".to_owned(),
        }]
    );
    Ok(())
}

#[derive(CsvDecode, Debug, PartialEq)]
struct AliasedCity {
    #[csv(alias = "town", alias = "municipality")]
    city: String,
    #[csv(rename = "pop", alias = "population")]
    people: u64,
}

/// Each alias binds the column its field would otherwise miss.
#[test]
fn an_alias_binds_a_column_the_primary_name_misses() -> Result<(), Box<dyn StdError>> {
    for header in ["town,population", "municipality,population"] {
        let input = format!("{header}\nBoston,650706\n");
        let mut parser = SliceReader::with_options(input.as_bytes(), FormatOptions::CSV, ParseOptions::new())?;
        let cities: Vec<AliasedCity> = parser.decoded_records().collect::<Result<_, _>>()?;
        assert_eq!(
            cities,
            [AliasedCity {
                city: "Boston".to_owned(),
                people: 650_706,
            }]
        );
    }
    Ok(())
}

/// Aliases add spellings rather than replacing the primary one.
#[test]
fn the_primary_name_still_binds_alongside_aliases() -> Result<(), Box<dyn StdError>> {
    let mut parser = SliceReader::with_options(b"city,pop\nDenver,715522\n", FormatOptions::CSV, ParseOptions::new())?;
    let cities: Vec<AliasedCity> = parser.decoded_records().collect::<Result<_, _>>()?;
    assert_eq!(
        cities,
        [AliasedCity {
            city: "Denver".to_owned(),
            people: 715_522,
        }]
    );
    Ok(())
}

/// A document naming one field twice is ambiguous, whichever spellings it used.
#[test]
fn multiple_headers_matching_one_field_through_aliases_are_duplicates() {
    for header in ["city,town,pop", "town,municipality,pop"] {
        let input = format!("{header}\nBoston,Boston,650706\n");
        let mut parser = SliceReader::with_options(input.as_bytes(), FormatOptions::CSV, ParseOptions::new()).unwrap();
        let error = parser.decoded_records::<AliasedCity>().next().unwrap().unwrap_err();
        assert_eq!(error.kind(), ErrorKind::DuplicateHeader);
        assert_eq!(error.field_name(), Some("city"));
    }
}

/// Two types sharing a field-name list keep their own mappings, even though
/// the cached mapping is keyed by that list's address.
#[test]
fn types_sharing_field_names_do_not_share_a_mapping() -> Result<(), Box<dyn StdError>> {
    #[derive(CsvDecode, Debug, PartialEq)]
    struct ByAlias {
        #[csv(alias = "town")]
        city: String,
    }

    #[derive(CsvDecode, Debug, PartialEq)]
    struct ByName {
        city: String,
    }

    let mut parser = SliceReader::with_options(b"town\nBoston\nDenver\n", FormatOptions::CSV, ParseOptions::new())?;

    let first: ByAlias = parser.decoded_records().next().expect("a first record").expect("the alias to bind");
    assert_eq!(first, ByAlias { city: "Boston".to_owned() });

    // Reusing the cached mapping here would wrongly bind `town` to `city`.
    let second: Result<ByName, _> = parser.decoded_records().next().expect("a second record");
    second.expect_err("`city` to be missing from the headers");
    Ok(())
}

/// A `where` predicate naming the struct's own lifetime.
///
/// The derive erases the input's lifetimes in favor of its own row lifetime,
/// so a predicate copied verbatim would name a lifetime the generated
/// implementation never declares.
#[derive(Debug, CsvDecode)]
struct WhereClauseRow<'a, T>
where
    T: DecodeField<'a> + 'a,
{
    name: &'a str,
    value: T,
}

#[test]
fn decode_row_whose_where_clause_names_its_own_lifetime() -> Result<(), Box<dyn StdError>> {
    let mut reader = unheaded(b"Boston,42\n");
    let mut line = reader.next_line()?.expect("record");
    let record = line.record()?;
    let row: WhereClauseRow<'_, u32> = WhereClauseRow::csv_decode(&record)?;
    assert_eq!(row.name, "Boston");
    assert_eq!(row.value, 42);
    Ok(())
}
