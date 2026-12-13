// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Emitter integration tests.
//!
//! These tests cover the streaming [`IoWriter`], the in-memory [`BytesWriter`],
//! the sans-I/O [`RecordWriter`], and the whole-document encode/serialize
//! entry points.

use std::error::Error as StdError;
use std::io::{self, Cursor};
use std::num::NonZeroUsize;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::PathBuf;

use bytesbuf::mem::GlobalPool;
use coseva::config::{
    BlankRecords, EmitOptions, Escape, FieldCount, FormatOptions, Headers, InitialSpace, Nulls, ParseOptions, Quoting, ReadBom,
    RecordEnding, Recovery, Syntax, Whitespace, WriteBom,
};
use coseva::encoding::{CsvEncode, EncodeVisitor};
use coseva::format::Csv;
#[cfg(feature = "serde")]
use coseva::serde::{serialize_to_path, serialize_to_vec, serialize_to_writer};
use coseva::stream::adapters::{BytesWriter, IoWriter, SliceReader};
use coseva::stream::{RecordWriter, WriterChunks};
use coseva::{
    ByteRecord, Error, ErrorKind, TextRecord, encode_append_path, encode_to_path, encode_to_segments, encode_to_vec, encode_to_writer,
};
use coseva_macros::CsvEncode as DeriveCsvEncode;

mod common;

use common::{FailingSink, temp_file};

fn temp_path(tag: &str) -> common::TempFile {
    temp_file(tag)
}

fn finish_io<W: std::io::Write, F: coseva::format::CsvFormat>(mut writer: IoWriter<'_, W, F>) -> Result<W, Error> {
    writer.finish()?;
    Ok(writer.into_inner().expect("writer finished cleanly"))
}

fn collect_chunks<F: coseva::format::CsvFormat>(chunks: WriterChunks<'_, '_, F>, out: &mut Vec<u8>) {
    for chunk in chunks {
        out.extend_from_slice(&chunk.to_vec());
    }
}

/// A typed row encoded via the derived [`CsvEncode`] implementation.
#[derive(DeriveCsvEncode)]
struct City {
    name: String,
    population: u32,
}

/// A typed row encoded via `serde::Serialize`.
#[cfg(feature = "serde")]
#[derive(serde::Serialize)]
struct SerdeCity {
    name: String,
    population: u32,
}

#[test]
fn writer_round_trips_structural_fields() -> Result<(), Box<dyn StdError>> {
    let fields: [&[u8]; 5] = [b"plain", b"a,b", b"say \"hello\"", b"line\nbreak", b""];
    let memory = GlobalPool::new();
    let mut writer = IoWriter::with_options(Vec::new(), FormatOptions::CSV, EmitOptions::new(), &memory)?;
    writer.push(fields)?;
    let output = finish_io(writer)?;

    let mut reader = SliceReader::with_options(&output, FormatOptions::CSV, ParseOptions::new().headers(Headers::None))?;
    let mut line = reader.next_line()?.expect("missing row");
    let row = line.record()?;
    assert_eq!(row.iter().collect::<Vec<_>>(), fields);
    Ok(())
}

#[test]
fn custom_writer_round_trips_comments_and_escapes() -> Result<(), Box<dyn StdError>> {
    let format = FormatOptions::CSV
        .delimiter(b';')
        .quote(b'\'')
        .record_ending(RecordEnding::Byte(b'|'))
        .escape(Escape::Backslash(b'\\'))
        .comment(Some(b'#'));
    let fields: [&[u8]; 3] = [b"#not a comment", b"a'b", b"c\\d"];
    let memory = GlobalPool::new();
    let mut writer = IoWriter::with_options(Vec::new(), format, EmitOptions::new(), &memory)?;
    writer.push(fields)?;
    let output = finish_io(writer)?;

    let mut reader = SliceReader::with_options(&output, format, ParseOptions::new().headers(Headers::None))?;
    let mut line = reader.next_line()?.expect("missing row");
    let row = line.record()?;
    assert_eq!(row.iter().collect::<Vec<_>>(), fields);
    Ok(())
}

#[test]
#[cfg_attr(
    miri,
    ignore = "filesystem integration runs natively and under cargo careful; in-memory reader and writer tests are the manual Miri targets"
)]
fn invalid_emit_options_do_not_create_or_truncate_files() -> Result<(), Box<dyn StdError>> {
    let directory = tempfile::tempdir()?;
    let memory = GlobalPool::new();
    let options = EmitOptions::new().output_chunk_size(NonZeroUsize::new(usize::MAX).unwrap());
    for (dynamic, append) in [(false, false), (true, false), (false, true), (true, true)] {
        let path = directory.path().join(format!("dynamic-{dynamic}-append-{append}.csv"));
        for existing in [false, true] {
            if existing {
                std::fs::write(&path, b"keep,this\n")?;
            }
            let error = match (dynamic, append) {
                (false, false) => IoWriter::<_, Csv>::new_path(&path, options, &memory).unwrap_err(),
                (true, false) => IoWriter::create_path(&path, FormatOptions::CSV, options, &memory).unwrap_err(),
                (false, true) => IoWriter::<_, Csv>::new_append_path(&path, options, &memory).unwrap_err(),
                (true, true) => IoWriter::append_path(&path, FormatOptions::CSV, options, &memory).unwrap_err(),
            };
            assert_eq!(error.kind(), ErrorKind::Configuration);
            if existing {
                assert_eq!(std::fs::read(&path)?, b"keep,this\n");
            } else {
                assert!(!path.try_exists()?);
            }
        }
    }
    for existing in [false, true] {
        let path = directory.path().join("typed-append.csv");
        if existing {
            std::fs::write(&path, b"keep,this\n")?;
        }
        let error = encode_append_path(&path, std::iter::empty::<City>(), FormatOptions::CSV, options).unwrap_err();
        assert_eq!(error.kind(), ErrorKind::Configuration);
        if existing {
            assert_eq!(std::fs::read(&path)?, b"keep,this\n");
        } else {
            assert!(!path.try_exists()?);
        }
    }
    Ok(())
}

#[test]
fn invalid_append_options_are_rejected_before_opening_a_path() {
    // A path containing an interior NUL is deterministically unopenable on
    // every OS without depending on the current working directory.
    let path = "unopenable\0output.csv";
    let memory = GlobalPool::new();
    let options = EmitOptions::new().output_chunk_size(NonZeroUsize::new(usize::MAX).unwrap());
    assert_eq!(
        IoWriter::append_path(path, FormatOptions::CSV, options, &memory)
            .unwrap_err()
            .kind(),
        ErrorKind::Configuration
    );
    assert_eq!(
        IoWriter::<_, Csv>::new_append_path(path, options, &memory).unwrap_err().kind(),
        ErrorKind::Configuration
    );
    assert_eq!(
        encode_append_path(path, std::iter::empty::<City>(), FormatOptions::CSV, options)
            .unwrap_err()
            .kind(),
        ErrorKind::Configuration
    );
}

#[test]
#[cfg_attr(
    miri,
    ignore = "filesystem integration runs natively and under cargo careful; in-memory reader and writer tests are the manual Miri targets"
)]
fn emitter_static_path_constructors_match_their_dynamic_counterparts() -> Result<(), Box<dyn StdError>> {
    let static_path = temp_path("emitter_static_new_path");
    let dynamic_path = temp_path("emitter_dynamic_create_path");
    let _ = std::fs::remove_file(&static_path);
    let _ = std::fs::remove_file(&dynamic_path);
    let memory = GlobalPool::new();

    // Naming the format as a type parameter and passing it as a value must
    // produce byte-identical files, both when creating and when appending.
    {
        let mut writer = IoWriter::<_, Csv>::new_path(&static_path, EmitOptions::new(), &memory)?;
        writer.push(["Boston", "650706"])?;
        writer.push(["with, comma", "\"quoted\""])?;
        finish_io(writer)?;
    };
    {
        let mut writer = IoWriter::<_, Csv>::new_append_path(&static_path, EmitOptions::new(), &memory)?;
        writer.push(["Rome", "2800000"])?;
        finish_io(writer)?;
    };
    {
        let mut writer = IoWriter::create_path(&dynamic_path, FormatOptions::CSV, EmitOptions::new(), &memory)?;
        writer.push(["Boston", "650706"])?;
        writer.push(["with, comma", "\"quoted\""])?;
        finish_io(writer)?;
    };
    {
        let mut writer = IoWriter::append_path(&dynamic_path, FormatOptions::CSV, EmitOptions::new(), &memory)?;
        writer.push(["Rome", "2800000"])?;
        finish_io(writer)?;
    };

    let from_static = std::fs::read(&static_path)?;
    let from_dynamic = std::fs::read(&dynamic_path)?;
    std::fs::remove_file(&static_path)?;
    std::fs::remove_file(&dynamic_path)?;
    assert_eq!(from_static, b"Boston,650706\n\"with, comma\",\"\"\"quoted\"\"\"\nRome,2800000\n");
    assert_eq!(from_static, from_dynamic);
    Ok(())
}

#[cfg(feature = "serde")]
#[test]
#[cfg_attr(
    miri,
    ignore = "filesystem integration runs natively and under cargo careful; in-memory reader and writer tests are the manual Miri targets"
)]
fn emitter_append_path_resumes_without_repeating_the_header() -> Result<(), Box<dyn StdError>> {
    let path = temp_path("emitter_append_path_resume");
    let _ = std::fs::remove_file(&path);
    let memory = GlobalPool::new();

    {
        let mut writer = IoWriter::create_path(&path, FormatOptions::CSV, EmitOptions::new(), &memory)?;
        writer.push_serialized(&SerdeCity {
            name: "Berlin".to_owned(),
            population: 3_700_000,
        })?;
        finish_io(writer)?
    };
    {
        let mut writer = IoWriter::append_path(&path, FormatOptions::CSV, EmitOptions::new(), &memory)?;
        writer.push_serialized(&SerdeCity {
            name: "Rome".to_owned(),
            population: 2_800_000,
        })?;
        finish_io(writer)?
    };

    let output = std::fs::read(&path)?;
    std::fs::remove_file(&path)?;
    assert_eq!(output, b"name,population\nBerlin,3700000\nRome,2800000\n");
    Ok(())
}

#[cfg(feature = "serde")]
#[test]
#[cfg_attr(
    miri,
    ignore = "filesystem integration runs natively and under cargo careful; in-memory reader and writer tests are the manual Miri targets"
)]
fn emitter_append_path_resumes_configured_documents() -> Result<(), Box<dyn StdError>> {
    let path = temp_path("emitter_append_path_resume");
    let _ = std::fs::remove_file(&path);
    let format = FormatOptions::SEMICOLON.write_bom(WriteBom::Emit);
    let options = EmitOptions::new().output_chunk_size(NonZeroUsize::new(16).expect("non-zero"));
    let memory = GlobalPool::new();

    {
        let mut writer = IoWriter::create_path(&path, format, options, &memory)?;
        writer.push_serialized(&SerdeCity {
            name: "Paris".to_owned(),
            population: 2_100_000,
        })?;
        finish_io(writer)?
    };
    {
        let mut writer = IoWriter::append_path(&path, format, options, &memory)?;
        writer.push_serialized(&SerdeCity {
            name: "Milan".to_owned(),
            population: 1_300_000,
        })?;
        finish_io(writer)?
    };

    let output = std::fs::read(&path)?;
    std::fs::remove_file(&path)?;
    assert_eq!(output, b"\xEF\xBB\xBFname;population\nParis;2100000\nMilan;1300000\n");
    assert_eq!(output.windows(3).filter(|bytes| *bytes == b"\xEF\xBB\xBF").count(), 1);
    assert_eq!(output.windows(15).filter(|bytes| *bytes == b"name;population").count(), 1);
    Ok(())
}

#[cfg(feature = "serde")]
#[test]
#[cfg_attr(
    miri,
    ignore = "filesystem integration runs natively and under cargo careful; in-memory reader and writer tests are the manual Miri targets"
)]
fn emitter_append_path_handles_bom_only_and_three_byte_existing_files() -> Result<(), Box<dyn StdError>> {
    let memory = GlobalPool::new();
    let bom_path = temp_path("emitter_append_path_bom_only");
    std::fs::write(&bom_path, b"\xEF\xBB\xBF")?;
    let format = FormatOptions::CSV.write_bom(WriteBom::Emit);
    {
        let mut writer = IoWriter::append_path(&bom_path, format, EmitOptions::new(), &memory)?;
        writer.push_serialized(&SerdeCity {
            name: "Oslo".to_owned(),
            population: 700_000,
        })?;
        finish_io(writer)?
    };
    let bom_output = std::fs::read(&bom_path)?;
    std::fs::remove_file(&bom_path)?;
    assert_eq!(
        bom_output, b"\xEF\xBB\xBFname,population\nOslo,700000\n",
        "a BOM-only document keeps its mark and still receives a header"
    );

    let three_byte_path = temp_path("emitter_append_path_three_non_bom");
    std::fs::write(&three_byte_path, b"x\n\n")?;
    {
        let mut writer = IoWriter::append_path(&three_byte_path, FormatOptions::CSV, EmitOptions::new(), &memory)?;
        writer.push_serialized(&SerdeCity {
            name: "Riga".to_owned(),
            population: 600_000,
        })?;
        finish_io(writer)?
    };
    let three_byte_output = std::fs::read(&three_byte_path)?;
    std::fs::remove_file(&three_byte_path)?;
    assert_eq!(three_byte_output, b"x\n\nRiga,600000\n");
    Ok(())
}

#[test]
#[cfg_attr(
    miri,
    ignore = "filesystem integration runs natively and under cargo careful; in-memory reader and writer tests are the manual Miri targets"
)]
fn emitter_append_path_refuses_a_file_ending_inside_a_record() -> Result<(), Box<dyn StdError>> {
    let memory = GlobalPool::new();
    let cases: [(&str, FormatOptions, &[u8]); 2] = [
        ("open_quote", FormatOptions::CSV, b"a\n\"x\n"),
        ("escaped_terminator", FormatOptions::MYSQL, b"a\nx\\\n"),
    ];
    for (tag, format, existing) in cases {
        let path = temp_path(tag);
        std::fs::write(&path, existing)?;
        let Err(error) = IoWriter::append_path(&path, format, EmitOptions::new(), &memory) else {
            return Err(format!("{tag}: appending inside a record must be refused").into());
        };
        assert_eq!(error.kind(), ErrorKind::UnterminatedRecord, "{tag}");
        assert_eq!(std::fs::read(&path)?, existing, "{tag}");
    }
    Ok(())
}

#[test]
#[cfg_attr(
    miri,
    ignore = "filesystem integration runs natively and under cargo careful; in-memory reader and writer tests are the manual Miri targets"
)]
fn emitter_append_path_resumes_after_a_closed_multiline_field() -> Result<(), Box<dyn StdError>> {
    let memory = GlobalPool::new();
    let path = temp_path("append_closed_multiline");
    std::fs::write(&path, b"a\n\"x\ny\"\n")?;
    let mut writer = IoWriter::append_path(&path, FormatOptions::CSV, EmitOptions::new(), &memory)?;
    writer.push(["b"])?;
    finish_io(writer)?;
    assert_eq!(std::fs::read(&path)?, b"a\n\"x\ny\"\nb\n");
    Ok(())
}

#[test]
#[cfg_attr(
    miri,
    ignore = "filesystem integration runs natively and under cargo careful; in-memory reader and writer tests are the manual Miri targets"
)]
fn emitter_append_path_reports_a_file_that_does_not_parse() -> Result<(), Box<dyn StdError>> {
    let memory = GlobalPool::new();
    let path = temp_path("append_unparsable");
    std::fs::write(&path, b"a\"b\n")?;
    let Err(error) = IoWriter::append_path(&path, FormatOptions::CSV, EmitOptions::new(), &memory) else {
        return Err("a stray quote under strict syntax must be refused".into());
    };
    assert_eq!(error.kind(), ErrorKind::UnexpectedQuote);
    assert_eq!(std::fs::read(&path)?, b"a\"b\n");
    Ok(())
}

#[test]
fn emitter_append_resumes_an_in_memory_document() -> Result<(), Box<dyn StdError>> {
    // Inspecting the document leaves the cursor short of its end, so this
    // also shows the new record lands after the last one, not over it.
    let existing = b"city,pop\nBoston,650706\n";
    let memory = GlobalPool::new();

    let mut dynamic = IoWriter::append(Cursor::new(existing.to_vec()), FormatOptions::CSV, EmitOptions::new(), &memory)?;
    dynamic.push(["London", "8982000"])?;
    let dynamic = finish_io(dynamic)?.into_inner();

    let mut fixed = IoWriter::<_, Csv>::new_append(Cursor::new(existing.to_vec()), EmitOptions::new(), &memory)?;
    fixed.push(["London", "8982000"])?;
    let fixed = finish_io(fixed)?.into_inner();

    assert_eq!(dynamic, b"city,pop\nBoston,650706\nLondon,8982000\n");
    assert_eq!(fixed, dynamic);
    Ok(())
}

#[cfg(feature = "serde")]
#[test]
fn emitter_append_writes_the_preamble_only_into_an_empty_stream() -> Result<(), Box<dyn StdError>> {
    let format = FormatOptions::CSV.write_bom(WriteBom::Emit);
    let city = SerdeCity {
        name: "Oslo".to_owned(),
        population: 700_000,
    };
    let memory = GlobalPool::new();
    let mut document = Cursor::new(Vec::new());
    for _ in 0..2 {
        let mut emitter = IoWriter::append(&mut document, format, EmitOptions::new(), &memory)?;
        emitter.push_serialized(&city)?;
        emitter.finish()?;
    }
    assert_eq!(document.into_inner(), b"\xEF\xBB\xBFname,population\nOslo,700000\nOslo,700000\n");
    Ok(())
}

#[test]
fn emitter_append_refuses_an_in_memory_document_ending_inside_a_record() -> Result<(), Box<dyn StdError>> {
    let existing = b"a\n\"x\n";
    let memory = GlobalPool::new();
    let mut document = Cursor::new(existing.to_vec());
    let Err(dynamic) = IoWriter::append(&mut document, FormatOptions::CSV, EmitOptions::new(), &memory) else {
        return Err("appending inside a record must be refused".into());
    };
    let Err(fixed) = IoWriter::<_, Csv>::new_append(&mut document, EmitOptions::new(), &memory) else {
        return Err("appending inside a record must be refused".into());
    };
    assert_eq!(dynamic.kind(), ErrorKind::UnterminatedRecord);
    assert_eq!(fixed.kind(), ErrorKind::UnterminatedRecord);
    assert_eq!(document.into_inner(), existing);
    Ok(())
}

#[test]
fn emitter_append_reports_a_failing_stream() -> Result<(), Box<dyn StdError>> {
    let memory = GlobalPool::new();
    let denied = ErrorKind::Io(std::io::ErrorKind::PermissionDenied);
    let unseekable = || FailingSink::with_bytes(b"a\n".to_vec()).fail_all_seeks(std::io::ErrorKind::PermissionDenied);
    let Err(dynamic) = IoWriter::append(unseekable(), FormatOptions::CSV, EmitOptions::new(), &memory) else {
        return Err("a stream that cannot seek cannot be inspected".into());
    };
    let Err(fixed) = IoWriter::<_, Csv>::new_append(unseekable(), EmitOptions::new(), &memory) else {
        return Err("a stream that cannot seek cannot be inspected".into());
    };
    assert_eq!(dynamic.kind(), denied);
    assert_eq!(fixed.kind(), denied);

    let unwritable = FailingSink::with_bytes(b"a\n".to_vec()).fail_after_bytes(0, std::io::ErrorKind::PermissionDenied);
    let mut emitter = IoWriter::append(unwritable, FormatOptions::CSV, EmitOptions::new(), &memory)?;
    emitter.push(["b"])?;
    let error = emitter.flush().expect_err("the stream refuses every write");
    assert_eq!(error.kind(), denied);
    Ok(())
}

#[test]
fn named_dialects_round_trip_through_writers() -> Result<(), Box<dyn StdError>> {
    let memory = GlobalPool::new();
    for format in [
        FormatOptions::CSV,
        FormatOptions::TSV,
        FormatOptions::SEMICOLON,
        FormatOptions::PIPE,
        FormatOptions::BACKSLASH_CSV,
        FormatOptions::BACKSLASH_TSV,
        FormatOptions::COMMENTED_CSV,
    ] {
        let fields: [&[u8]; 3] = [b"#first", b"a|b,c;\td", b"say \"hello\" \\"];
        let mut writer = IoWriter::with_options(Vec::new(), format, EmitOptions::new(), &memory)?;
        writer.push(fields)?;
        let output = finish_io(writer)?;

        let mut reader = SliceReader::with_options(&output, format, ParseOptions::new().headers(Headers::None))?;
        let mut line = reader.next_line()?.expect("missing round-trip record");
        let record = line.record()?;
        assert_eq!(record.iter().collect::<Vec<_>>(), fields, "{format:?}");
    }
    Ok(())
}

#[test]
fn sole_empty_field_is_distinct_from_an_empty_record() -> Result<(), Error> {
    let memory = GlobalPool::new();
    let mut writer = IoWriter::with_options(Vec::new(), FormatOptions::CSV, EmitOptions::new(), &memory)?;
    writer.push([b""])?;
    assert_eq!(finish_io(writer)?, b"\"\"\n");
    Ok(())
}

#[test]
fn skipping_initial_spaces_rejects_conflicting_structural_bytes() {
    let memory = GlobalPool::new();
    for format in [
        FormatOptions::CSV.delimiter(b' ').initial_space(InitialSpace::Skip),
        FormatOptions::CSV
            .record_ending(RecordEnding::Byte(b' '))
            .initial_space(InitialSpace::Skip),
        FormatOptions::CSV
            .escape(Escape::Unquoted(b' '))
            .quoting(Quoting::Never)
            .initial_space(InitialSpace::Skip),
        FormatOptions::CSV.quote(b' ').initial_space(InitialSpace::Skip),
        #[cfg(feature = "multibyte")]
        FormatOptions::CSV.delimiter_sequence(b" |").initial_space(InitialSpace::Skip),
        #[cfg(feature = "multibyte")]
        FormatOptions::CSV.record_ending_sequence(b" |").initial_space(InitialSpace::Skip),
    ] {
        let reader = SliceReader::with_options(b"a  b\n", format, ParseOptions::new().headers(Headers::None)).unwrap_err();
        let io = IoWriter::with_options(Vec::new(), format, EmitOptions::new(), &memory).unwrap_err();
        let bytes = BytesWriter::with_options(format, EmitOptions::new(), &memory).unwrap_err();
        let records = RecordWriter::with_options(format, EmitOptions::new(), &memory).unwrap_err();
        for error in [reader, io, bytes, records] {
            assert_eq!(error.kind(), ErrorKind::Configuration, "{format:?}");
        }
    }
}

#[test]
fn unambiguous_structural_spaces_preserve_fields() -> Result<(), Box<dyn StdError>> {
    let records: &[&[&str]] = &[&["a", "", "b"], &["", "", ""], &["x", ","], &[" a", " b", " c "]];
    for format in [
        FormatOptions::CSV.delimiter(b' '),
        FormatOptions::CSV.initial_space(InitialSpace::Skip),
        FormatOptions::CSV.record_ending(RecordEnding::Byte(b' ')),
        FormatOptions::CSV.escape(Escape::Unquoted(b' ')).quoting(Quoting::Never),
        FormatOptions::CSV.quote(b' '),
        FormatOptions::CSV.escape(Escape::Backslash(b' ')).initial_space(InitialSpace::Skip),
        FormatOptions::CSV.comment(Some(b' ')).initial_space(InitialSpace::Skip),
        #[cfg(feature = "multibyte")]
        FormatOptions::CSV.delimiter_sequence(b"| ").initial_space(InitialSpace::Skip),
        #[cfg(feature = "multibyte")]
        FormatOptions::CSV.record_ending_sequence(b"| ").initial_space(InitialSpace::Skip),
    ] {
        let output = write_headerless(records, format)?;
        assert_eq!(read_headerless(&output, format)?, records, "{format:?}");
    }
    Ok(())
}

#[test]
fn a_space_quote_is_inert_when_quote_syntax_is_disabled() -> Result<(), Box<dyn StdError>> {
    let format = FormatOptions::CSV
        .quote(b' ')
        .syntax(Syntax::Compatible(Recovery::NONE))
        .quoting(Quoting::Raw)
        .initial_space(InitialSpace::Skip);
    let records: &[&[&str]] = &[&["a", "", "b"], &["", "", ""]];
    let output = write_headerless(records, format)?;
    assert_eq!(read_headerless(&output, format)?, records);
    Ok(())
}

#[test]
fn blank_skipping_rejects_a_carriage_return_delimiter_that_looks_like_crlf() -> Result<(), Box<dyn StdError>> {
    let memory = GlobalPool::new();
    let format = FormatOptions::CSV.delimiter(b'\r').blank_records(BlankRecords::Skip);
    let assert_rejected = |candidate: FormatOptions| {
        let error = IoWriter::with_options(Vec::new(), candidate, EmitOptions::new(), &memory)
            .expect_err("IoWriter should reject CR delimiter with blank skipping");
        assert_eq!(error.kind(), ErrorKind::Configuration);
        let error = SliceReader::with_options(b"\r\n", candidate, ParseOptions::new().headers(Headers::None))
            .expect_err("SliceReader should reject CR delimiter with blank skipping");
        assert_eq!(error.kind(), ErrorKind::Configuration);
    };
    assert_rejected(format);
    #[cfg(feature = "multibyte")]
    {
        assert_rejected(format.delimiter_sequence(b"\r\n"));
        assert_rejected(format.delimiter_sequence(b"\r\nX"));
    }
    for format in [
        format.record_ending(RecordEnding::Byte(b'|')),
        format.delimiter(b','),
        #[cfg(feature = "multibyte")]
        format.delimiter_sequence(b"\rX"),
        #[cfg(feature = "multibyte")]
        format.delimiter_sequence(b"\r\n").record_ending(RecordEnding::Byte(b'|')),
    ] {
        let mut writer = IoWriter::with_options(Vec::new(), format, EmitOptions::new(), &memory)?;
        writer.push(["", ""])?;
        let output = finish_io(writer)?;
        let mut reader = SliceReader::with_options(&output, format, ParseOptions::new().headers(Headers::None))?;
        let mut line = reader.next_line()?.unwrap();
        assert_eq!(line.record()?.iter().collect::<Vec<_>>(), [b"", b""]);
    }
    Ok(())
}

fn assert_configuration_rejected_by_reader_and_writers(format: FormatOptions, memory: &GlobalPool) {
    let reader = SliceReader::with_options(b"", format, ParseOptions::new().headers(Headers::None))
        .expect_err("SliceReader should reject configuration");
    let io = IoWriter::with_options(Vec::new(), format, EmitOptions::new(), memory).expect_err("IoWriter should reject configuration");
    let bytes = BytesWriter::with_options(format, EmitOptions::new(), memory).expect_err("BytesWriter should reject configuration");
    let records = RecordWriter::with_options(format, EmitOptions::new(), memory).expect_err("RecordWriter should reject configuration");
    for (constructor, error) in [
        ("SliceReader", reader),
        ("IoWriter", io),
        ("BytesWriter", bytes),
        ("RecordWriter", records),
    ] {
        assert_eq!(error.kind(), ErrorKind::Configuration, "{constructor}: {format:?}");
    }
}

#[test]
fn delimiters_that_overlap_a_bom_require_preserving_it() {
    let memory = GlobalPool::new();
    for format in [
        #[cfg(feature = "multibyte")]
        FormatOptions::CSV.delimiter_sequence(b"\xEF\xBB\xBF"),
        FormatOptions::CSV.delimiter(0xEF),
        FormatOptions::CSV.delimiter(0xBB),
        FormatOptions::CSV.delimiter(0xBF),
        #[cfg(feature = "multibyte")]
        FormatOptions::CSV.delimiter_sequence(b"\xEF\xBB"),
        #[cfg(feature = "multibyte")]
        FormatOptions::CSV.delimiter_sequence(b"\xEF\xBB\xBF|"),
        #[cfg(feature = "multibyte")]
        FormatOptions::CSV.delimiter_sequence(b"\xBB\xBF|"),
        #[cfg(feature = "multibyte")]
        FormatOptions::CSV.delimiter_sequence(b"\xBF|"),
    ] {
        for bom in [ReadBom::Detect, ReadBom::Reject] {
            assert_configuration_rejected_by_reader_and_writers(format.read_bom(bom), &memory);
        }
    }
}

#[test]
fn unambiguous_bom_delimiters_preserve_empty_fields() -> Result<(), Box<dyn StdError>> {
    let records: &[&[&str]] = &[&["", "tail"], &["", "", ""], &["last", ""]];
    for format in [
        FormatOptions::CSV.delimiter(0xEF).read_bom(ReadBom::Preserve),
        FormatOptions::CSV,
        #[cfg(feature = "multibyte")]
        FormatOptions::CSV.delimiter_sequence(b"\xEF\xBB\xBF").read_bom(ReadBom::Preserve),
        #[cfg(feature = "multibyte")]
        FormatOptions::CSV.delimiter_sequence(b"\xEF\xBB").read_bom(ReadBom::Preserve),
        #[cfg(feature = "multibyte")]
        FormatOptions::CSV.delimiter_sequence(b"\xEF\xBB\xBF|").read_bom(ReadBom::Preserve),
        #[cfg(feature = "multibyte")]
        FormatOptions::CSV.delimiter_sequence(b"\xEF|"),
        #[cfg(feature = "multibyte")]
        FormatOptions::CSV.delimiter_sequence(b"\xEF\xBB|"),
    ] {
        let output = write_headerless(records, format)?;
        assert_eq!(read_headerless(&output, format)?, records, "{format:?}");
    }
    Ok(())
}

#[test]
fn an_active_bom_quote_requires_preserving_it() {
    let memory = GlobalPool::new();
    for bom in [ReadBom::Detect, ReadBom::Reject] {
        assert_configuration_rejected_by_reader_and_writers(FormatOptions::CSV.quote(0xEF).read_bom(bom), &memory);
    }
}

#[test]
fn preserved_bom_quotes_round_trip_byte_fields() -> Result<(), Box<dyn StdError>> {
    let memory = GlobalPool::new();
    let fields: [&[u8]; 2] = [b"\xBB\xBF,", b"tail"];
    for format in [
        FormatOptions::CSV.quote(0xEF).read_bom(ReadBom::Preserve),
        FormatOptions::CSV.quote(0xEE),
        FormatOptions::CSV.quote(0xEE).read_bom(ReadBom::Reject),
    ] {
        let mut writer = BytesWriter::with_options(format, EmitOptions::new(), &memory)?;
        writer.push_slices(&fields)?;
        let output = writer.finish_vec()?;
        if format == FormatOptions::CSV.quote(0xEF).read_bom(ReadBom::Preserve) {
            assert!(output.starts_with(b"\xEF\xBB\xBF"), "{output:?}");
        }
        let mut reader = SliceReader::with_options(&output, format, ParseOptions::new().headers(Headers::None))?;
        let mut line = reader.next_line()?.unwrap();
        assert_eq!(line.record()?.iter().collect::<Vec<_>>(), fields, "{format:?}");
        assert!(reader.next_line()?.is_none());
    }
    Ok(())
}

#[test]
fn an_inactive_bom_quote_does_not_require_preserving_it() -> Result<(), Box<dyn StdError>> {
    let memory = GlobalPool::new();
    let fields: [&[u8]; 2] = [b"\xBB\xBF", b"tail"];
    for bom in [ReadBom::Detect, ReadBom::Reject] {
        let format = FormatOptions::CSV
            .quote(0xEF)
            .syntax(Syntax::Compatible(Recovery::NONE))
            .quoting(Quoting::Raw)
            .read_bom(bom);
        let mut writer = BytesWriter::with_options(format, EmitOptions::new(), &memory)?;
        writer.push_slices(&fields)?;
        let output = writer.finish_vec()?;
        let mut reader = SliceReader::with_options(&output, format, ParseOptions::new().headers(Headers::None))?;
        let mut line = reader.next_line()?.unwrap();
        assert_eq!(line.record()?.iter().collect::<Vec<_>>(), fields, "{format:?}");
    }
    Ok(())
}

#[test]
fn escaped_bom_prefixes_require_preserving_it() {
    let memory = GlobalPool::new();
    let base = FormatOptions::CSV.escape(Escape::Unquoted(0xEF)).quoting(Quoting::Never);
    for format in [
        base.delimiter(0xBB),
        base.quote(0xBB),
        base.record_ending(RecordEnding::Byte(0xBB)),
        base.comment(Some(0xBB)),
        base.quote(0xBB).syntax(Syntax::Compatible(Recovery::NONE)),
        #[cfg(feature = "multibyte")]
        base.delimiter_sequence(b"\xBB\xBF"),
        #[cfg(feature = "multibyte")]
        base.record_ending_sequence(b"\xBB\xBF"),
    ] {
        for bom in [ReadBom::Detect, ReadBom::Reject] {
            assert_configuration_rejected_by_reader_and_writers(format.read_bom(bom), &memory);
        }
    }
}

#[test]
fn unambiguous_bom_escapes_round_trip_byte_fields() -> Result<(), Box<dyn StdError>> {
    let memory = GlobalPool::new();
    let base = FormatOptions::CSV.escape(Escape::Unquoted(0xEF)).quoting(Quoting::Never);
    let fields: [&[u8]; 2] = [b"\xBB\xBF", b"tail"];
    for (format, starts_with_bom) in [
        (base.delimiter(0xBB).read_bom(ReadBom::Preserve), true),
        (base.quote(0xBB).read_bom(ReadBom::Preserve), true),
        (base.record_ending(RecordEnding::Byte(0xBB)).read_bom(ReadBom::Preserve), true),
        (base.comment(Some(0xBB)).read_bom(ReadBom::Preserve), true),
        (base, false),
        (base.read_bom(ReadBom::Reject), false),
        (base.delimiter(0xBC), false),
        (base.delimiter(0xBB).quote(0xBF).read_bom(ReadBom::Preserve), false),
        (
            base.quote(0xBB).record_ending(RecordEnding::Byte(0xBF)).read_bom(ReadBom::Preserve),
            false,
        ),
        (base.comment(Some(0xBB)).delimiter(0xBF).read_bom(ReadBom::Preserve), false),
        (
            base.delimiter(0xBB).escape(Escape::Unquoted(0xEE)).read_bom(ReadBom::Preserve),
            false,
        ),
        #[cfg(feature = "multibyte")]
        (base.delimiter_sequence(b"\xBB\xBF").read_bom(ReadBom::Preserve), true),
        #[cfg(feature = "multibyte")]
        (base.record_ending_sequence(b"\xBB\xBF").read_bom(ReadBom::Preserve), true),
    ] {
        let mut writer = BytesWriter::with_options(format, EmitOptions::new(), &memory)?;
        writer.push_slices(&fields)?;
        let output = writer.finish_vec()?;
        assert_eq!(output.starts_with(b"\xEF\xBB\xBF"), starts_with_bom, "{format:?}: {output:?}");
        let mut reader = SliceReader::with_options(&output, format, ParseOptions::new().headers(Headers::None))?;
        let mut line = reader.next_line()?.unwrap();
        assert_eq!(line.record()?.iter().collect::<Vec<_>>(), fields, "{format:?}");
        assert!(reader.next_line()?.is_none());
    }
    Ok(())
}

#[test]
fn bom_record_endings_require_preserving_it() {
    let memory = GlobalPool::new();
    for format in [
        FormatOptions::CSV.record_ending(RecordEnding::Byte(0xEF)),
        FormatOptions::CSV.record_ending(RecordEnding::Byte(0xBB)),
        FormatOptions::CSV.record_ending(RecordEnding::Byte(0xBF)),
        #[cfg(feature = "multibyte")]
        FormatOptions::CSV.record_ending_sequence(b"\xEF\xBB"),
        #[cfg(feature = "multibyte")]
        FormatOptions::CSV.record_ending_sequence(b"\xEF\xBB\xBF"),
        #[cfg(feature = "multibyte")]
        FormatOptions::CSV.record_ending_sequence(b"\xEF\xBB\xBF|"),
        #[cfg(feature = "multibyte")]
        FormatOptions::CSV.record_ending_sequence(b"\xBB\xBF|"),
        #[cfg(feature = "multibyte")]
        FormatOptions::CSV.record_ending_sequence(b"\xBF|"),
    ] {
        for bom in [ReadBom::Detect, ReadBom::Reject] {
            assert_configuration_rejected_by_reader_and_writers(format.nulls(Nulls::PostgresCsv).read_bom(bom), &memory);
        }
    }
}

#[test]
fn unambiguous_bom_record_endings_preserve_null_rows() -> Result<(), Box<dyn StdError>> {
    let memory = GlobalPool::new();
    let base = FormatOptions::CSV.nulls(Nulls::PostgresCsv);
    for (format, next, starts_with_bom) in [
        (
            base.record_ending(RecordEnding::Byte(0xEF)).read_bom(ReadBom::Preserve),
            b"\xBB\xBF".as_slice(),
            true,
        ),
        #[cfg(feature = "multibyte")]
        (
            base.record_ending_sequence(b"\xEF\xBB").read_bom(ReadBom::Preserve),
            b"\xBFtail".as_slice(),
            true,
        ),
        #[cfg(feature = "multibyte")]
        (
            base.record_ending_sequence(b"\xEF\xBB\xBF").read_bom(ReadBom::Preserve),
            b"tail".as_slice(),
            true,
        ),
        #[cfg(feature = "multibyte")]
        (
            base.record_ending_sequence(b"\xEF\xBB\xBF|").read_bom(ReadBom::Preserve),
            b"tail".as_slice(),
            true,
        ),
        (base, b"tail".as_slice(), false),
        #[cfg(feature = "multibyte")]
        (base.record_ending_sequence(b"\xEF|"), b"tail".as_slice(), false),
        #[cfg(feature = "multibyte")]
        (base.record_ending_sequence(b"\xEF\xBB|"), b"tail".as_slice(), false),
    ] {
        let fields = [None, Some(next), Some(b"".as_slice()), None];
        let mut writer = BytesWriter::with_options(format, EmitOptions::new(), &memory)?;
        for field in fields {
            writer.push_nullable([field])?;
        }
        let output = writer.finish_vec()?;
        assert_eq!(output.starts_with(b"\xEF\xBB\xBF"), starts_with_bom, "{format:?}: {output:?}");
        let mut reader = SliceReader::with_options(&output, format, ParseOptions::new().headers(Headers::None))?;
        for field in fields {
            let mut line = reader.next_line()?.unwrap();
            let record = line.record()?;
            assert_eq!(record.len(), 1);
            assert_eq!(record.is_null(0), Some(field.is_none()), "{format:?}");
            assert_eq!(record.get(0), Some(field.unwrap_or(b"")), "{format:?}");
        }
        assert!(reader.next_line()?.is_none());
    }
    Ok(())
}

#[test]
fn preserving_bom_bytes_round_trips_across_field_boundaries() -> Result<(), Box<dyn StdError>> {
    let memory = GlobalPool::new();
    let middle: &[&[u8]] = &[b"\xEF", b"\xBF"];
    let last: &[&[u8]] = &[b"\xEF\xBB", b"tail"];
    for (format, fields, starts_with_bom) in [
        (FormatOptions::CSV.delimiter(0xBB).read_bom(ReadBom::Preserve), middle, true),
        (FormatOptions::CSV.delimiter(0xBF).read_bom(ReadBom::Preserve), last, true),
        #[cfg(feature = "multibyte")]
        (
            FormatOptions::CSV.delimiter_sequence(b"\xBB\xBF").read_bom(ReadBom::Preserve),
            &[b"\xEF".as_slice(), b"tail"],
            true,
        ),
        #[cfg(feature = "multibyte")]
        (
            FormatOptions::CSV.delimiter_sequence(b"\xBB\xBF|").read_bom(ReadBom::Preserve),
            &[b"\xEF".as_slice(), b"tail"],
            true,
        ),
        #[cfg(feature = "multibyte")]
        (
            FormatOptions::CSV.delimiter_sequence(b"\xBF|").read_bom(ReadBom::Preserve),
            last,
            true,
        ),
        #[cfg(feature = "multibyte")]
        (FormatOptions::CSV.delimiter_sequence(b"\xBB|"), middle, false),
    ] {
        let mut writer = BytesWriter::with_options(format, EmitOptions::new(), &memory)?;
        writer.push_slices(fields)?;
        let output = writer.finish_vec()?;
        assert_eq!(output.starts_with(b"\xEF\xBB\xBF"), starts_with_bom, "{format:?}: {output:?}");
        let mut reader = SliceReader::with_options(&output, format, ParseOptions::new().headers(Headers::None))?;
        let mut line = reader.next_line()?.unwrap();
        assert_eq!(line.record()?.iter().collect::<Vec<_>>(), fields, "{format:?}");
        assert!(reader.next_line()?.is_none());
    }
    Ok(())
}

#[test]
fn preserving_bom_bytes_round_trips_across_record_boundaries() -> Result<(), Box<dyn StdError>> {
    let memory = GlobalPool::new();
    for (format, first, second) in [
        (
            FormatOptions::CSV.record_ending(RecordEnding::Byte(0xBB)),
            b"\xEF".as_slice(),
            b"\xBF".as_slice(),
        ),
        (
            FormatOptions::CSV.record_ending(RecordEnding::Byte(0xBF)),
            b"\xEF\xBB".as_slice(),
            b"tail".as_slice(),
        ),
        #[cfg(feature = "multibyte")]
        (
            FormatOptions::CSV.record_ending_sequence(b"\xBB\xBF|"),
            b"\xEF".as_slice(),
            b"tail".as_slice(),
        ),
        #[cfg(feature = "multibyte")]
        (
            FormatOptions::CSV.record_ending_sequence(b"\xBF|"),
            b"\xEF\xBB".as_slice(),
            b"tail".as_slice(),
        ),
    ] {
        let format = format.read_bom(ReadBom::Preserve);
        let mut writer = BytesWriter::with_options(format, EmitOptions::new(), &memory)?;
        for field in [first, second] {
            writer.push_slices(&[field])?;
        }
        let output = writer.finish_vec()?;
        assert!(output.starts_with(b"\xEF\xBB\xBF"), "{format:?}: {output:?}");
        let mut reader = SliceReader::with_options(&output, format, ParseOptions::new().headers(Headers::None))?;
        for field in [first, second] {
            let mut line = reader.next_line()?.unwrap();
            let record = line.record()?;
            assert_eq!(record.len(), 1);
            assert_eq!(record.get(0), Some(field), "{format:?}");
        }
        assert!(reader.next_line()?.is_none());
    }
    Ok(())
}

#[test]
fn escaping_later_bom_bytes_requires_preserving_them() {
    let memory = GlobalPool::new();
    for format in [
        FormatOptions::CSV.escape(Escape::Unquoted(0xBB)).quote(0xBF),
        FormatOptions::CSV.escape(Escape::Unquoted(0xBF)),
    ] {
        for bom in [ReadBom::Detect, ReadBom::Reject] {
            let format = format.quoting(Quoting::Never).read_bom(bom);
            let reader = SliceReader::with_options(b"", format, ParseOptions::new().headers(Headers::None)).unwrap_err();
            let writer = BytesWriter::with_options(format, EmitOptions::new(), &memory).unwrap_err();
            for error in [reader, writer] {
                assert_eq!(error.kind(), ErrorKind::Configuration, "{format:?}");
            }
        }
    }
}

#[test]
fn unambiguous_later_bom_escapes_round_trip_byte_fields() -> Result<(), Box<dyn StdError>> {
    let memory = GlobalPool::new();
    for (format, field, starts_with_bom) in [
        (
            FormatOptions::CSV
                .escape(Escape::Unquoted(0xBB))
                .quote(0xBF)
                .read_bom(ReadBom::Preserve),
            b"\xEF\xBF".as_slice(),
            true,
        ),
        (
            FormatOptions::CSV.escape(Escape::Unquoted(0xBF)).read_bom(ReadBom::Preserve),
            b"\xEF\xBB,".as_slice(),
            true,
        ),
        (FormatOptions::CSV.escape(Escape::Unquoted(0xBB)), b"\xEF\xBF".as_slice(), false),
        (
            FormatOptions::CSV.escape(Escape::Unquoted(0xBF)).quote(0xBB),
            b"\xEF\xBB,".as_slice(),
            false,
        ),
        (
            FormatOptions::CSV.escape(Escape::Unquoted(0xBF)).comment(Some(0xEF)),
            b"\xEF\xBB,".as_slice(),
            false,
        ),
    ] {
        let format = format.quoting(Quoting::Never);
        let mut writer = BytesWriter::with_options(format, EmitOptions::new(), &memory)?;
        writer.push_slices(&[field])?;
        let output = writer.finish_vec()?;
        assert_eq!(output.starts_with(b"\xEF\xBB\xBF"), starts_with_bom, "{format:?}: {output:?}");
        let mut reader = SliceReader::with_options(&output, format, ParseOptions::new().headers(Headers::None))?;
        let mut line = reader.next_line()?.unwrap();
        let record = line.record()?;
        assert_eq!(record.len(), 1);
        assert_eq!(record.get(0), Some(field), "{format:?}");
    }
    Ok(())
}

#[test]
fn appending_preserves_required_bom_policy_and_first_record_width() -> Result<(), Box<dyn StdError>> {
    let memory = GlobalPool::new();
    for format in [
        FormatOptions::CSV.quote(0xEF),
        FormatOptions::CSV.delimiter(0xBB),
        #[cfg(feature = "multibyte")]
        FormatOptions::CSV.record_ending_sequence(b"\xEF\xBB\xBF"),
    ] {
        let format = format.nulls(Nulls::PostgresCsv).read_bom(ReadBom::Preserve);
        let mut writer = BytesWriter::with_options(format, EmitOptions::new(), &memory)?;
        writer.push_nullable([None::<&[u8]>])?;
        let existing = writer.finish_vec()?;
        let mut writer = IoWriter::append(
            Cursor::new(existing),
            format,
            EmitOptions::new().field_count(FieldCount::MatchFirst),
            &memory,
        )?;
        let error = writer.push_slices(&[b"one", b"two"]).unwrap_err();
        assert_eq!(error.error().kind(), ErrorKind::FieldCountMismatch { expected: 1, actual: 2 });
        writer.push_nullable([Some(b"value".as_slice())])?;
        let output = finish_io(writer)?.into_inner();
        let mut reader = SliceReader::with_options(&output, format, ParseOptions::new().headers(Headers::None))?;
        for field in [None, Some(b"value".as_slice())] {
            let mut line = reader.next_line()?.unwrap();
            let record = line.record()?;
            assert_eq!(record.len(), 1);
            assert_eq!(record.is_null(0), Some(field.is_none()));
            assert_eq!(record.get(0), Some(field.unwrap_or(b"")));
        }
        assert!(reader.next_line()?.is_none());
    }
    Ok(())
}

#[test]
fn vec_writer_encodes_without_staging() -> Result<(), Error> {
    let memory = GlobalPool::new();
    let mut writer = BytesWriter::<Csv>::new(EmitOptions::new(), &memory)?;
    writer.push_slices(&[b"a,b", b"c"])?;
    assert_eq!(writer.finish_vec()?, b"\"a,b\",c\n");
    Ok(())
}

#[test]
fn vec_emitter_default_creates_empty_emitter() -> Result<(), Error> {
    let memory = GlobalPool::new();
    let enc = BytesWriter::<Csv>::new(EmitOptions::new(), &memory)?;
    assert_eq!(enc.finish_vec()?, b"");
    Ok(())
}

#[test]
fn vec_writer_rolls_back_rejected_records() -> Result<(), Box<dyn StdError>> {
    let memory = GlobalPool::new();
    let mut writer = BytesWriter::with_options(FormatOptions::CSV.quoting(Quoting::Never), EmitOptions::new(), &memory)?;
    writer.push_slices(&[b"valid"])?;
    writer.push_slices(&[b"partial", b"a,b"]).expect_err("ambiguous field should fail");
    assert_eq!(writer.finish_vec()?, b"valid\n");
    Ok(())
}

#[test]
fn vec_emitter_from_existing_content_skips_bom() -> Result<(), Box<dyn StdError>> {
    // When appending to a non-empty document, no BOM is prepended.
    let existing = b"prefix\n".to_vec();
    let memory = GlobalPool::new();
    let mut enc = IoWriter::append(
        Cursor::new(existing),
        FormatOptions::CSV.write_bom(WriteBom::Emit),
        EmitOptions::new(),
        &memory,
    )?;
    enc.push([b"row"])?;
    let out = finish_io(enc)?.into_inner();
    assert!(out.starts_with(b"prefix\n"), "existing content should be preserved");
    assert!(!out.starts_with(b"\xEF\xBB\xBF"), "should not insert BOM");
    assert_eq!(out, b"prefix\nrow\n");
    Ok(())
}

#[test]
fn vec_emitter_as_bytes_and_as_vec_borrow_output() -> Result<(), Box<dyn StdError>> {
    let memory = GlobalPool::new();
    let mut as_bytes = BytesWriter::<Csv>::new(EmitOptions::new(), &memory)?;
    as_bytes.push([b"hi"])?;
    assert_eq!(as_bytes.finish_bytes()?.to_vec(), b"hi\n");

    let mut as_vec = BytesWriter::<Csv>::new(EmitOptions::new(), &memory)?;
    as_vec.push([b"hi"])?;
    assert_eq!(as_vec.finish_vec()?, b"hi\n");

    let mut as_str = BytesWriter::<Csv>::new(EmitOptions::new(), &memory)?;
    as_str.push([b"hi"])?;
    assert_eq!(as_str.finish_string()?, "hi\n");

    let mut bad_utf8 = BytesWriter::<Csv>::new(EmitOptions::new(), &memory)?;
    bad_utf8.push([&[0xFF][..]])?;
    let err = bad_utf8.finish_string().expect_err("invalid UTF-8 must fail finish_string");
    assert!(matches!(err.kind(), ErrorKind::InvalidUtf8(_)));
    Ok(())
}

#[test]
fn emitter_get_ref_and_get_mut_borrow_output() -> Result<(), Box<dyn StdError>> {
    let memory = GlobalPool::new();
    let mut enc = IoWriter::with_options(Vec::<u8>::new(), FormatOptions::CSV, EmitOptions::new(), &memory)?;
    enc.push([b"x"])?;
    enc.flush()?;
    assert_ne!(enc.get_ref().as_slice(), b"");
    enc.get_mut().clear();
    assert_eq!(enc.get_ref().as_slice(), b"");
    Ok(())
}

/// Deterministic xorshift generator so the differential tests are
/// reproducible without pulling in a dependency.
struct Rng(u64);

impl Rng {
    fn next_u64(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        x
    }

    fn below(&mut self, bound: u64) -> usize {
        usize::try_from(self.next_u64() % bound).expect("a value reduced modulo the bound fits usize")
    }
}

/// Round-trips `records` through both emitter entry points and reports
/// whether the emitter accepted them.
fn roundtrip(memory: &GlobalPool, format: FormatOptions, records: &[Vec<Vec<u8>>]) -> bool {
    let accepted = roundtrip_with(memory, format, records, false);
    assert_eq!(
        roundtrip_with(memory, format, records, true),
        accepted,
        "push and push_slices disagree on {records:?} for {format:?}"
    );
    accepted
}

fn roundtrip_result(memory: &GlobalPool, format: FormatOptions, records: &[Vec<Vec<u8>>], slices: bool) -> Result<(), Error> {
    let mut emitter = BytesWriter::with_options(format, EmitOptions::new(), memory).expect("valid format");
    for record in records {
        let fields: Vec<&[u8]> = record.iter().map(Vec::as_slice).collect();
        if slices {
            emitter.push_slices(&fields)?;
        } else {
            emitter.push(fields.iter().copied())?;
        }
    }
    let bytes = emitter.finish_vec().expect("in-memory writer finishes");
    let mut parser = SliceReader::with_options(&bytes, format, ParseOptions::new().headers(Headers::None)).expect("valid parse config");
    let mut parsed: Vec<Vec<Vec<u8>>> = Vec::new();
    while let Some(mut line) = parser
        .next_line()
        .unwrap_or_else(|error| unreachable!("parse error {error:?} for {format:?} on {:?}", String::from_utf8_lossy(&bytes)))
    {
        let record = line.record().expect("record parses");
        parsed.push(record.iter().map(<[u8]>::to_vec).collect());
    }
    assert_eq!(
        &parsed,
        records,
        "roundtrip mismatch for {format:?}; encoded bytes: {:?}",
        String::from_utf8_lossy(&bytes)
    );
    Ok(())
}

fn roundtrip_with(memory: &GlobalPool, format: FormatOptions, records: &[Vec<Vec<u8>>], slices: bool) -> bool {
    // Some records are unrepresentable under a policy (for example a
    // structural field under `Quoting::Never`); those are rejected at
    // encode time and are not a round-trip concern.
    roundtrip_result(memory, format, records, slices).is_ok()
}

fn gen_field(rng: &mut Rng, alphabet: &[&[u8]]) -> Vec<u8> {
    let len = rng.below(14);
    let mut field = Vec::new();
    for _ in 0..len {
        let choice = rng.below(alphabet.len() as u64);
        field.extend_from_slice(alphabet[choice]);
    }
    field
}

const FUZZ_ALPHABET: &[&[u8]] = &[
    b"a",
    b"b",
    b"1",
    b",",
    b"\"",
    b"\n",
    b"\r",
    b"\t",
    b";",
    b"|",
    b"#",
    b" ",
    b"\\",
    b"~",
    b"\xEF\xBB\xBF",
    b"N",
    b"0",
    b".",
];

const FUZZ_FORMATS: &[FormatOptions] = &[
    FormatOptions::CSV,
    FormatOptions::TSV,
    FormatOptions::SEMICOLON,
    FormatOptions::PIPE,
    FormatOptions::BACKSLASH_CSV,
    FormatOptions::BACKSLASH_TSV,
    FormatOptions::COMMENTED_CSV,
    FormatOptions::MYSQL,
];

#[test]
fn fuzz_roundtrip_many_formats() {
    let memory = GlobalPool::new();
    let extra = [
        FormatOptions::CSV.record_ending(RecordEnding::CrLf),
        FormatOptions::CSV.quoting(Quoting::Always),
        FormatOptions::CSV.quoting(Quoting::NonNumeric),
        FormatOptions::CSV.quoting(Quoting::Never),
        FormatOptions::BACKSLASH_CSV.quoting(Quoting::Always),
        FormatOptions::BACKSLASH_CSV.quoting(Quoting::Never),
        FormatOptions::CSV.escape(Escape::Backslash(b'~')),
        FormatOptions::CSV.comment(Some(b'#')),
        FormatOptions::CSV.record_ending(RecordEnding::Byte(b'\n')).quoting(Quoting::Always),
        FormatOptions::RFC4180.quoting(Quoting::Always),
    ];
    let mut rng = Rng(0x1234_5678_9abc_def1);
    for format in FUZZ_FORMATS.iter().copied().chain(extra) {
        let mut accepted = 0;
        for case in 0..common::iterations(1500, 16) {
            let record_count = 1 + rng.below(3);
            let generated: Vec<Vec<Vec<u8>>> = (0..record_count)
                .map(|_| {
                    let field_count = 1 + rng.below(4);
                    (0..field_count).map(|_| gen_field(&mut rng, FUZZ_ALPHABET)).collect()
                })
                .collect();
            let records = if cfg!(miri) && case == 0 {
                vec![vec![b"alpha".to_vec(), b"beta".to_vec()]]
            } else {
                generated
            };
            accepted += usize::from(roundtrip(&memory, format, &records));
        }
        assert!(accepted > 0, "{format:?} accepted no generated records");
    }
}

#[test]
fn fuzz_roundtrip_representable_csv_accepts_every_record() {
    const REPRESENTABLE_CSV_ALPHABET: &[&[u8]] = &[b"a", b"b", b"1", b",", b"\"", b"\n", b"\r", b" "];

    let memory = GlobalPool::new();
    let mut rng = Rng(0x5a5a_1234_9abc_def1);
    for _ in 0..common::iterations(500, 16) {
        let record_count = 1 + rng.below(3);
        let records: Vec<Vec<Vec<u8>>> = (0..record_count)
            .map(|_| {
                let field_count = 1 + rng.below(4);
                (0..field_count)
                    .map(|_| {
                        let len = 1 + rng.below(13);
                        let mut field = Vec::with_capacity(len);
                        for _ in 0..len {
                            let choice = rng.below(REPRESENTABLE_CSV_ALPHABET.len() as u64);
                            field.extend_from_slice(REPRESENTABLE_CSV_ALPHABET[choice]);
                        }
                        field
                    })
                    .collect()
            })
            .collect();
        roundtrip_result(&memory, FormatOptions::CSV, &records, false).expect("default CSV push must accept every nonempty ASCII record");
        roundtrip_result(&memory, FormatOptions::CSV, &records, true)
            .expect("default CSV push_slices must accept every nonempty ASCII record");
    }
}

#[test]
fn edge_case_roundtrips() {
    let memory = GlobalPool::new();
    let bom: &[u8] = b"\xEF\xBB\xBF";
    let cases: &[&[&[u8]]] = &[
        &[b""],
        &[b"", b""],
        &[b"", b"", b""],
        &[b"a", b""],
        &[b"", b"a"],
        &[bom],
        &[bom, b"x"],
        &[b"x", bom],
        &[b"\xEF\xBB\xBFdata", b"y"],
        &[b" leading"],
        &[b"trailing "],
        &[b"  "],
        &[b"\t"],
        &[b"\n"],
        &[b"\r"],
        &[b"\r\n"],
        &[b"a\rb"],
        &[b"a\r"],
        &[b"\"\"\""],
        &[b"\\"],
        &[b"\\x"],
        &[b"a,b", b"c\"d", b"e\nf"],
        &[b"#comment"],
        &[b"#a", b"#b"],
    ];
    let formats = [
        FormatOptions::CSV,
        FormatOptions::CSV.record_ending(RecordEnding::CrLf),
        FormatOptions::TSV,
        FormatOptions::BACKSLASH_CSV,
        FormatOptions::CSV.escape(Escape::Backslash(b'~')),
        FormatOptions::COMMENTED_CSV,
        FormatOptions::CSV.quoting(Quoting::Always),
        FormatOptions::CSV.quoting(Quoting::NonNumeric),
        FormatOptions::MYSQL,
    ];
    for format in formats {
        let mut accepted = 0;
        for case in cases {
            let record: Vec<Vec<u8>> = case.iter().map(|field| field.to_vec()).collect();
            accepted += usize::from(roundtrip(&memory, format, &[record]));
        }
        assert!(accepted > 0, "{format:?} accepted no edge cases");
    }
}

/// Round-trips one nullable record and reports whether the emitter accepted it.
fn nullable_roundtrip(memory: &GlobalPool, format: FormatOptions, record: &[Option<Vec<u8>>]) -> bool {
    let mut emitter = BytesWriter::with_options(format, EmitOptions::new(), memory).expect("valid format");
    let fields = record.iter().map(|field| field.as_ref().map(Vec::as_slice));
    if emitter.push_nullable(fields).is_err() {
        return false;
    }
    let bytes = emitter.finish_vec().expect("in-memory writer finishes");
    let mut parser = SliceReader::with_options(&bytes, format, ParseOptions::new().headers(Headers::None)).expect("valid parse config");
    let mut parsed: Vec<Vec<Option<Vec<u8>>>> = Vec::new();
    while let Some(mut line) = parser.next_line().expect("line parses") {
        let decoded = line.record().expect("record parses");
        let mut fields = Vec::new();
        for index in 0..decoded.iter().count() {
            if decoded.is_null(index) == Some(true) {
                fields.push(None);
            } else {
                fields.push(Some(decoded.get(index).unwrap_or(b"").to_vec()));
            }
        }
        parsed.push(fields);
    }
    assert_eq!(
        parsed,
        [record.to_vec()],
        "nullable roundtrip mismatch for {format:?}; encoded: {:?}",
        String::from_utf8_lossy(&bytes)
    );
    true
}

#[test]
fn nullable_roundtrips() {
    let memory = GlobalPool::new();
    let null: Option<Vec<u8>> = None;
    let cases: &[Vec<Option<Vec<u8>>>] = &[
        vec![null.clone(), Some(b"a".to_vec())],
        vec![Some(b"a".to_vec()), null.clone()],
        vec![null.clone(), null.clone()],
        vec![Some(Vec::new()), Some(b"a".to_vec())],
        vec![Some(Vec::new()), null.clone()],
        vec![null.clone(), Some(Vec::new())],
        vec![Some(b"x,y".to_vec()), null.clone(), Some(b"z".to_vec())],
        vec![null, Some(b"a\tb".to_vec()), Some(b"c\nd".to_vec())],
    ];
    for format in [FormatOptions::POSTGRES_COPY_CSV, FormatOptions::MYSQL] {
        let mut accepted = 0;
        for case in cases {
            accepted += usize::from(nullable_roundtrip(&memory, format, case));
        }
        assert!(accepted > 0, "{format:?} accepted no nullable records");
    }
}

#[test]
fn mysql_null_marker_roundtrips_as_non_null_data() -> Result<(), Box<dyn StdError>> {
    let memory = GlobalPool::new();
    for format in [FormatOptions::MYSQL, FormatOptions::CSV.nulls(Nulls::Mysql)] {
        let mut emitter = BytesWriter::with_options(format, EmitOptions::new().headers(coseva::config::WriteHeaders::None), &memory)?;
        emitter.push_nullable([Some(b"\\N".as_slice())])?;
        let encoded = emitter.finish_vec()?;

        let mut parser = SliceReader::with_options(&encoded, format, ParseOptions::new().headers(Headers::None))?;
        let mut line = parser.next_line()?.expect("one record");
        let record = line.record()?;
        assert_eq!(record.is_null(0), Some(false));
        assert_eq!(record.get(0), Some(b"\\N".as_slice()));
    }
    Ok(())
}

#[test]
fn mysql_nulls_reject_an_unquoted_escape_that_consumes_the_marker() -> Result<(), Box<dyn StdError>> {
    let memory = GlobalPool::new();
    let invalid = FormatOptions::CSV
        .nulls(Nulls::Mysql)
        .escape(Escape::Unquoted(b'N'))
        .quoting(Quoting::Never);
    let error = BytesWriter::with_options(invalid, EmitOptions::new(), &memory).unwrap_err();
    assert_eq!(error.kind(), ErrorKind::Configuration);
    let error = SliceReader::with_options(b"\\N\nvalue\n", invalid, ParseOptions::new().headers(Headers::None)).unwrap_err();
    assert_eq!(error.kind(), ErrorKind::Configuration);

    for format in [
        FormatOptions::CSV
            .nulls(Nulls::Mysql)
            .escape(Escape::Unquoted(b'\\'))
            .quoting(Quoting::Never),
        FormatOptions::CSV
            .nulls(Nulls::Mysql)
            .escape(Escape::Unquoted(b'!'))
            .quoting(Quoting::Never),
        FormatOptions::CSV.nulls(Nulls::Mysql).escape(Escape::Backslash(b'N')),
    ] {
        let fields = [None, Some(b"value".as_slice()), Some(b"\\N".as_slice())];
        let mut writer = BytesWriter::with_options(format, EmitOptions::new(), &memory)?;
        for field in fields {
            writer.push_nullable([field])?;
        }
        let bytes = writer.finish_vec()?;
        let mut reader = SliceReader::with_options(&bytes, format, ParseOptions::new().headers(Headers::None))?;
        for field in fields {
            let mut line = reader.next_line()?.unwrap();
            let record = line.record()?;
            assert_eq!(record.len(), 1);
            assert_eq!(record.is_null(0), Some(field.is_none()));
            assert_eq!(record.get(0), Some(field.unwrap_or(b"")));
        }
        assert!(reader.next_line()?.is_none());
    }
    Ok(())
}

#[test]
fn mysql_nulls_reject_both_marker_bytes_as_structural_bytes() {
    let memory = GlobalPool::new();
    let format = FormatOptions::CSV.nulls(Nulls::Mysql);
    for byte in *b"\\N" {
        for invalid in [
            format.delimiter(byte),
            format.quote(byte),
            format.record_ending(RecordEnding::Byte(byte)),
            format.comment(Some(byte)),
        ] {
            let error = BytesWriter::with_options(invalid, EmitOptions::new(), &memory).unwrap_err();
            assert_eq!(error.kind(), ErrorKind::Configuration);
            let error = SliceReader::with_options(b"\\N\n", invalid, ParseOptions::new().headers(Headers::None)).unwrap_err();
            assert_eq!(error.kind(), ErrorKind::Configuration);
        }
    }
}

#[test]
fn incompatible_parser_and_emitter_quote_settings_are_rejected() {
    let memory = GlobalPool::new();
    let format = FormatOptions::CSV
        .syntax(Syntax::Compatible(Recovery::NONE))
        .quoting(Quoting::Necessary);
    let error = BytesWriter::with_options(format, EmitOptions::new(), &memory).expect_err("the parser cannot read protective quotes");
    assert_eq!(error.kind(), ErrorKind::Configuration);
}

#[test]
fn comments_cannot_share_the_unquoted_escape_byte() {
    let memory = GlobalPool::new();
    let format = FormatOptions::PYTHON_ESCAPED.comment(Some(b'\\'));
    let error = BytesWriter::with_options(format, EmitOptions::new(), &memory)
        .expect_err("the escaped record would still begin with a comment byte");
    assert_eq!(error.kind(), ErrorKind::Configuration);
}

#[test]
fn unquoted_carriage_return_escapes_cannot_consume_crlf_record_endings() -> Result<(), Box<dyn StdError>> {
    let memory = GlobalPool::new();
    let escaped = FormatOptions::PYTHON_ESCAPED.escape(Escape::Unquoted(b'\r'));
    let invalid = escaped.record_ending(RecordEnding::CrLf);
    let error = BytesWriter::with_options(invalid, EmitOptions::new(), &memory).unwrap_err();
    assert_eq!(error.kind(), ErrorKind::Configuration);
    let error = SliceReader::with_options(b"a\r\nb\r\n", invalid, ParseOptions::new().headers(Headers::None)).unwrap_err();
    assert_eq!(error.kind(), ErrorKind::Configuration);

    for format in [
        escaped,
        escaped.record_ending(RecordEnding::Byte(b'|')),
        FormatOptions::PYTHON_ESCAPED.record_ending(RecordEnding::CrLf),
        FormatOptions::CSV
            .escape(Escape::Backslash(b'\r'))
            .record_ending(RecordEnding::CrLf),
    ] {
        let fields = [b"a,b".as_slice(), b"b\rc", b""];
        let mut writer = BytesWriter::with_options(format, EmitOptions::new(), &memory)?;
        for field in fields {
            writer.push([field])?;
        }
        let bytes = writer.finish_vec()?;
        let mut reader = SliceReader::with_options(&bytes, format, ParseOptions::new().headers(Headers::None))?;
        for field in fields {
            let mut line = reader.next_line()?.unwrap();
            let record = line.record()?;
            assert_eq!(record.len(), 1);
            assert_eq!(record.get(0), Some(field));
        }
        assert!(reader.next_line()?.is_none());
    }
    Ok(())
}

/// Regression: the `Escape::Mysql` unquoted path must protect a leading
/// UTF-8 BOM or comment byte in the first field. Without protection the
/// raw output begins with the BOM (stripped on read) or the comment byte
/// (the whole line is skipped), silently corrupting the round-trip.
#[test]
fn mysql_protects_leading_bom_and_comment() -> Result<(), Box<dyn StdError>> {
    let memory = GlobalPool::new();
    let mut emitter = BytesWriter::with_options(FormatOptions::MYSQL, EmitOptions::new(), &memory)?;
    emitter.push([b"\xEF\xBB\xBFdata".as_slice(), b"y".as_slice()])?;
    let bytes = emitter.finish_vec()?;
    assert!(
        !bytes.starts_with(b"\xEF\xBB\xBF"),
        "encoded MySQL record leaks an unprotected leading BOM: {bytes:?}"
    );
    let mut parser = SliceReader::with_options(&bytes, FormatOptions::MYSQL, ParseOptions::new().headers(Headers::None))?;
    let mut line = parser.next_line()?.expect("one record");
    let record = line.record()?;
    let fields: Vec<Vec<u8>> = record.iter().map(<[u8]>::to_vec).collect();
    assert_eq!(fields, vec![b"\xEF\xBB\xBFdata".to_vec(), b"y".to_vec()]);

    let commented = FormatOptions::MYSQL.comment(Some(b'#'));
    let mut emitter = BytesWriter::with_options(commented, EmitOptions::new(), &memory)?;
    emitter.push([b"#not-a-comment".as_slice(), b"z".as_slice()])?;
    let bytes = emitter.finish_vec()?;
    assert_ne!(
        bytes.first(),
        Some(&b'#'),
        "encoded MySQL record leaks an unprotected leading comment byte: {bytes:?}"
    );
    let mut parser = SliceReader::with_options(&bytes, commented, ParseOptions::new().headers(Headers::None))?;
    let mut line = parser.next_line()?.expect("one record");
    let record = line.record()?;
    let fields: Vec<Vec<u8>> = record.iter().map(<[u8]>::to_vec).collect();
    assert_eq!(fields, vec![b"#not-a-comment".to_vec(), b"z".to_vec()]);
    Ok(())
}

#[test]
fn never_quote_rejects_ambiguous_fields() -> Result<(), Box<dyn StdError>> {
    let memory = GlobalPool::new();
    let mut writer = IoWriter::with_options(Vec::new(), FormatOptions::CSV.quoting(Quoting::Never), EmitOptions::new(), &memory)?;
    let error = writer.push([b"a,b"]).expect_err("ambiguous field should fail");
    assert_eq!(error.error().kind(), ErrorKind::Encode);
    Ok(())
}

#[test]
fn io_emitter_rejects_postgres_nulls_without_protective_quoting() {
    let memory = GlobalPool::new();
    let error = IoWriter::with_options(
        Vec::new(),
        FormatOptions::POSTGRES_COPY_CSV.quoting(Quoting::Never),
        EmitOptions::new().headers(coseva::config::WriteHeaders::None),
        &memory,
    )
    .expect_err("an empty non-NULL field cannot be represented");
    assert_eq!(error.kind(), ErrorKind::Configuration);
}

#[test]
fn vec_emitter_rejects_postgres_nulls_without_protective_quoting() {
    let memory = GlobalPool::new();
    let error = BytesWriter::with_options(
        FormatOptions::POSTGRES_COPY_CSV.quoting(Quoting::Never),
        EmitOptions::new().headers(coseva::config::WriteHeaders::None),
        &memory,
    )
    .expect_err("an empty non-NULL field cannot be represented");
    assert_eq!(error.kind(), ErrorKind::Configuration);
}

#[test]
fn emitter_encode_nullable_record_never_quoting_structural_field_fails() {
    // push_nullable returns Err when Quoting::Never and field has comma.
    let memory = GlobalPool::new();
    let mut enc = IoWriter::with_options(
        Vec::new(),
        FormatOptions::CSV.quoting(Quoting::Never),
        EmitOptions::new().headers(coseva::config::WriteHeaders::None),
        &memory,
    )
    .expect("valid options");
    let err = enc
        .push_nullable::<_, &[u8]>([Some(&b"a,b"[..])])
        .expect_err("comma in field should fail with Never quoting");
    assert_eq!(err.error().kind(), ErrorKind::Encode);
}

#[test]
fn encode_nullable_record_quoting_never_rejects_structural_field() -> Result<(), Box<dyn StdError>> {
    let memory = GlobalPool::new();
    let mut enc = BytesWriter::with_options(FormatOptions::CSV.quoting(Quoting::Never), EmitOptions::new(), &memory)?;
    let mut rec = ByteRecord::new();
    rec.push_null();
    rec.push_field(b"a,b");
    let err = enc.push_byte_record(&rec).expect_err("structural field should fail");
    assert_eq!(err.kind(), ErrorKind::Encode);
    Ok(())
}

#[test]
fn encode_nullable_record_non_null_never_quoting_with_empty_field() -> Result<(), Box<dyn StdError>> {
    // With Quoting::Never, an empty first field should succeed (no quoting needed).
    let memory = GlobalPool::new();
    let mut enc = BytesWriter::with_options(FormatOptions::CSV.quoting(Quoting::Never), EmitOptions::new(), &memory)?;
    enc.push_nullable::<_, &[u8]>([Some(&b""[..]), Some(&b"x"[..])])?;
    assert_eq!(enc.finish_vec()?, b",x\n");
    Ok(())
}

#[test]
fn encode_nullable_record_quoting_always_via_byte_record() -> Result<(), Box<dyn StdError>> {
    let memory = GlobalPool::new();
    let mut rec = ByteRecord::new();
    rec.push_null();
    rec.push_field(b"plain");
    // PostgresCsv nulls + Quoting::Always triggers write_quoted for empty fields
    let mut enc = BytesWriter::with_options(
        FormatOptions::POSTGRES_COPY_CSV.quoting(Quoting::Always),
        EmitOptions::new(),
        &memory,
    )?;
    enc.push_byte_record(&rec)?;
    // PostgresCsv null is rendered as empty → unquoted empty
    let out = enc.finish_vec()?;
    assert_eq!(out, b",\"plain\"\n");
    Ok(())
}

#[test]
fn encode_nullable_record_quoting_raw_writes_bytes_verbatim() -> Result<(), Box<dyn StdError>> {
    let memory = GlobalPool::new();
    let mut enc = BytesWriter::with_options(FormatOptions::CSV.quoting(Quoting::Raw), EmitOptions::new(), &memory)?;
    let mut rec = ByteRecord::new();
    rec.push_null();
    rec.push_field(b"raw,value");
    enc.push_byte_record(&rec)?;
    // Null with Nulls::None is treated as empty; Raw quoting writes verbatim
    let out = enc.finish_vec()?;
    assert_eq!(out, b",raw,value\n");
    Ok(())
}

#[test]
fn encode_nullable_record_non_numeric_quoting_quotes_non_numeric_fields() -> Result<(), Box<dyn StdError>> {
    // push_nullable routes through write_configured_field which dispatches
    // on Quoting::NonNumeric to write_non_numeric.
    let memory = GlobalPool::new();
    let mut enc = BytesWriter::with_options(FormatOptions::CSV.quoting(Quoting::NonNumeric), EmitOptions::new(), &memory)?;
    // "hello" is non-numeric → quoted; "42" is numeric → unquoted.
    enc.push_nullable::<_, &[u8]>([Some(&b"hello"[..]), Some(&b"42"[..])])?;
    assert_eq!(enc.finish_vec()?, b"\"hello\",42\n");
    Ok(())
}

#[test]
fn io_emitter_rejects_quoting_with_mysql_escape() {
    let memory = GlobalPool::new();
    let error = IoWriter::with_options(
        Vec::new(),
        FormatOptions::MYSQL.quoting(Quoting::Always),
        EmitOptions::new().headers(coseva::config::WriteHeaders::None),
        &memory,
    )
    .expect_err("unquoted escape output cannot honor Quoting::Always");
    assert_eq!(error.kind(), ErrorKind::Configuration);
}

#[test]
fn vec_emitter_rejects_quoting_with_mysql_escape() {
    let memory = GlobalPool::new();
    for quoting in [Quoting::Necessary, Quoting::Always, Quoting::NonNumeric, Quoting::Raw] {
        let format = FormatOptions::new().escape(Escape::Mysql).quoting(quoting);
        let error = BytesWriter::with_options(format, EmitOptions::new(), &memory)
            .expect_err("unquoted escape output cannot honor this quoting policy");
        assert_eq!(error.kind(), ErrorKind::Configuration);
    }
}

#[test]
fn emitter_exact_field_count_passes_when_correct() -> Result<(), Box<dyn StdError>> {
    let memory = GlobalPool::new();
    let mut enc = IoWriter::with_options(
        Vec::new(),
        FormatOptions::CSV,
        EmitOptions::new().field_count(FieldCount::Exact(2)),
        &memory,
    )?;
    enc.push([b"a", b"b"])?;
    let out = finish_io(enc)?;
    assert_eq!(out, b"a,b\n");
    Ok(())
}

#[test]
fn emitter_exact_field_count_rejects_wrong_count() -> Result<(), Box<dyn StdError>> {
    let memory = GlobalPool::new();
    let mut enc = IoWriter::with_options(
        Vec::new(),
        FormatOptions::CSV,
        EmitOptions::new().field_count(FieldCount::Exact(2)),
        &memory,
    )?;
    let err = enc.push([b"single"]).expect_err("1 field vs Exact(2) should fail");
    assert_eq!(err.error().kind(), ErrorKind::FieldCountMismatch { expected: 2, actual: 1 });
    Ok(())
}

#[test]
fn vec_emitter_exact_field_count_rejects_wrong_count() -> Result<(), Box<dyn StdError>> {
    let memory = GlobalPool::new();
    let mut enc = BytesWriter::with_options(FormatOptions::CSV, EmitOptions::new().field_count(FieldCount::Exact(2)), &memory)?;
    let err = enc.push([b"only_one"]).expect_err("wrong field count should fail");
    assert_eq!(err.kind(), ErrorKind::FieldCountMismatch { expected: 2, actual: 1 });
    // Output was rolled back
    assert_eq!(enc.finish_vec()?, b"");
    Ok(())
}

#[test]
fn vec_emitter_match_first_locks_field_count() -> Result<(), Box<dyn StdError>> {
    let memory = GlobalPool::new();
    let mut enc = BytesWriter::with_options(FormatOptions::CSV, EmitOptions::new().field_count(FieldCount::MatchFirst), &memory)?;
    enc.push([b"a", b"b"])?;
    let err = enc.push([b"x"]).expect_err("wrong field count should fail");
    assert_eq!(err.kind(), ErrorKind::FieldCountMismatch { expected: 2, actual: 1 });
    Ok(())
}

#[test]
#[cfg_attr(
    miri,
    ignore = "filesystem integration runs natively and under cargo careful; in-memory reader and writer tests are the manual Miri targets"
)]
fn resumed_emitters_preserve_the_document_match_first_width() -> Result<(), Box<dyn StdError>> {
    let memory = GlobalPool::new();
    let existing = b"city,pop\nBoston,650706\n";
    let options = EmitOptions::new().field_count(FieldCount::MatchFirst);

    let mut cursor = IoWriter::append(Cursor::new(existing.to_vec()), FormatOptions::CSV, options, &memory)?;
    let error = cursor
        .push(["London"])
        .expect_err("the existing document established a two-field width");
    assert_eq!(error.error().kind(), ErrorKind::FieldCountMismatch { expected: 2, actual: 1 });
    assert_eq!(finish_io(cursor)?.into_inner(), existing, "the rejected append is atomic");

    let path = temp_path("emitter_match_first_resume");
    std::fs::write(&path, existing)?;
    let mut file = IoWriter::append_path(&path, FormatOptions::CSV, options, &memory)?;
    let error = file.push(["London"]).expect_err("the existing file established a two-field width");
    assert_eq!(error.error().kind(), ErrorKind::FieldCountMismatch { expected: 2, actual: 1 });
    drop(finish_io(file)?);
    assert_eq!(std::fs::read(&path)?, existing, "the rejected file append is atomic");
    std::fs::remove_file(path)?;
    Ok(())
}

#[test]
#[cfg_attr(
    miri,
    ignore = "filesystem integration runs natively and under cargo careful; in-memory reader and writer tests are the manual Miri targets"
)]
fn match_first_reads_existing_width_even_with_a_bom() -> Result<(), Box<dyn StdError>> {
    let memory = GlobalPool::new();
    let options = EmitOptions::new().field_count(FieldCount::MatchFirst);
    let directory = tempfile::tempdir()?;
    let path = directory.path().join("existing.csv");
    std::fs::write(&path, b"\xEF\xBB\xBFa,b\r\nc,d\r\n")?;
    let error = IoWriter::append_path(&path, FormatOptions::RFC4180, options, &memory)
        .expect_err("RFC4180 sets ReadBom::Reject and must reject a BOM-prefixed append target");
    assert_eq!(error.kind(), ErrorKind::RejectedBom);
    let mut file = IoWriter::append_path(&path, FormatOptions::RFC4180.read_bom(ReadBom::Detect), options, &memory)?;
    file.push(["e", "f"])?;
    let error = file.push(["g"]).expect_err("the existing file established a two-field width");
    assert_eq!(error.error().kind(), ErrorKind::FieldCountMismatch { expected: 2, actual: 1 });
    drop(finish_io(file)?);
    Ok(())
}

#[test]
fn vec_emitter_encode_slices_field_count_mismatch_rolls_back() -> Result<(), Box<dyn StdError>> {
    let memory = GlobalPool::new();
    let mut enc = BytesWriter::with_options(FormatOptions::CSV, EmitOptions::new().field_count(FieldCount::Exact(1)), &memory)?;
    enc.push_slices(&[b"ok"])?;
    let err = enc.push_slices(&[b"a", b"b"]).expect_err("two fields vs expected 1 should fail");
    assert_eq!(err.kind(), ErrorKind::FieldCountMismatch { expected: 1, actual: 2 });
    assert_eq!(enc.finish_vec()?, b"ok\n", "rollback should preserve only the valid record");
    Ok(())
}

#[test]
fn vec_emitter_encode_nullable_record_rolls_back_on_count_mismatch() -> Result<(), Box<dyn StdError>> {
    let memory = GlobalPool::new();
    let mut enc = BytesWriter::with_options(FormatOptions::CSV, EmitOptions::new().field_count(FieldCount::Exact(2)), &memory)?;
    let err = enc
        .push_nullable::<_, &[u8]>([None])
        .expect_err("1 field vs expected 2 should fail");
    assert_eq!(err.kind(), ErrorKind::FieldCountMismatch { expected: 2, actual: 1 });
    assert_eq!(enc.finish_vec()?, b"");
    Ok(())
}

#[test]
fn emitter_encode_byte_record_handles_null_aware_record() -> Result<(), Box<dyn StdError>> {
    let memory = GlobalPool::new();
    let mut rec = ByteRecord::new();
    rec.push_null();
    rec.push_field(b"value");
    let mut enc = IoWriter::with_options(Vec::new(), FormatOptions::MYSQL, EmitOptions::new(), &memory)?;
    enc.push_byte_record(&rec)?;
    let out = finish_io(enc)?;
    assert_eq!(out, b"\\N\tvalue\n");
    Ok(())
}

#[test]
fn emitter_encode_text_record_simple() -> Result<(), Box<dyn StdError>> {
    let memory = GlobalPool::new();
    let mut rec = TextRecord::new();
    rec.push_field("hello");
    rec.push_field("world");
    let mut enc = IoWriter::with_options(Vec::new(), FormatOptions::CSV, EmitOptions::new(), &memory)?;
    enc.push_text_record(&rec)?;
    let out = finish_io(enc)?;
    assert_eq!(out, b"hello,world\n");
    Ok(())
}

#[test]
fn emitter_encode_text_record_null_aware() -> Result<(), Box<dyn StdError>> {
    let memory = GlobalPool::new();
    let mut rec = TextRecord::new();
    rec.push_null();
    rec.push_field("val");
    let mut enc = IoWriter::with_options(Vec::new(), FormatOptions::MYSQL, EmitOptions::new(), &memory)?;
    enc.push_text_record(&rec)?;
    let out = finish_io(enc)?;
    assert_eq!(out, b"\\N\tval\n");
    Ok(())
}

#[test]
fn vec_emitter_encode_text_record_non_null_aware() -> Result<(), Box<dyn StdError>> {
    let memory = GlobalPool::new();
    let mut rec = TextRecord::new();
    rec.push_field("a");
    rec.push_field("b");
    let mut enc = BytesWriter::<Csv>::new(EmitOptions::new(), &memory)?;
    enc.push_text_record(&rec)?;
    assert_eq!(enc.finish_vec()?, b"a,b\n");
    Ok(())
}

#[test]
fn vec_emitter_encode_text_record_null_aware() -> Result<(), Box<dyn StdError>> {
    let memory = GlobalPool::new();
    let mut rec = TextRecord::new();
    rec.push_null();
    rec.push_field("val");
    let mut enc = BytesWriter::with_options(FormatOptions::MYSQL, EmitOptions::new(), &memory)?;
    enc.push_text_record(&rec)?;
    assert_eq!(enc.finish_vec()?, b"\\N\tval\n");
    Ok(())
}

#[test]
fn emitter_encode_record_routes_through_nullable_for_mysql() -> Result<(), Box<dyn StdError>> {
    let memory = GlobalPool::new();
    let mut enc = IoWriter::with_options(Vec::new(), FormatOptions::MYSQL, EmitOptions::new(), &memory)?;
    enc.push([b"hello", b"world"])?;
    let out = finish_io(enc)?;
    assert_eq!(out, b"hello\tworld\n");
    Ok(())
}

#[test]
fn emitter_encode_nullable_record_mysql_nulls() -> Result<(), Box<dyn StdError>> {
    let memory = GlobalPool::new();
    let mut enc = IoWriter::with_options(Vec::new(), FormatOptions::MYSQL, EmitOptions::new(), &memory)?;
    enc.push_nullable(vec![None::<&[u8]>, Some(&b"x"[..])])?;
    let out = finish_io(enc)?;
    assert_eq!(out, b"\\N\tx\n");
    Ok(())
}

#[test]
fn emitter_encode_nullable_record_none_field_with_nulls_none_writes_empty() -> Result<(), Box<dyn StdError>> {
    // encode/mod.rs: the `None if nulls == Nulls::None` arm writes the null
    // field as an empty configured field instead of a sentinel, because the
    // format has no distinguished NULL representation.
    let memory = GlobalPool::new();
    let mut enc = IoWriter::with_options(
        Vec::new(),
        FormatOptions::CSV,
        EmitOptions::new().headers(coseva::config::WriteHeaders::None),
        &memory,
    )?;
    enc.push_nullable(vec![None::<&[u8]>, Some(&b"x"[..])])?;
    let out = finish_io(enc)?;
    assert_eq!(out, b",x\n");
    Ok(())
}

#[test]
fn emitter_encode_nullable_record_with_non_null_fields() -> Result<(), Box<dyn StdError>> {
    let memory = GlobalPool::new();
    let mut enc = IoWriter::with_options(Vec::new(), FormatOptions::CSV, EmitOptions::new(), &memory)?;
    enc.push_nullable::<_, &[u8]>([Some(&b"a"[..]), Some(&b"b"[..])])?;
    let out = finish_io(enc)?;
    assert_eq!(out, b"a,b\n");
    Ok(())
}

#[test]
fn encode_nullable_record_writes_mysql_null_sentinel() -> Result<(), Box<dyn StdError>> {
    let memory = GlobalPool::new();
    let mut enc = BytesWriter::with_options(FormatOptions::MYSQL, EmitOptions::new(), &memory)?;
    // Two explicit None fields → both become \N in MySQL format
    enc.push_nullable::<_, &[u8]>([None, None])?;
    assert_eq!(enc.finish_vec()?, b"\\N\t\\N\n");
    Ok(())
}

#[test]
fn rfc4180_and_excel_writer_presets_emit_crlf() -> Result<(), Box<dyn StdError>> {
    let memory = GlobalPool::new();
    let mut rfc = BytesWriter::with_options(FormatOptions::RFC4180, EmitOptions::new(), &memory)?;
    rfc.push([b"alpha".as_slice(), b"beta".as_slice()])?;
    assert_eq!(rfc.finish_vec()?, b"alpha,beta\r\n");

    let mut excel = BytesWriter::with_options(FormatOptions::EXCEL, EmitOptions::new(), &memory)?;
    excel.push([b"alpha".as_slice(), b"beta".as_slice()])?;
    assert_eq!(excel.finish_vec()?, b"\xEF\xBB\xBFalpha,beta\r\n");
    Ok(())
}

#[test]
fn emitter_excel_format_emits_bom_before_first_record() -> Result<(), Box<dyn StdError>> {
    let memory = GlobalPool::new();
    let mut enc = IoWriter::with_options(Vec::new(), FormatOptions::EXCEL, EmitOptions::new(), &memory)?;
    enc.push([b"alpha" as &[u8], b"beta"])?;
    let out = finish_io(enc)?;
    assert!(out.starts_with(b"\xEF\xBB\xBF"), "should start with BOM");
    assert!(out.contains(&b'\r'), "should use CRLF");
    Ok(())
}

#[test]
fn vec_emitter_encode_slices_emits_bom_on_first_record() -> Result<(), Box<dyn StdError>> {
    let memory = GlobalPool::new();
    let mut enc = BytesWriter::with_options(FormatOptions::EXCEL, EmitOptions::new(), &memory)?;
    enc.push_slices(&[b"x"])?;
    let out = enc.finish_vec()?;
    assert!(out.starts_with(b"\xEF\xBB\xBF"), "should start with BOM");
    Ok(())
}

#[test]
fn postgres_copy_csv_distinguishes_null_from_empty() -> Result<(), Box<dyn StdError>> {
    let memory = GlobalPool::new();
    let mut source = ByteRecord::new();
    source.push_null();
    source.push_field(b"");
    source.push_field(b"value");

    let mut writer = BytesWriter::with_options(FormatOptions::POSTGRES_COPY_CSV, EmitOptions::new(), &memory)?;
    writer.push_byte_record(&source)?;
    let encoded = writer.finish_vec()?;
    assert_eq!(encoded, b",\"\",value\n");

    let mut reader = SliceReader::with_options(
        &encoded,
        FormatOptions::POSTGRES_COPY_CSV,
        ParseOptions::new().headers(Headers::None),
    )?;
    let mut line = reader.next_line()?.expect("missing PostgreSQL record");
    let record = line.record()?;
    assert_eq!(record.get(0), Some(&b""[..]));
    assert_eq!(record.get(1), Some(&b""[..]));
    assert_eq!(record.is_null(0), Some(true));
    assert_eq!(record.is_null(1), Some(false));
    Ok(())
}

#[test]
fn encode_nullable_record_postgres_csv_quotes_empty_non_null_field() -> Result<(), Box<dyn StdError>> {
    let memory = GlobalPool::new();
    let mut enc = BytesWriter::with_options(FormatOptions::POSTGRES_COPY_CSV, EmitOptions::new(), &memory)?;
    let mut rec = ByteRecord::new();
    rec.push_field(b""); // non-null empty → should be quoted as ""
    rec.push_field(b"value");
    enc.push_byte_record(&rec)?;
    assert_eq!(enc.finish_vec()?, b"\"\",value\n");
    Ok(())
}

#[test]
fn mysql_writer_round_trips_nulls_and_escaped_bytes() -> Result<(), Box<dyn StdError>> {
    let memory = GlobalPool::new();
    let mut source = ByteRecord::new();
    source.push_null();
    source.push_field(b"a\tb");
    source.push_field(b"line\nbreak");
    source.push_field(b"slash\\value");
    source.push_field(b"\\N");
    source.push_field([0, 8, 26]);

    let mut writer = BytesWriter::with_options(FormatOptions::MYSQL, EmitOptions::new(), &memory)?;
    writer.push_byte_record(&source)?;
    let encoded = writer.finish_vec()?;
    assert_eq!(encoded, b"\\N\ta\\tb\tline\\nbreak\tslash\\\\value\t\\\\N\t\\0\\b\\Z\n");

    let mut reader = SliceReader::with_options(&encoded, FormatOptions::MYSQL, ParseOptions::new().headers(Headers::None))?;
    let mut line = reader.next_line()?.expect("missing MySQL record");
    let record = line.record()?;
    assert_eq!(record.is_null(0), Some(true));
    assert_eq!(record.get(1), Some(&b"a\tb"[..]));
    assert_eq!(record.get(2), Some(&b"line\nbreak"[..]));
    assert_eq!(record.get(3), Some(&b"slash\\value"[..]));
    assert_eq!(record.get(4), Some(&b"\\N"[..]));
    assert_eq!(record.get(5), Some(&[0, 8, 26][..]));
    Ok(())
}

#[test]
fn mysql_escaping_escapes_the_quote_byte() -> Result<(), Box<dyn StdError>> {
    // MySQL escaping never quotes a field, so a bare quote byte in the payload
    // would be read back as opening a quoted field. It has to be escaped.
    let memory = GlobalPool::new();
    let format = FormatOptions::new().escape(Escape::Mysql).quoting(Quoting::Never);
    let mut writer = BytesWriter::with_options(format, EmitOptions::new().headers(coseva::config::WriteHeaders::None), &memory)?;
    writer.push_slices(&[b"say \"hi\""])?;
    let encoded = writer.finish_vec()?;
    assert_eq!(encoded, b"say \\\"hi\\\"\n");

    let mut reader = SliceReader::with_options(&encoded, format, ParseOptions::new().headers(Headers::None))?;
    let mut line = reader.next_line()?.expect("missing record");
    assert_eq!(line.record()?.get(0), Some(&b"say \"hi\""[..]));
    Ok(())
}

#[test]
fn vec_emitter_encode_slices_mysql_path() -> Result<(), Box<dyn StdError>> {
    let memory = GlobalPool::new();
    let mut enc = BytesWriter::with_options(FormatOptions::MYSQL, EmitOptions::new(), &memory)?;
    enc.push_slices(&[b"hello", b"world"])?;
    assert_eq!(enc.finish_vec()?, b"hello\tworld\n");
    Ok(())
}

#[test]
fn emitter_begin_record_builds_and_commits() -> Result<(), Box<dyn StdError>> {
    let memory = GlobalPool::new();
    let mut enc = IoWriter::with_options(Vec::new(), FormatOptions::CSV, EmitOptions::new(), &memory)?;
    let mut pending = enc.begin_record()?;
    pending.write_field(b"alpha")?;
    pending.write_field(b"beta")?;
    pending.finish()?;
    let out = finish_io(enc)?;
    assert_eq!(out, b"alpha,beta\n");
    Ok(())
}

#[test]
fn emitter_pending_record_write_null() -> Result<(), Box<dyn StdError>> {
    let memory = GlobalPool::new();
    let mut enc = IoWriter::with_options(Vec::new(), FormatOptions::MYSQL, EmitOptions::new(), &memory)?;
    let mut pending = enc.begin_record()?;
    pending.write_null()?;
    pending.write_field(b"x")?;
    pending.finish()?;
    let out = finish_io(enc)?;
    assert_eq!(out, b"\\N\tx\n");
    Ok(())
}

#[test]
fn emitter_pending_record_drop_without_finish_commits_nothing() -> Result<(), Box<dyn StdError>> {
    let memory = GlobalPool::new();
    let mut enc = IoWriter::with_options(Vec::new(), FormatOptions::CSV, EmitOptions::new(), &memory)?;
    {
        let mut pending = enc.begin_record()?;
        pending.write_field(b"discarded")?;
        // Drop without calling finish
    };
    enc.push([b"kept"])?;
    let out = finish_io(enc)?;
    assert_eq!(out, b"kept\n");
    Ok(())
}

// Finishing or dropping a pending record must not leak its fields or NULL
// state into the next record, and dropping an unfinished guard discards its
// pending fields.
#[test]
fn io_writer_pending_record_isolates_committed_and_abandoned_records() -> Result<(), Box<dyn StdError>> {
    let memory = GlobalPool::new();
    let mut enc = IoWriter::with_options(Vec::new(), FormatOptions::MYSQL, EmitOptions::new(), &memory)?;

    let mut pending = enc.begin_record()?;
    pending.write_null()?;
    pending.write_field(b"first")?;
    pending.write_field(b"extra")?;
    pending.finish()?;

    {
        let mut abandoned = enc.begin_record()?;
        abandoned.write_field(b"discarded")?;
        abandoned.write_null()?;
        // Dropped without `finish`, committing nothing.
    };

    // Fewer fields than the record before it, and no NULL anywhere.
    let mut pending = enc.begin_record()?;
    pending.write_field(b"second")?;
    pending.write_field(b"")?;
    pending.finish()?;

    let out = finish_io(enc)?;
    assert_eq!(out, b"\\N\tfirst\textra\nsecond\t\n");
    Ok(())
}

#[test]
fn bytes_writer_pending_record_isolates_committed_and_abandoned_records() -> Result<(), Box<dyn StdError>> {
    let memory = GlobalPool::new();
    let mut enc = BytesWriter::with_options(FormatOptions::MYSQL, EmitOptions::new(), &memory)?;

    let mut pending = enc.begin_record()?;
    pending.write_null()?;
    pending.write_field(b"first")?;
    pending.finish()?;

    {
        let mut abandoned = enc.begin_record()?;
        abandoned.write_field(b"discarded")?;
        // Dropped without `finish`, committing nothing.
    };

    let mut pending = enc.begin_record()?;
    pending.write_field(b"second")?;
    pending.write_field(b"")?;
    pending.finish()?;

    assert_eq!(enc.finish_vec()?, b"\\N\tfirst\nsecond\t\n");
    Ok(())
}

#[test]
fn record_writer_pending_record_isolates_committed_and_abandoned_records() -> Result<(), Box<dyn StdError>> {
    let memory = GlobalPool::new();
    let mut enc = RecordWriter::with_options(FormatOptions::MYSQL, EmitOptions::new(), &memory)?;
    let mut out = Vec::new();

    let mut pending = enc.begin_record()?;
    pending.write_null()?;
    pending.write_field(b"first")?;
    collect_chunks(pending.finish()?, &mut out);

    {
        let mut abandoned = enc.begin_record()?;
        abandoned.write_field(b"discarded")?;
        // Dropped without `finish`, committing nothing.
    };

    let mut pending = enc.begin_record()?;
    pending.write_field(b"second")?;
    pending.write_field(b"")?;
    collect_chunks(pending.finish()?, &mut out);

    if let Some(tail) = enc.finish()? {
        out.extend_from_slice(&tail.to_vec());
    }
    assert_eq!(out, b"\\N\tfirst\nsecond\t\n");
    Ok(())
}

#[test]
fn emitter_pending_record_debug_format() {
    let memory = GlobalPool::new();
    let mut enc =
        IoWriter::with_options(Vec::new(), FormatOptions::CSV, EmitOptions::new(), &memory).expect("the default CSV format is valid");
    let mut pending = enc.begin_record().expect("begin_record");
    pending.write_field(b"f1").expect("write_field is infallible");
    let debug = format!("{pending:?}");
    assert!(!debug.is_empty());
}

#[test]
fn vec_emitter_begin_record_builds_and_commits() -> Result<(), Box<dyn StdError>> {
    let memory = GlobalPool::new();
    let mut enc = BytesWriter::<Csv>::new(EmitOptions::new(), &memory)?;
    let mut pending = enc.begin_record()?;
    pending.write_field(b"x")?;
    pending.write_field(b"y")?;
    pending.finish()?;
    assert_eq!(enc.finish_vec()?, b"x,y\n");
    Ok(())
}

#[test]
fn vec_emitter_pending_record_write_null() -> Result<(), Box<dyn StdError>> {
    let memory = GlobalPool::new();
    let mut enc = BytesWriter::with_options(FormatOptions::MYSQL, EmitOptions::new(), &memory)?;
    let mut pending = enc.begin_record()?;
    pending.write_null()?;
    pending.write_field(b"v")?;
    pending.finish()?;
    assert_eq!(enc.finish_vec()?, b"\\N\tv\n");
    Ok(())
}

#[test]
fn vec_emitter_pending_record_drop_without_finish_commits_nothing() -> Result<(), Box<dyn StdError>> {
    let memory = GlobalPool::new();
    let mut enc = BytesWriter::<Csv>::new(EmitOptions::new(), &memory)?;
    {
        let mut pending = enc.begin_record()?;
        pending.write_field(b"discarded").expect("write_field is infallible");
    };
    enc.push([b"kept"])?;
    assert_eq!(enc.finish_vec()?, b"kept\n");
    Ok(())
}

#[test]
fn vec_emitter_pending_record_debug_format() {
    let memory = GlobalPool::new();
    let mut enc = BytesWriter::<Csv>::new(EmitOptions::new(), &memory).expect("valid options");
    let mut pending = enc.begin_record().expect("begin_record");
    pending.write_field(b"f1").expect("write_field is infallible");
    let debug = format!("{pending:?}");
    assert!(!debug.is_empty());
}

#[test]
fn emitter_encode_header_emits_field_names() -> Result<(), Box<dyn StdError>> {
    let memory = GlobalPool::new();
    let mut enc = IoWriter::with_options(Vec::new(), FormatOptions::CSV, EmitOptions::new(), &memory)?;
    enc.push_header::<City>()?;
    let out = finish_io(enc)?;
    assert_eq!(out, b"name,population\n");
    Ok(())
}

#[test]
fn emitter_encode_typed_record() -> Result<(), Box<dyn StdError>> {
    let memory = GlobalPool::new();
    let mut enc = IoWriter::with_options(Vec::new(), FormatOptions::CSV, EmitOptions::new(), &memory)?;
    enc.push_encoded(&City {
        name: "London".to_owned(),
        population: 9_000_000,
    })?;
    let out = finish_io(enc)?;
    assert_eq!(out, b"London,9000000\n");
    Ok(())
}

#[test]
fn emitter_encode_all_writes_multiple_typed_records() -> Result<(), Box<dyn StdError>> {
    let memory = GlobalPool::new();
    let cities = [
        City {
            name: "Paris".to_owned(),
            population: 2_200_000,
        },
        City {
            name: "Tokyo".to_owned(),
            population: 14_000_000,
        },
    ];
    let mut enc = IoWriter::with_options(Vec::new(), FormatOptions::CSV, EmitOptions::new(), &memory)?;
    enc.push_encoded_many(cities)?;
    let out = finish_io(enc)?;
    assert_eq!(out, b"Paris,2200000\nTokyo,14000000\n");
    Ok(())
}

#[test]
fn io_writer_encodes_a_derived_row() -> Result<(), Box<dyn StdError>> {
    // Exercises push_encoded() -> csv_encode() -> DirectEncodeVisitor::visit_field.
    let memory = GlobalPool::new();
    let mut enc = IoWriter::with_options(Vec::new(), FormatOptions::CSV, EmitOptions::new(), &memory)?;
    enc.push_encoded(&City {
        name: "Vienna".to_owned(),
        population: 1_900_000,
    })?;
    let out = finish_io(enc)?;
    assert_eq!(out, b"Vienna,1900000\n");
    Ok(())
}

#[test]
fn vec_emitter_encode_header_emits_field_names() -> Result<(), Box<dyn StdError>> {
    let memory = GlobalPool::new();
    let mut enc = BytesWriter::<Csv>::new(EmitOptions::new(), &memory)?;
    enc.push_header::<City>()?;
    assert_eq!(enc.finish_vec()?, b"name,population\n");
    Ok(())
}

#[test]
fn vec_emitter_encode_typed_record() -> Result<(), Box<dyn StdError>> {
    let memory = GlobalPool::new();
    let mut enc = BytesWriter::<Csv>::new(EmitOptions::new(), &memory)?;
    enc.push_encoded(&City {
        name: "Madrid".to_owned(),
        population: 3_200_000,
    })?;
    assert_eq!(enc.finish_vec()?, b"Madrid,3200000\n");
    Ok(())
}

#[test]
fn vec_emitter_encode_all_writes_multiple_typed_records() -> Result<(), Box<dyn StdError>> {
    let memory = GlobalPool::new();
    let cities = [
        City {
            name: "Seoul".to_owned(),
            population: 9_700_000,
        },
        City {
            name: "Cairo".to_owned(),
            population: 10_000_000,
        },
    ];
    let mut enc = BytesWriter::<Csv>::new(EmitOptions::new(), &memory)?;
    enc.push_encoded_many(cities)?;
    assert_eq!(enc.finish_vec()?, b"Seoul,9700000\nCairo,10000000\n");
    Ok(())
}

/// A type that produces a null field via `csv_encode`, exercising `visit_null`.
struct WithNull;

impl CsvEncode for WithNull {
    fn csv_encode<V: EncodeVisitor + ?Sized>(&self, visitor: &mut V) -> Result<(), Error> {
        visitor.visit_null(0, "nullable")?;
        visitor.visit_field(1, "other", b"val")?;
        Ok(())
    }

    fn field_names() -> &'static [&'static str] {
        &["nullable", "other"]
    }
}

#[test]
fn bytes_writer_encodes_a_typed_mysql_null() -> Result<(), Box<dyn StdError>> {
    // Exercises push_encoded() -> csv_encode() -> DirectEncodeVisitor::visit_null.
    let memory = GlobalPool::new();
    let mut enc = BytesWriter::with_options(FormatOptions::MYSQL, EmitOptions::new(), &memory)?;
    enc.push_encoded(&WithNull)?;
    assert_eq!(enc.finish_vec()?, b"\\N\tval\n");
    Ok(())
}

/// A native row whose field at `bad` carries a comma, so it cannot be written
/// under [`Quoting::Never`]. Used to place a field error at an early, middle,
/// or late position and check the record is rolled back whole.
struct CommaAt {
    fields: usize,
    bad: usize,
}

impl CsvEncode for CommaAt {
    fn csv_encode<V: EncodeVisitor + ?Sized>(&self, visitor: &mut V) -> Result<(), Error> {
        for index in 0..self.fields {
            let bytes: &[u8] = if index == self.bad { b"a,b" } else { b"ok" };
            visitor.visit_field(index, "f", bytes)?;
        }
        Ok(())
    }

    fn field_names() -> &'static [&'static str] {
        &["f", "f", "f"]
    }
}

#[test]
fn encode_field_error_is_atomic_at_every_position() -> Result<(), Box<dyn StdError>> {
    // A field error early, in the middle, or late must leave the buffer at
    // exactly its pre-record state: no partial record, prior records intact,
    // and the writer still usable afterwards.
    let memory = GlobalPool::new();
    for bad in 0..3 {
        let mut enc = BytesWriter::with_options(
            FormatOptions::CSV.quoting(Quoting::Never),
            EmitOptions::new().headers(coseva::config::WriteHeaders::None),
            &memory,
        )?;
        enc.push_encoded(&CommaAt {
            fields: 3,
            bad: usize::MAX,
        })?;

        let err = enc
            .push_encoded(&CommaAt { fields: 3, bad })
            .expect_err("a structural field must fail under Never quoting");
        assert_eq!(err.kind(), ErrorKind::Encode);
        assert!(
            enc.failure().is_none(),
            "atomic encode rejection must not poison the writer (bad field {bad})"
        );

        enc.push_encoded(&CommaAt {
            fields: 3,
            bad: usize::MAX,
        })?;
        assert_eq!(
            enc.finish_vec()?,
            b"ok,ok,ok\nok,ok,ok\n",
            "a failed encode left partial bytes (bad field {bad})"
        );
    }
    Ok(())
}

#[test]
fn encode_field_count_mismatch_is_atomic() -> Result<(), Box<dyn StdError>> {
    // A field-count rejection rolls the whole record back, just like a field
    // error, and leaves the prior record untouched.
    let memory = GlobalPool::new();
    let mut enc = BytesWriter::with_options(
        FormatOptions::CSV,
        EmitOptions::new()
            .headers(coseva::config::WriteHeaders::None)
            .field_count(FieldCount::Exact(3)),
        &memory,
    )?;
    enc.push_encoded(&CommaAt {
        fields: 3,
        bad: usize::MAX,
    })?;

    let err = enc
        .push_encoded(&CommaAt {
            fields: 2,
            bad: usize::MAX,
        })
        .expect_err("2 fields vs Exact(3) should fail");
    assert_eq!(err.kind(), ErrorKind::FieldCountMismatch { expected: 3, actual: 2 });
    assert_eq!(enc.finish_vec()?, b"ok,ok,ok\n");
    Ok(())
}

#[cfg(feature = "serde")]
#[test]
fn emitter_serialize_emits_headers_on_first_call() -> Result<(), Box<dyn StdError>> {
    let memory = GlobalPool::new();
    let mut enc = IoWriter::with_options(Vec::new(), FormatOptions::CSV, EmitOptions::new(), &memory)?;
    enc.push_serialized(&SerdeCity {
        name: "Berlin".to_owned(),
        population: 3_700_000,
    })?;
    enc.push_serialized(&SerdeCity {
        name: "Rome".to_owned(),
        population: 2_800_000,
    })?;
    let out = finish_io(enc)?;
    assert_eq!(out, b"name,population\nBerlin,3700000\nRome,2800000\n");
    Ok(())
}

#[cfg(feature = "serde")]
#[test]
fn emitter_serialize_without_headers() -> Result<(), Box<dyn StdError>> {
    let memory = GlobalPool::new();
    let mut enc = IoWriter::with_options(
        Vec::new(),
        FormatOptions::CSV,
        EmitOptions::new().headers(coseva::config::WriteHeaders::None),
        &memory,
    )?;
    enc.push_serialized(&SerdeCity {
        name: "Oslo".to_owned(),
        population: 700_000,
    })?;
    let out = finish_io(enc)?;
    assert_eq!(out, b"Oslo,700000\n");
    Ok(())
}

#[test]
#[cfg_attr(
    miri,
    ignore = "filesystem integration runs natively and under cargo careful; in-memory reader and writer tests are the manual Miri targets"
)]
fn segments_flush_buffer_without_starting_a_new_part() -> Result<(), Box<dyn StdError>> {
    #[derive(DeriveCsvEncode)]
    struct SegmentRow {
        payload: String,
    }

    let directory = common::temp_dir("segments-threshold-flush")?;
    let base = directory.path().join("segment.csv");
    let rows: Vec<_> = (0..12)
        .map(|index| SegmentRow {
            payload: format!("{index:02}-{}", "x".repeat(48)),
        })
        .collect();
    let paths = encode_to_segments(
        1 << 20,
        rows,
        FormatOptions::CSV,
        EmitOptions::new().output_chunk_size(NonZeroUsize::new(64).expect("non-zero")),
        |index| base.with_extension(format!("{index}.csv")),
    )?;

    assert_eq!(paths.len(), 1, "threshold flush must not roll the segment");
    let output = std::fs::read(&paths[0])?;
    for path in &paths {
        std::fs::remove_file(path)?;
    }
    assert!(output.starts_with(b"payload\n"));
    assert_eq!(std::str::from_utf8(&output)?.lines().count(), 13);
    assert!(output.len() > 64, "the encoded core must cross the configured flush threshold");
    Ok(())
}

#[cfg(feature = "serde")]
#[test]
fn emitter_serialize_never_quote_with_structural_field_fails() -> Result<(), Box<dyn StdError>> {
    #[derive(serde::Serialize)]
    struct Row {
        field: String,
    }
    let memory = GlobalPool::new();
    let mut enc = IoWriter::with_options(
        Vec::new(),
        FormatOptions::CSV.quoting(Quoting::Never),
        EmitOptions::new().headers(coseva::config::WriteHeaders::None),
        &memory,
    )?;
    let err = enc
        .push_serialized(&Row { field: "a,b".to_owned() })
        .expect_err("structural field should fail under Never quoting");
    assert_eq!(err.error().kind(), ErrorKind::Encode);
    Ok(())
}

#[cfg(feature = "serde")]
#[test]
fn vec_emitter_serialize_emits_headers_on_first_call() -> Result<(), Box<dyn StdError>> {
    let memory = GlobalPool::new();
    let mut enc = BytesWriter::<Csv>::new(EmitOptions::new(), &memory)?;
    enc.push_serialized(&SerdeCity {
        name: "Athens".to_owned(),
        population: 660_000,
    })?;
    enc.push_serialized(&SerdeCity {
        name: "Nairobi".to_owned(),
        population: 4_400_000,
    })?;
    assert_eq!(enc.finish_vec()?, b"name,population\nAthens,660000\nNairobi,4400000\n");
    Ok(())
}

#[cfg(feature = "serde")]
#[test]
fn vec_emitter_serialize_without_headers() -> Result<(), Box<dyn StdError>> {
    let memory = GlobalPool::new();
    let mut enc = BytesWriter::with_options(
        FormatOptions::CSV,
        EmitOptions::new().headers(coseva::config::WriteHeaders::None),
        &memory,
    )?;
    enc.push_serialized(&SerdeCity {
        name: "Lima".to_owned(),
        population: 10_700_000,
    })?;
    assert_eq!(enc.finish_vec()?, b"Lima,10700000\n");
    Ok(())
}

#[cfg(feature = "serde")]
#[test]
fn vec_emitter_serialize_never_quote_with_structural_field_fails() -> Result<(), Box<dyn StdError>> {
    #[derive(serde::Serialize)]
    struct Row {
        field: String,
    }
    let memory = GlobalPool::new();
    let mut enc = BytesWriter::with_options(
        FormatOptions::CSV.quoting(Quoting::Never),
        EmitOptions::new().headers(coseva::config::WriteHeaders::None),
        &memory,
    )?;
    let err = enc
        .push_serialized(&Row { field: "a,b".to_owned() })
        .expect_err("structural field should fail");
    assert_eq!(err.kind(), ErrorKind::Encode);
    Ok(())
}

#[cfg(feature = "serde")]
#[test]
fn vec_emitter_serialize_never_quote_headers_contain_structural_byte_fails() -> Result<(), Box<dyn StdError>> {
    // A struct whose field name contains a comma means the header itself would
    // need quoting, exercising validate_unquoted_record for headers.
    #[derive(serde::Serialize)]
    struct WeirdHeaders {
        #[serde(rename = "a,b")]
        field: String,
    }
    let memory = GlobalPool::new();
    let mut enc = BytesWriter::with_options(FormatOptions::CSV.quoting(Quoting::Never), EmitOptions::new(), &memory)?;
    let err = enc
        .push_serialized(&WeirdHeaders { field: "ok".to_owned() })
        .expect_err("header with comma should fail under Never quoting");
    assert_eq!(err.kind(), ErrorKind::Encode);
    Ok(())
}

#[cfg(feature = "serde")]
#[test]
fn vec_emitter_serialize_never_quoting_clean_fields_succeeds() -> Result<(), Box<dyn StdError>> {
    // push_serialized with Quoting::Never and fields/headers that need no quoting
    // reach the loop body and the final Ok(()) in validate_unquoted_record.
    #[derive(serde::Serialize)]
    struct Clean {
        name: String,
        age: u32,
    }
    let memory = GlobalPool::new();
    let mut enc = BytesWriter::with_options(FormatOptions::CSV.quoting(Quoting::Never), EmitOptions::new(), &memory)?;
    enc.push_serialized(&Clean {
        name: "Alice".to_owned(),
        age: 30,
    })?;
    assert_eq!(enc.finish_vec()?, b"name,age\nAlice,30\n");
    Ok(())
}

#[cfg(feature = "serde")]
#[test]
fn serialize_field_error_is_atomic_at_every_position() -> Result<(), Box<dyn StdError>> {
    // A Serde field error early, in the middle, or late rolls the record back
    // whole: the prior record survives and the writer keeps working.
    let memory = GlobalPool::new();
    for bad in 0..3 {
        let mut enc = BytesWriter::with_options(
            FormatOptions::CSV.quoting(Quoting::Never),
            EmitOptions::new().headers(coseva::config::WriteHeaders::None),
            &memory,
        )?;
        enc.push_serialized(&("ok", "ok", "ok"))?;

        let row: (&str, &str, &str) = match bad {
            0 => ("a,b", "ok", "ok"),
            1 => ("ok", "a,b", "ok"),
            _ => ("ok", "ok", "a,b"),
        };
        let err = enc
            .push_serialized(&row)
            .expect_err("a structural field must fail under Never quoting");
        assert_eq!(err.kind(), ErrorKind::Encode);

        enc.push_serialized(&("ok", "ok", "ok"))?;
        assert_eq!(
            enc.finish_vec()?,
            b"ok,ok,ok\nok,ok,ok\n",
            "a failed serialize left partial bytes (bad field {bad})"
        );
    }
    Ok(())
}

#[cfg(feature = "serde")]
#[test]
fn serialize_first_record_failure_leaves_no_header() -> Result<(), Box<dyn StdError>> {
    // When the very first record fails, the header row it would have carried
    // must not be committed either. The next clean record then emits the
    // header for the first time, proving the header state stayed pending.
    #[derive(serde::Serialize)]
    struct Row {
        name: String,
        city: String,
    }
    let memory = GlobalPool::new();
    let mut enc = RecordWriter::with_options(FormatOptions::CSV.quoting(Quoting::Never), EmitOptions::new(), &memory)?;
    let err = enc
        .push_serialized(&Row {
            name: "ok".to_owned(),
            city: "a,b".to_owned(),
        })
        .expect_err("a structural data field must fail under Never quoting");
    assert_eq!(err.kind(), ErrorKind::Encode);
    assert!(
        enc.flush()?.is_none(),
        "a failed first record must leave neither header nor data behind"
    );

    let mut out = Vec::new();
    collect_chunks(
        enc.push_serialized(&Row {
            name: "ok".to_owned(),
            city: "fine".to_owned(),
        })?,
        &mut out,
    );
    if let Some(tail) = enc.finish()? {
        out.extend_from_slice(&tail.to_vec());
    }
    assert_eq!(out, b"name,city\nok,fine\n");
    Ok(())
}

#[cfg(feature = "serde")]
#[test]
fn serialize_header_framing_failure_rolls_back_the_data() -> Result<(), Box<dyn StdError>> {
    // The data record is framed before its header; when the header itself
    // cannot be represented, the already-written data must be rolled back too,
    // leaving nothing behind.
    #[derive(serde::Serialize)]
    struct WeirdHeaders {
        #[serde(rename = "a,b")]
        field: String,
    }
    let memory = GlobalPool::new();
    let mut enc = BytesWriter::with_options(FormatOptions::CSV.quoting(Quoting::Never), EmitOptions::new(), &memory)?;
    let err = enc
        .push_serialized(&WeirdHeaders { field: "ok".to_owned() })
        .expect_err("a header comma must fail under Never quoting");
    assert_eq!(err.kind(), ErrorKind::Encode);
    assert!(
        enc.finish_vec()?.is_empty(),
        "header framing failure must roll back the data record it preceded"
    );
    Ok(())
}

#[cfg(feature = "serde")]
#[test]
fn serialize_first_record_field_count_mismatch_leaves_no_header() -> Result<(), Box<dyn StdError>> {
    // A field-count rejection on the first record must roll back the header
    // that would have been spliced ahead of it.
    #[derive(serde::Serialize)]
    struct Three {
        a: u32,
        b: u32,
        c: u32,
    }
    let memory = GlobalPool::new();
    let mut enc = BytesWriter::with_options(FormatOptions::CSV, EmitOptions::new().field_count(FieldCount::Exact(2)), &memory)?;
    let err = enc
        .push_serialized(&Three { a: 1, b: 2, c: 3 })
        .expect_err("3 fields vs Exact(2) should fail");
    assert_eq!(err.kind(), ErrorKind::FieldCountMismatch { expected: 2, actual: 3 });
    assert!(
        enc.finish_vec()?.is_empty(),
        "a first-record count mismatch must leave no header behind"
    );
    Ok(())
}

#[test]
fn emitter_push_rejects_when_pending_bytes_cannot_be_written() {
    // Records are buffered, so the sink is not touched until the buffer
    // drains; the failure surfaces at the flush that forces the write.
    // Pending bytes stay queued without poisoning the writer, and later
    // pushes try to drain pending bytes first and report the I/O error.
    let memory = GlobalPool::new();
    let mut emitter = IoWriter::with_options(
        FailingSink::new().fail_after_bytes(0, std::io::ErrorKind::Other),
        FormatOptions::CSV,
        EmitOptions::new(),
        &memory,
    )
    .expect("the default CSV format is valid");
    emitter.push([b"field"]).expect("record is buffered");
    assert!(
        matches!(emitter.flush().expect_err("budget exhausted").kind(), ErrorKind::Io(_)),
        "expected Io error"
    );
    assert!(emitter.failure().is_none());
    assert_eq!(emitter.pending().to_vec(), b"field\n");
    let second = emitter.push([b"another"]).expect_err("pending bytes still cannot drain");
    assert!(!second.record_accepted());
    assert!(matches!(second.error().kind(), ErrorKind::Io(_)), "expected Io error");
    assert_eq!(emitter.pending().to_vec(), b"field\n");
}

#[test]
fn emitter_push_nullable_rejects_when_pending_bytes_cannot_be_written() {
    let memory = GlobalPool::new();
    let mut enc = IoWriter::with_options(
        FailingSink::new().fail_after_bytes(0, std::io::ErrorKind::Other),
        FormatOptions::CSV,
        EmitOptions::new(),
        &memory,
    )
    .expect("the default CSV format is valid");
    let _ = enc.push([b"x"]);
    let _ = enc.flush();
    let err = enc.push_nullable::<_, &[u8]>([None]).expect_err("pending bytes still cannot drain");
    assert!(!err.record_accepted());
    assert!(matches!(err.error().kind(), ErrorKind::Io(_)), "{:?}", err.error().kind());
    assert!(enc.failure().is_none());
}

#[test]
fn emitter_encode_nullable_record_io_failure_mid_write() {
    let memory = GlobalPool::new();
    let mut enc = IoWriter::with_options(
        FailingSink::new().fail_after_bytes(5, std::io::ErrorKind::Other),
        FormatOptions::CSV,
        EmitOptions::new(),
        &memory,
    )
    .expect("the default CSV format is valid");
    enc.push_nullable::<_, &[u8]>([Some(&b"verylongvalue"[..])])
        .expect("record is buffered");
    let err = enc.flush().expect_err("write should fail");
    assert!(matches!(err.kind(), ErrorKind::Io(_)), "expected Io error, got {:?}", err.kind());
    assert_eq!(enc.get_ref().bytes(), b"veryl");
    assert_eq!(enc.pending().to_vec(), b"ongvalue\n");
}

#[test]
fn emitter_bom_write_failure_retains_pending_bytes() {
    let memory = GlobalPool::new();
    let mut enc = IoWriter::with_options(
        FailingSink::new().fail_after_bytes(0, std::io::ErrorKind::Other),
        FormatOptions::EXCEL,
        EmitOptions::new(),
        &memory,
    )
    .expect("valid config");
    enc.push([b"x"]).expect("record is buffered");
    let err = enc.flush().expect_err("BOM write should fail");
    assert!(matches!(err.kind(), ErrorKind::Io(_)), "expected Io error, got {:?}", err.kind());
    assert_eq!(enc.pending().to_vec(), b"\xEF\xBB\xBFx\r\n");
}

#[test]
fn emitter_encode_nullable_record_bom_write_failure() {
    let memory = GlobalPool::new();
    let mut enc = IoWriter::with_options(
        FailingSink::new().fail_after_bytes(0, std::io::ErrorKind::Other),
        FormatOptions::EXCEL,
        EmitOptions::new(),
        &memory,
    )
    .expect("valid config");
    enc.push_nullable::<_, &[u8]>([Some(&b"x"[..])]).expect("record is buffered");
    let err = enc.flush().expect_err("BOM write should fail");
    assert!(matches!(err.kind(), ErrorKind::Io(_)), "expected Io error, got {:?}", err.kind());
    assert_eq!(enc.pending().to_vec(), b"\xEF\xBB\xBFx\r\n");
}

#[test]
fn emitter_encode_nullable_record_body_write_failure() {
    // Budget allows the BOM (3 bytes) but fails on the record write.
    let memory = GlobalPool::new();
    let mut enc = IoWriter::with_options(
        FailingSink::new().fail_after_bytes(3, std::io::ErrorKind::Other),
        FormatOptions::EXCEL,
        EmitOptions::new(),
        &memory,
    )
    .expect("valid config");
    enc.push_nullable::<_, &[u8]>([Some(&b"x"[..])]).expect("record is buffered");
    let err = enc.flush().expect_err("record write should fail");
    assert!(matches!(err.kind(), ErrorKind::Io(_)), "expected Io error, got {:?}", err.kind());
    assert_eq!(enc.get_ref().bytes(), b"\xEF\xBB\xBF");
    assert_eq!(enc.pending().to_vec(), b"x\r\n");
}

#[test]
fn emitter_flush_after_io_error_retries_without_poisoning() -> Result<(), Box<dyn StdError>> {
    let memory = GlobalPool::new();
    let mut enc = IoWriter::with_options(
        FailingSink::new().fail_after_bytes(0, std::io::ErrorKind::Other),
        FormatOptions::CSV,
        EmitOptions::new(),
        &memory,
    )?;
    enc.push([b"x"])?;
    // Both flushes report the underlying I/O error without poisoning the writer.
    let err = enc.flush().expect_err("write should fail");
    assert!(matches!(err.kind(), ErrorKind::Io(_)), "{:?}", err.kind());
    let err = enc.flush().expect_err("retry still sees sink failure");
    assert!(matches!(err.kind(), ErrorKind::Io(_)), "{:?}", err.kind());
    assert!(enc.failure().is_none());

    // Once a transient sink error clears, retrying flush/finish succeeds with
    // no duplicate bytes.
    let mut recoverable = IoWriter::<_, Csv>::new(BreaksOnFirstWrite::default(), EmitOptions::new(), &memory)?;
    recoverable.push([b"x"])?;
    let err = recoverable.flush().expect_err("first write fails");
    assert!(matches!(err.kind(), ErrorKind::Io(_)), "{:?}", err.kind());
    assert_eq!(recoverable.pending().to_vec(), b"x\n");
    recoverable.finish()?;
    let sink = recoverable.into_inner().expect("finished writer");
    assert_eq!(sink.written, b"x\n");
    Ok(())
}

#[test]
fn emitter_flush_io_failure() {
    let memory = GlobalPool::new();
    let mut enc = IoWriter::with_options(
        FailingSink::new().fail_flush(std::io::ErrorKind::Other),
        FormatOptions::CSV,
        EmitOptions::new(),
        &memory,
    )
    .expect("the default CSV format is valid");
    enc.push([b"ok"]).expect("record is buffered");
    let err = enc.flush().expect_err("flush should fail");
    assert!(matches!(err.kind(), ErrorKind::Io(_)), "expected Io error, got {:?}", err.kind());
}

/// A sink whose first write fails, or panics, and whose later writes succeed.
#[derive(Default)]
struct BreaksOnFirstWrite {
    written: Vec<u8>,
    panics: bool,
    broken: bool,
}

impl std::io::Write for BreaksOnFirstWrite {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        if !self.broken {
            self.broken = true;
            if self.panics {
                unwind();
            }
            return Err(std::io::Error::other("injected first-write failure"));
        }
        self.written.extend_from_slice(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

#[test]
fn dropping_a_failed_emitter_does_not_resend_pending_bytes() -> Result<(), Box<dyn StdError>> {
    // If the caller manually drains `pending()` and drops the writer, dropping
    // does not write the same bytes a second time.
    let memory = GlobalPool::new();
    let mut sink = BreaksOnFirstWrite::default();
    let mut emitter = IoWriter::<_, Csv>::new(&mut sink, EmitOptions::new(), &memory)?;
    emitter.push(["a", "b"])?;
    emitter.flush().expect_err("the first write fails");
    let pending = emitter.pending().to_vec();
    assert_eq!(pending, b"a,b\n");
    std::io::Write::write_all(emitter.get_mut(), &pending)?;
    drop(emitter);
    assert_eq!(sink.written, b"a,b\n");
    Ok(())
}

struct InjectedPanic;

/// Unwind without the `panic!` macro, which would also print to the test log.
fn unwind() -> ! {
    std::panic::resume_unwind(Box::new(InjectedPanic))
}

fn assert_injected_panic<T>(outcome: std::thread::Result<T>, context: &str) {
    let payload = outcome.err().expect(context);
    if !payload.is::<InjectedPanic>() {
        std::panic::resume_unwind(payload);
    }
}

/// A native row whose encoder panics after framing its first field.
struct PanicsAfterFirstField;

impl CsvEncode for PanicsAfterFirstField {
    fn csv_encode<V: EncodeVisitor + ?Sized>(&self, visitor: &mut V) -> Result<(), Error> {
        visitor.visit_field(0, "name", b"London")?;
        unwind()
    }

    fn field_names() -> &'static [&'static str] {
        &["name", "population"]
    }
}

#[test]
fn an_encode_panic_leaves_nothing_to_write() -> Result<(), Box<dyn StdError>> {
    let memory = GlobalPool::new();
    let mut sink = Vec::new();
    let mut emitter = IoWriter::<_, Csv>::new(&mut sink, EmitOptions::new(), &memory)?;
    let outcome = catch_unwind(AssertUnwindSafe(|| emitter.push_encoded(&PanicsAfterFirstField)));
    assert_injected_panic(outcome, "the encoder's panic propagates");
    emitter.finish()?;
    drop(emitter);
    assert_eq!(sink, b"", "a partial record reached the sink");
    Ok(())
}

#[test]
fn an_emitter_keeps_working_after_a_caught_encode_panic() -> Result<(), Box<dyn StdError>> {
    let memory = GlobalPool::new();
    let mut emitter = BytesWriter::<Csv>::new(EmitOptions::new(), &memory)?;
    let outcome = catch_unwind(AssertUnwindSafe(|| emitter.push_encoded(&PanicsAfterFirstField)));
    assert_injected_panic(outcome, "the encoder's panic propagates");
    emitter.push(["a", "b"])?;
    assert_eq!(emitter.finish_vec()?, b"a,b\n");
    Ok(())
}

#[test]
fn a_panicking_field_iterator_commits_nothing_ahead_of_the_bom() -> Result<(), Box<dyn StdError>> {
    // The byte-order mark opens the document on the first committed record,
    // so a fragment left by an earlier panic would land behind it.
    let memory = GlobalPool::new();
    let mut emitter = BytesWriter::with_options(FormatOptions::CSV.write_bom(WriteBom::Emit), EmitOptions::new(), &memory)?;
    let fields = std::iter::once("London").chain(std::iter::from_fn(|| unwind()));
    let outcome = catch_unwind(AssertUnwindSafe(|| emitter.push(fields)));
    assert_injected_panic(outcome, "the iterator's panic propagates");
    let nullable = std::iter::once(Some("London")).chain(std::iter::from_fn(|| unwind()));
    let outcome = catch_unwind(AssertUnwindSafe(|| emitter.push_nullable(nullable)));
    assert_injected_panic(outcome, "the iterator's panic propagates");
    emitter.push(["a", "b"])?;
    assert_eq!(emitter.finish_vec()?, b"\xEF\xBB\xBFa,b\n");
    Ok(())
}

/// A Serde value whose serialization panics.
#[cfg(feature = "serde")]
struct Explodes;

#[cfg(feature = "serde")]
impl serde::Serialize for Explodes {
    fn serialize<S: serde::Serializer>(&self, _serializer: S) -> Result<S::Ok, S::Error> {
        unwind()
    }
}

/// A Serde row whose second field panics.
#[cfg(feature = "serde")]
#[derive(serde::Serialize)]
struct PanicsAtSecondField {
    name: &'static str,
    population: Explodes,
}

#[cfg(feature = "serde")]
#[test]
fn a_serialize_panic_commits_neither_the_record_nor_the_header() -> Result<(), Box<dyn StdError>> {
    let memory = GlobalPool::new();
    let mut emitter = BytesWriter::<Csv>::new(EmitOptions::new(), &memory)?;
    let row = PanicsAtSecondField {
        name: "London",
        population: Explodes,
    };
    let outcome = catch_unwind(AssertUnwindSafe(|| emitter.push_serialized(&row)));
    assert_injected_panic(outcome, "the first record's panic propagates");
    emitter.push_serialized(&SerdeCity {
        name: "Oslo".to_owned(),
        population: 700_000,
    })?;
    let outcome = catch_unwind(AssertUnwindSafe(|| emitter.push_serialized(&row)));
    assert_injected_panic(outcome, "a later record's panic propagates");
    emitter.push_serialized(&SerdeCity {
        name: "Rome".to_owned(),
        population: 2_800_000,
    })?;
    assert_eq!(emitter.finish_vec()?, b"name,population\nOslo,700000\nRome,2800000\n");
    Ok(())
}

#[test]
fn an_emitter_dropped_while_panicking_writes_nothing() {
    let memory = GlobalPool::new();
    let mut sink = Vec::new();
    let outcome = catch_unwind(AssertUnwindSafe(|| -> Result<(), Error> {
        let mut emitter = IoWriter::<_, Csv>::new(&mut sink, EmitOptions::new(), &memory)?;
        emitter.push(["a", "b"])?;
        unwind()
    }));
    assert_injected_panic(outcome, "the panic propagates");
    assert_eq!(sink, b"");
}

#[test]
fn a_sink_that_panics_mid_write_is_not_written_on_drop() -> Result<(), Box<dyn StdError>> {
    // Dropping `IoWriter` after a sink panic does not re-attempt the write;
    // the unconfirmed bytes stay in `pending()` unless the caller retries.
    let memory = GlobalPool::new();
    let mut sink = BreaksOnFirstWrite {
        panics: true,
        ..BreaksOnFirstWrite::default()
    };
    let mut emitter = IoWriter::<_, Csv>::new(&mut sink, EmitOptions::new(), &memory)?;
    emitter.push(["a", "b"])?;
    let outcome = catch_unwind(AssertUnwindSafe(|| emitter.flush()));
    assert_injected_panic(outcome, "the sink's panic propagates");
    assert_eq!(emitter.pending().to_vec(), b"a,b\n");
    drop(emitter);
    assert_eq!(sink.written, b"");
    Ok(())
}

#[test]
fn a_sink_that_writes_a_prefix_and_panics_retains_the_full_pending_record() -> Result<(), Box<dyn StdError>> {
    struct WritesPrefixThenPanics {
        written: Vec<u8>,
    }

    impl io::Write for WritesPrefixThenPanics {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            self.written.extend_from_slice(&buf[..1]);
            unwind()
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    let memory = GlobalPool::new();
    let mut sink = WritesPrefixThenPanics { written: Vec::new() };
    let mut emitter = IoWriter::<_, Csv>::new(&mut sink, EmitOptions::new(), &memory)?;
    emitter.push(["a", "b"])?;
    let outcome = catch_unwind(AssertUnwindSafe(|| emitter.flush()));
    assert_injected_panic(outcome, "the sink's panic propagates");
    assert_eq!(emitter.pending().to_vec(), b"a,b\n");
    drop(emitter);
    assert_eq!(sink.written, b"a");
    Ok(())
}

#[test]
fn emitter_finish_returns_io_error_and_into_inner_keeps_writer() {
    let memory = GlobalPool::new();
    let mut enc = IoWriter::with_options(
        FailingSink::new().fail_flush(std::io::ErrorKind::Other),
        FormatOptions::CSV,
        EmitOptions::new(),
        &memory,
    )
    .expect("the default CSV format is valid");
    enc.push([b"data"]).expect("record is buffered");
    let err = enc.finish().expect_err("flush should fail");
    assert!(matches!(err.kind(), ErrorKind::Io(_)), "{:?}", err.kind());
    let debug_str = format!("{err:?}");
    assert_ne!(debug_str, "");
    let display_str = format!("{err}");
    assert_ne!(display_str, "");
    let source = (&err as &dyn StdError).source();
    assert!(source.is_some(), "source should be Some");

    // `into_inner` returns `Err(self)` until `finish()` succeeds.
    let enc: IoWriter<'_, FailingSink> = enc.into_inner().expect_err("unfinished writer must return Err(self)");
    let sink: FailingSink = enc.into_inner_unflushed();
    assert_eq!(sink.bytes(), b"data\n");
}

/// Every message in `error`'s `source()` chain, outermost first.
fn error_chain(error: &dyn StdError) -> Vec<String> {
    std::iter::successors(Some(error), |&error| error.source())
        .map(ToString::to_string)
        .collect()
}

#[test]
fn a_reported_io_failure_shows_the_io_message_once() {
    let memory = GlobalPool::new();
    let mut emitter = IoWriter::with_options(
        FailingSink::new().fail_after_bytes(0, std::io::ErrorKind::Other),
        FormatOptions::CSV,
        EmitOptions::new(),
        &memory,
    )
    .expect("the default CSV format is valid");
    emitter.push([b"field"]).expect("record is buffered");
    let error = emitter.flush().expect_err("budget exhausted");
    let chain = error_chain(&error);
    let shown = chain.iter().filter(|text| text.contains("injected write failure")).count();
    assert_eq!(shown, 1, "{chain:?}");

    let mut emitter = IoWriter::with_options(
        FailingSink::new().fail_flush(std::io::ErrorKind::Other),
        FormatOptions::CSV,
        EmitOptions::new(),
        &memory,
    )
    .expect("the default CSV format is valid");
    emitter.push([b"data"]).expect("record is buffered");
    let error = emitter.finish().expect_err("flush should fail");
    let chain = error_chain(&error);
    let shown = chain.iter().filter(|text| text.contains("injected flush failure")).count();
    assert_eq!(shown, 1, "{chain:?}");
}

#[test]
fn emitter_into_inner_unflushed_returns_writer() {
    let memory = GlobalPool::new();
    let enc = IoWriter::with_options(
        FailingSink::new().fail_after_bytes(0, std::io::ErrorKind::Other),
        FormatOptions::CSV,
        EmitOptions::new(),
        &memory,
    )
    .expect("the default CSV format is valid");
    let _writer: FailingSink = enc.into_inner_unflushed();
}

#[test]
#[cfg_attr(
    miri,
    ignore = "filesystem integration runs natively and under cargo careful; in-memory reader and writer tests are the manual Miri targets"
)]
fn emitter_create_path_creates_and_writes_file() -> Result<(), Box<dyn StdError>> {
    let memory = GlobalPool::new();
    let path = temp_file("emitter_create_path");
    let mut enc = IoWriter::create_path(&path, FormatOptions::CSV, EmitOptions::new(), &memory)?;
    enc.push([b"col1", b"col2"])?;
    finish_io(enc)?;
    let bytes = std::fs::read(&path)?;
    assert_eq!(bytes, b"col1,col2\n");
    Ok(())
}

#[test]
#[cfg_attr(
    miri,
    ignore = "filesystem integration runs natively and under cargo careful; in-memory reader and writer tests are the manual Miri targets"
)]
fn emitter_create_path_returns_error_for_nonexistent_directory() {
    let memory = GlobalPool::new();
    let directory = common::temp_dir("emitter-missing").expect("temporary directory");
    let path = directory.path().join("missing").join("file.csv");
    let err = IoWriter::create_path(&path, FormatOptions::CSV, EmitOptions::new(), &memory).expect_err("invalid path should fail");
    assert!(matches!(err.kind(), ErrorKind::Io(_)), "expected Io error, got {:?}", err.kind());
}

/// A sink that counts writes so buffering can be observed directly.
#[derive(Debug, Default)]
struct CountingSink {
    bytes: Vec<u8>,
    writes: usize,
}

impl std::io::Write for CountingSink {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.writes += 1;
        self.bytes.extend_from_slice(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

#[test]
fn emitter_amortizes_many_records_into_few_writes() -> Result<(), Box<dyn StdError>> {
    let memory = GlobalPool::new();
    let mut enc = IoWriter::with_options(CountingSink::default(), FormatOptions::CSV, EmitOptions::new(), &memory)?;
    for _ in 0..1000 {
        enc.push([b"alpha".as_slice(), b"beta".as_slice()])?;
    }
    enc.finish()?;
    let sink = enc.into_inner().expect("finished writer");
    assert_eq!(sink.bytes.len(), 1000 * b"alpha,beta\n".len());
    // 1000 records of 11 bytes against a 64 KiB chunk size: a per-record write
    // would be 1000, and chunked writes are a small handful.
    assert!(sink.writes < 10, "expected records to be amortized, got {} writes", sink.writes);
    Ok(())
}

#[test]
fn emitter_holds_records_until_the_threshold_is_reached() -> Result<(), Box<dyn StdError>> {
    let memory = GlobalPool::new();
    let mut enc = IoWriter::with_options(Vec::<u8>::new(), FormatOptions::CSV, EmitOptions::new(), &memory)?;
    enc.push([b"x"])?;
    assert!(enc.get_ref().is_empty(), "a small record should still be buffered");
    enc.flush()?;
    assert_eq!(enc.get_ref().as_slice(), b"x\n");
    Ok(())
}

/// A sink whose contents outlive the emitter that writes to it.
#[derive(Clone, Debug, Default)]
struct SharedSink(std::rc::Rc<std::cell::RefCell<Vec<u8>>>);

impl std::io::Write for SharedSink {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0.borrow_mut().extend_from_slice(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

#[test]
fn io_writer_requires_finish_to_flush_buffered_records() -> Result<(), Box<dyn StdError>> {
    let memory = GlobalPool::new();
    let sink = SharedSink::default();
    {
        let mut enc = IoWriter::with_options(sink.clone(), FormatOptions::CSV, EmitOptions::new(), &memory)?;
        enc.push([b"dropped"])?;
        assert!(sink.0.borrow().is_empty(), "the record should still be buffered");
    }
    assert!(sink.0.borrow().is_empty(), "dropping without finish must not implicitly write");

    let mut enc = IoWriter::with_options(sink.clone(), FormatOptions::CSV, EmitOptions::new(), &memory)?;
    enc.push([b"kept"])?;
    enc.finish()?;
    assert_eq!(sink.0.borrow().as_slice(), b"kept\n");
    Ok(())
}

#[test]
fn into_inner_unflushed_discards_buffered_records() {
    // The unflushed escape hatch is documented to commit nothing, so the
    // buffered record must not reappear when the writer is torn down.
    let memory = GlobalPool::new();
    let sink = SharedSink::default();
    {
        let mut enc =
            IoWriter::with_options(sink.clone(), FormatOptions::CSV, EmitOptions::new(), &memory).expect("the default CSV format is valid");
        enc.push([b"dropped"]).expect("record is buffered");
        let _recovered = enc.into_inner_unflushed();
    }
    assert!(sink.0.borrow().is_empty());
}

#[test]
fn a_record_larger_than_the_threshold_is_written_in_chunks() -> Result<(), Box<dyn StdError>> {
    let memory = GlobalPool::new();
    let threshold = 64;
    let mut enc = IoWriter::with_options(
        Vec::<u8>::new(),
        FormatOptions::CSV,
        EmitOptions::new().output_chunk_size(NonZeroUsize::new(threshold).expect("non-zero")),
        &memory,
    )?;
    let huge = vec![b'z'; 8 * 1024];
    enc.push([huge.as_slice()])?;
    // Full chunks of an oversized record drain immediately without waiting for
    // an explicit flush; only the sub-chunk tail stays buffered.
    let expected_full_bytes = ((huge.len() + 1) / threshold) * threshold;
    assert_eq!(enc.get_ref().len(), expected_full_bytes);
    // Following records must still be encodable and correct.
    enc.push([b"after"])?;
    let out = finish_io(enc)?;
    assert_eq!(out.len(), huge.len() + 1 + b"after\n".len());
    assert!(out.starts_with(&huge));
    assert!(out.ends_with(b"\nafter\n"));
    Ok(())
}

#[test]
fn buffered_output_round_trips_across_a_drain_boundary() -> Result<(), Box<dyn StdError>> {
    // Records that straddle a chunk boundary must not be split or duplicated,
    // so parse the output back and compare it to what was written.
    let memory = GlobalPool::new();
    let mut enc = IoWriter::with_options(
        Vec::<u8>::new(),
        FormatOptions::CSV,
        EmitOptions::new().output_chunk_size(NonZeroUsize::new(17).expect("non-zero")),
        &memory,
    )?;
    let expected: Vec<Vec<String>> = (0..200)
        .map(|index| vec![format!("row{index}"), format!("value,{index}"), "plain".to_owned()])
        .collect();
    for record in &expected {
        enc.push(record.iter().map(String::as_bytes))?;
    }
    let encoded = finish_io(enc)?;

    let mut parser = SliceReader::with_options(&encoded, FormatOptions::CSV, ParseOptions::new().headers(Headers::None))?;
    let mut round_tripped = Vec::new();
    let mut record = TextRecord::new();
    while let Some(mut line) = parser.next_line()? {
        line.read_text_record_into(&mut record)?;
        round_tripped.push(record.iter().map(str::to_owned).collect::<Vec<_>>());
    }
    assert_eq!(round_tripped, expected);
    Ok(())
}

#[test]
fn io_emitter_reclaims_capacity_grown_by_one_huge_record() -> Result<(), Box<dyn StdError>> {
    // Draining hands back pooled chunks after an outlier record; the records
    // written afterwards must be unaffected.
    let memory = GlobalPool::new();
    let mut enc = IoWriter::with_options(Vec::<u8>::new(), FormatOptions::CSV, EmitOptions::new(), &memory)?;
    enc.push([vec![b'q'; 256 * 1024].as_slice()])?;
    enc.flush()?;
    for _ in 0..8 {
        enc.push([b"small"])?;
        enc.flush()?;
    }
    assert!(enc.get_ref().ends_with(b"small\n"));
    Ok(())
}

#[test]
fn vec_emitter_keeps_output_intact_across_an_outlier_record() -> Result<(), Box<dyn StdError>> {
    // An outlier record must not disturb what surrounds it.
    let memory = GlobalPool::new();
    let mut enc = BytesWriter::<Csv>::new(EmitOptions::new(), &memory)?;
    let huge = vec![b'x'; 64 * 1024];
    enc.push([huge.as_slice()])?;
    enc.push([b"after".as_slice()])?;
    let output = enc.finish_vec()?;
    assert!(output.starts_with(&huge));
    assert!(output.ends_with(b"after\n"));
    Ok(())
}

#[test]
fn bytes_writer_each_encoding_surface_propagates_field_count_errors_and_remains_reusable() {
    struct Row;
    impl CsvEncode for Row {
        fn csv_encode<V: EncodeVisitor + ?Sized>(&self, visitor: &mut V) -> Result<(), Error> {
            visitor.visit_field(0, "name", b"value")
        }
        fn field_names() -> &'static [&'static str] {
            &["name"]
        }
    }

    let memory = GlobalPool::new();
    for surface in 0..8 {
        let mut writer = BytesWriter::<Csv>::new(EmitOptions::new().field_count(FieldCount::Exact(2)), &memory).unwrap();
        let error = match surface {
            0 => writer.push(["one"]).unwrap_err(),
            1 => writer.push_slices(&[b"one"]).unwrap_err(),
            2 => writer.push_nullable([Some("one")]).unwrap_err(),
            3 => writer.push_byte_record(&ByteRecord::from_iter(["one"])).unwrap_err(),
            4 => writer.push_text_record(&TextRecord::from_iter(["one"])).unwrap_err(),
            5 => writer.push_header::<Row>().unwrap_err(),
            6 => writer.push_encoded(&Row).unwrap_err(),
            _ => writer.push_encoded_many([Row]).unwrap_err(),
        };
        assert_eq!(error.kind(), ErrorKind::FieldCountMismatch { expected: 2, actual: 1 });
        assert!(writer.failure().is_none());
        writer.push(["valid", "row"]).unwrap();
        assert_eq!(writer.finish_vec().unwrap(), b"valid,row\n");
    }
}

#[test]
fn bytes_writer_pending_guards_propagate_deferred_errors_without_collecting_a_partial_record() {
    let memory = GlobalPool::new();
    let mut writer = BytesWriter::with_options(FormatOptions::CSV.quoting(Quoting::Never), EmitOptions::new(), &memory).unwrap();
    writer.push(["kept"]).unwrap();
    let mut pending = writer.begin_record().unwrap();
    pending.write_field("bad,field").unwrap();
    pending.write_null().unwrap();
    assert!(format!("{pending:?}").contains("pending: PendingRecord"));
    assert_eq!(pending.finish().unwrap_err().kind(), ErrorKind::Encode);
    {
        let mut pending = writer.begin_record().unwrap();
        pending.write_field("discarded").unwrap();
    }
    writer.push(["after"]).unwrap();
    assert_eq!(writer.finish_string().unwrap(), "kept\nafter\n");
}

#[test]
fn bytes_writer_constructors_return_invalid_chunk_size_instead_of_panicking_or_allocating() {
    let memory = GlobalPool::new();
    let options = EmitOptions::new().output_chunk_size(NonZeroUsize::new(isize::MAX as usize + 1).unwrap());
    assert_eq!(
        BytesWriter::<Csv>::new(options, &memory).unwrap_err().kind(),
        ErrorKind::Configuration
    );
}

#[test]
fn encode_nullable_record_with_a_bad_field_count_commits_nothing() -> Result<(), Box<dyn StdError>> {
    // A rejected record must leave no partial bytes behind, otherwise the
    // buffered output would be corrupted by a recoverable user error.
    let memory = GlobalPool::new();
    let mut enc = IoWriter::with_options(
        Vec::new(),
        FormatOptions::CSV,
        EmitOptions::new().field_count(FieldCount::Exact(2)),
        &memory,
    )?;
    enc.push_nullable([Some(b"a".as_slice()), Some(b"b".as_slice())])?;
    let error = enc
        .push_nullable([Some(b"only-one".as_slice())])
        .expect_err("a short record must be rejected");
    assert!(matches!(
        error.error().kind(),
        ErrorKind::FieldCountMismatch { expected: 2, actual: 1 }
    ));
    let output = finish_io(enc)?;
    assert_eq!(output, b"a,b\n", "the rejected record must not appear");
    Ok(())
}

#[test]
fn record_writer_flush_releases_buffered_bytes() -> Result<(), Box<dyn StdError>> {
    // Flushing emits any buffered partial chunk so a caller draining per
    // record still sees one continuous document.
    let memory = GlobalPool::new();
    let mut emitter = RecordWriter::<Csv>::new(EmitOptions::new(), &memory)?;
    let mut written = Vec::new();
    for row in [["a", "b"], ["c", "d"]] {
        collect_chunks(emitter.push(row)?, &mut written);
        if let Some(chunk) = emitter.flush()? {
            written.extend_from_slice(&chunk.to_vec());
        }
        assert!(emitter.flush()?.is_none(), "flush must release the buffered bytes");
    }
    assert!(emitter.finish()?.is_none());
    assert_eq!(written, b"a,b\nc,d\n");
    Ok(())
}

#[test]
fn record_writer_flush_does_not_reopen_the_document() -> Result<(), Box<dyn StdError>> {
    // The byte-order mark is a once-per-document decision. Flushing bytes the
    // caller has already written must not cause a second mark to be emitted.
    let memory = GlobalPool::new();
    let mut emitter = RecordWriter::with_options(FormatOptions::CSV.write_bom(WriteBom::Emit), EmitOptions::new(), &memory)?;
    let mut written = Vec::new();
    collect_chunks(emitter.push(["a"])?, &mut written);
    if let Some(chunk) = emitter.flush()? {
        written.extend_from_slice(&chunk.to_vec());
    }
    collect_chunks(emitter.push(["b"])?, &mut written);
    if let Some(tail) = emitter.finish()? {
        written.extend_from_slice(&tail.to_vec());
    }
    assert_eq!(written, b"\xEF\xBB\xBFa\nb\n");
    Ok(())
}

#[test]
fn record_writer_emits_no_bom_when_every_record_is_rejected() -> Result<(), Box<dyn StdError>> {
    // A mark introduces a document. If nothing was ever encoded there is no
    // document, so the output must be empty rather than a lone mark.
    let memory = GlobalPool::new();
    let mut emitter = RecordWriter::with_options(
        FormatOptions::CSV.quoting(Quoting::Never).write_bom(WriteBom::Emit),
        EmitOptions::new(),
        &memory,
    )?;
    emitter.push(["a,b"]).expect_err("an ambiguous field must be rejected");
    assert!(emitter.finish()?.is_none(), "a rejected record must not open the document");
    Ok(())
}

#[test]
fn record_writer_rolls_back_a_rejected_nullable_record() -> Result<(), Box<dyn StdError>> {
    // A record rejected part-way through encoding must leave no bytes behind,
    // otherwise the next record is appended onto a partial one.
    let memory = GlobalPool::new();
    let mut emitter = RecordWriter::with_options(FormatOptions::CSV.quoting(Quoting::Never), EmitOptions::new(), &memory)?;
    let mut out = Vec::new();
    collect_chunks(emitter.push_nullable([Some("valid")])?, &mut out);
    emitter
        .push_nullable([Some("partial"), Some("a,b")])
        .expect_err("an ambiguous field must be rejected");
    collect_chunks(emitter.push_nullable([Some("after")])?, &mut out);
    if let Some(tail) = emitter.finish()? {
        out.extend_from_slice(&tail.to_vec());
    }
    assert_eq!(out, b"valid\nafter\n");
    Ok(())
}

#[test]
fn vec_emitter_rolls_back_a_rejected_nullable_record() -> Result<(), Box<dyn StdError>> {
    // The same guarantee through the in-memory wrapper. Rollback happens
    // inside the field loop, so it holds no matter which layer reports it.
    let memory = GlobalPool::new();
    let mut emitter = BytesWriter::with_options(FormatOptions::CSV.quoting(Quoting::Never), EmitOptions::new(), &memory)?;
    emitter.push_nullable([Some("valid")])?;
    emitter
        .push_nullable([Some("partial"), Some("a,b")])
        .expect_err("an ambiguous field must be rejected");
    assert_eq!(emitter.finish_vec()?, b"valid\n");
    Ok(())
}

#[test]
fn record_writer_pending_record_commits_only_on_finish() -> Result<(), Box<dyn StdError>> {
    // Dropping the guard must discard the fields it collected.
    let memory = GlobalPool::new();
    let mut emitter = RecordWriter::<Csv>::new(EmitOptions::new(), &memory)?;
    {
        let mut pending = emitter.begin_record()?;
        pending.write_field("discarded")?;
    };
    assert!(emitter.flush()?.is_none());
    let mut out = Vec::new();
    let mut pending = emitter.begin_record()?;
    pending.write_field("kept")?;
    pending.write_null()?;
    collect_chunks(pending.finish()?, &mut out);
    if let Some(tail) = emitter.finish()? {
        out.extend_from_slice(&tail.to_vec());
    }
    assert_eq!(out, b"kept,\n");
    Ok(())
}

#[test]
fn record_writer_cancels_when_chunks_iterator_is_dropped_early() -> Result<(), Box<dyn StdError>> {
    let memory = GlobalPool::new();
    let options = EmitOptions::new().output_chunk_size(NonZeroUsize::new(4).expect("non-zero"));
    let mut emitter = RecordWriter::<Csv>::new(options, &memory)?;
    {
        let mut chunks = emitter.push(["alpha", "beta"])?;
        // Take one chunk and drop the iterator before it yields `None`.
        let first = chunks.next().expect("first chunk");
        assert_eq!(first.len(), 4);
    }
    assert_eq!(emitter.failure().map(Error::kind), Some(ErrorKind::Cancelled));
    assert_eq!(
        emitter
            .push(["more"])
            .expect_err("cancelled writer must reject further pushes")
            .kind(),
        ErrorKind::Cancelled
    );
    assert_eq!(
        emitter.finish().expect_err("cancelled writer must fail finish").kind(),
        ErrorKind::Cancelled
    );
    Ok(())
}

#[cfg(feature = "serde")]
#[test]
fn in_memory_emitters_do_not_repeat_serde_headers_when_resuming() -> Result<(), Box<dyn StdError>> {
    let memory = GlobalPool::new();
    let existing = b"name,population\nBerlin,3700000\n";
    let city = SerdeCity {
        name: "Rome".to_owned(),
        population: 2_800_000,
    };

    let mut cursor = IoWriter::append(Cursor::new(existing.to_vec()), FormatOptions::CSV, EmitOptions::new(), &memory)?;
    cursor.push_serialized(&city)?;
    assert_eq!(finish_io(cursor)?.into_inner(), b"name,population\nBerlin,3700000\nRome,2800000\n");
    Ok(())
}

#[test]
fn record_writer_drains_chunks_for_one_huge_record() -> Result<(), Box<dyn StdError>> {
    let memory = GlobalPool::new();
    let mut emitter = RecordWriter::<Csv>::new(EmitOptions::new(), &memory)?;
    let huge = vec![b'x'; 512 * 1024];
    let mut chunk_count = 0usize;
    let mut drained_bytes = 0usize;
    for chunk in emitter.push([huge.as_slice()])? {
        chunk_count += 1;
        drained_bytes += chunk.len();
    }
    assert!(chunk_count >= 8, "a 512 KiB record should produce at least 8 full 64 KiB chunks");
    if let Some(tail) = emitter.flush()? {
        drained_bytes += tail.len();
    }
    assert_eq!(drained_bytes, huge.len() + 1);

    let mut after = Vec::new();
    collect_chunks(emitter.push([b"after".as_slice()])?, &mut after);
    if let Some(tail) = emitter.finish()? {
        after.extend_from_slice(&tail.to_vec());
    }
    assert_eq!(after, b"after\n");
    Ok(())
}

#[test]
fn all_three_emitters_produce_identical_bytes() -> Result<(), Box<dyn StdError>> {
    // IoWriter and BytesWriter are adapters over RecordWriter, so any divergence
    // between the three is a defect rather than a configuration difference.
    let memory = GlobalPool::new();
    let rows: [[&str; 3]; 4] = [
        ["plain", "with,comma", "with\"quote"],
        ["with\nnewline", "", " leading"],
        ["trailing ", "unicode: é", "tab\there"],
        ["a", "b", "c"],
    ];
    let format = FormatOptions::CSV.write_bom(WriteBom::Emit);

    let mut record_writer = RecordWriter::with_options(format, EmitOptions::new(), &memory)?;
    let mut bytes_writer = BytesWriter::with_options(format, EmitOptions::new(), &memory)?;
    let mut io_writer = IoWriter::with_options(Vec::new(), format, EmitOptions::new(), &memory)?;
    let mut expected = Vec::new();
    for row in rows {
        collect_chunks(record_writer.push(row)?, &mut expected);
        bytes_writer.push(row)?;
        io_writer.push(row)?;
    }
    if let Some(tail) = record_writer.finish()? {
        expected.extend_from_slice(&tail.to_vec());
    }

    assert_eq!(bytes_writer.finish_vec()?, expected);
    assert_eq!(finish_io(io_writer)?, expected);
    Ok(())
}

#[test]
fn record_writer_dynamic_matches_static_new() -> Result<(), Box<dyn StdError>> {
    let memory = GlobalPool::new();
    let mut dynamic = RecordWriter::with_options(FormatOptions::CSV, EmitOptions::new(), &memory)?;
    let mut static_w = RecordWriter::<Csv>::new(EmitOptions::new(), &memory)?;
    let mut out_dynamic = Vec::new();
    let mut out_static = Vec::new();
    collect_chunks(dynamic.push(["a", "b"])?, &mut out_dynamic);
    collect_chunks(static_w.push(["a", "b"])?, &mut out_static);
    if let Some(tail) = dynamic.finish()? {
        out_dynamic.extend_from_slice(&tail.to_vec());
    }
    if let Some(tail) = static_w.finish()? {
        out_static.extend_from_slice(&tail.to_vec());
    }
    assert_eq!(out_dynamic, out_static);
    Ok(())
}

#[test]
fn record_writer_pending_record_debug_formats_and_commits() -> Result<(), Box<dyn StdError>> {
    let memory = GlobalPool::new();
    let mut emitter = RecordWriter::<Csv>::new(EmitOptions::new(), &memory)?;
    let mut pending = emitter.begin_record()?;
    pending.write_field("one")?;
    pending.write_field("two")?;
    assert!(!format!("{pending:?}").is_empty());
    let mut out = Vec::new();
    collect_chunks(pending.finish()?, &mut out);
    if let Some(tail) = emitter.finish()? {
        out.extend_from_slice(&tail.to_vec());
    }
    assert_eq!(out, b"one,two\n");
    Ok(())
}

/// The three static `::<Csv>::new` writer constructors emit standard CSV bytes.
#[test]
fn static_csv_constructors_emit_expected_bytes() {
    const EXPECTED: &[u8] = b"Boston,650706\n";
    let memory = GlobalPool::new();

    let mut io = IoWriter::<_, Csv>::new(Vec::new(), EmitOptions::new(), &memory).expect("valid options");
    io.push(["Boston", "650706"]).expect("emits");
    assert_eq!(finish_io(io).expect("drains"), EXPECTED);

    let mut bytes = BytesWriter::<Csv>::new(EmitOptions::new(), &memory).expect("valid options");
    bytes.push(["Boston", "650706"]).expect("emits");
    assert_eq!(bytes.finish_vec().expect("finishes"), EXPECTED);

    let mut raw = RecordWriter::<Csv>::new(EmitOptions::new(), &memory).expect("valid options");
    let mut out = Vec::new();
    collect_chunks(raw.push(["Boston", "650706"]).expect("emits"), &mut out);
    if let Some(tail) = raw.finish().expect("finishes") {
        out.extend_from_slice(&tail.to_vec());
    }
    assert_eq!(out, EXPECTED);
}

#[test]
fn non_null_raw_entry_points_emit_identical_bytes() {
    const EXPECTED: &[u8] = b"\"first,field\",\"say \"\"hello\"\"\",\"line\nbreak\"\n";
    let fields: [&[u8]; 3] = [b"first,field", b"say \"hello\"", b"line\nbreak"];
    let memory = GlobalPool::new();

    let mut slices = BytesWriter::<Csv>::new(EmitOptions::new(), &memory).expect("valid options");
    slices.push_slices(&fields).expect("slices emit");
    assert_eq!(slices.finish_vec().expect("finishes"), EXPECTED);

    let mut record = BytesWriter::<Csv>::new(EmitOptions::new(), &memory).expect("valid options");
    record.push(fields).expect("record emits");
    assert_eq!(record.finish_vec().expect("finishes"), EXPECTED);

    let byte_record: ByteRecord = fields.into_iter().collect();
    let mut bytes = BytesWriter::<Csv>::new(EmitOptions::new(), &memory).expect("valid options");
    bytes.push_byte_record(&byte_record).expect("byte record emits");
    assert_eq!(bytes.finish_vec().expect("finishes"), EXPECTED);

    let text_record: TextRecord = ["first,field", "say \"hello\"", "line\nbreak"].into_iter().collect();
    let mut text = BytesWriter::<Csv>::new(EmitOptions::new(), &memory).expect("valid options");
    text.push_text_record(&text_record).expect("text record emits");
    assert_eq!(text.finish_vec().expect("finishes"), EXPECTED);
}

#[test]
fn a_sink_that_fails_mid_document_reports_no_csv_position() {
    let memory = GlobalPool::new();
    let mut emitter = IoWriter::with_options(
        FailingSink::new().fail_after_bytes(12, std::io::ErrorKind::BrokenPipe),
        FormatOptions::CSV,
        EmitOptions::new(),
        &memory,
    )
    .expect("the default CSV format is valid");
    for _ in 0..4 {
        emitter.push([b"abc", b"def"]).expect("record is buffered");
    }
    let error = emitter.flush().expect_err("the sink takes only two records");
    assert_eq!(error.kind(), ErrorKind::Io(std::io::ErrorKind::BrokenPipe));
    assert!(!error.location().is_known(), "{error:?} claims a CSV position");
    assert!(!error.to_string().starts_with("CSV error at"), "{error}");
}

/// Write `records` under `format` with no header record.
fn write_headerless(records: &[&[&str]], format: FormatOptions) -> Result<Vec<u8>, Error> {
    let memory = GlobalPool::new();
    let mut emitter = BytesWriter::with_options(format, EmitOptions::new().headers(coseva::config::WriteHeaders::None), &memory)?;
    for record in records {
        emitter.push(*record)?;
    }
    emitter.finish_vec()
}

/// Read `input` under `format` with no header record.
fn read_headerless(input: &[u8], format: FormatOptions) -> Result<Vec<Vec<String>>, Error> {
    let mut parser = SliceReader::with_options(input, format, ParseOptions::new().headers(Headers::None))?;
    let mut records = Vec::new();
    while let Some(mut line) = parser.next_line()? {
        records.push(
            line.record()?
                .iter()
                .map(|field| String::from_utf8_lossy(field).into_owned())
                .collect(),
        );
    }
    Ok(records)
}

#[test]
fn trimmed_csv_quotes_edge_whitespace_so_it_reads_back() -> Result<(), Box<dyn StdError>> {
    let memory = GlobalPool::new();
    let records: &[&[&str]] = &[&[" a", "b ", "\tc\r", "d e", " "]];
    let written = write_headerless(records, FormatOptions::TRIMMED_CSV)?;
    assert_eq!(written, b"\" a\",\"b \",\"\tc\r\",d e,\" \"\n");
    assert_eq!(read_headerless(&written, FormatOptions::TRIMMED_CSV)?, records);

    let mut io = IoWriter::with_options(
        Vec::new(),
        FormatOptions::TRIMMED_CSV,
        EmitOptions::new().headers(coseva::config::WriteHeaders::None),
        &memory,
    )?;
    io.push(records[0])?;
    assert_eq!(finish_io(io)?, written);

    let mut raw = RecordWriter::with_options(
        FormatOptions::TRIMMED_CSV,
        EmitOptions::new().headers(coseva::config::WriteHeaders::None),
        &memory,
    )?;
    let mut raw_out = Vec::new();
    collect_chunks(raw.push(records[0])?, &mut raw_out);
    if let Some(tail) = raw.finish()? {
        raw_out.extend_from_slice(&tail.to_vec());
    }
    assert_eq!(raw_out, written);
    Ok(())
}

#[test]
fn typed_encoding_quotes_edge_whitespace_the_format_trims() -> Result<(), Box<dyn StdError>> {
    let memory = GlobalPool::new();
    let mut emitter = BytesWriter::with_options(
        FormatOptions::TRIMMED_CSV,
        EmitOptions::new().headers(coseva::config::WriteHeaders::None),
        &memory,
    )?;
    emitter.push_encoded(&City {
        name: " Boston ".to_owned(),
        population: 650_706,
    })?;
    assert_eq!(emitter.finish_vec()?, b"\" Boston \",650706\n");
    Ok(())
}

#[cfg(feature = "serde")]
#[test]
fn serde_serialization_quotes_edge_whitespace_the_format_trims() -> Result<(), Box<dyn StdError>> {
    let memory = GlobalPool::new();
    let mut emitter = BytesWriter::with_options(
        FormatOptions::TRIMMED_CSV,
        EmitOptions::new().headers(coseva::config::WriteHeaders::None),
        &memory,
    )?;
    emitter.push_serialized(&SerdeCity {
        name: "Boston\t".to_owned(),
        population: 650_706,
    })?;
    assert_eq!(emitter.finish_vec()?, b"\"Boston\t\",650706\n");
    Ok(())
}

#[test]
fn python_csv_quotes_a_space_after_a_delimiter() -> Result<(), Box<dyn StdError>> {
    // Unlike Python's `csv` module, Coseva skips spaces only after a delimiter
    // and preserves leading spaces at the start of the first field, so the
    // first field's leading space and a trailing space survive unquoted.
    let records: &[&[&str]] = &[&[" a", " b", "c ", "  "]];
    let written = write_headerless(records, FormatOptions::PYTHON_CSV)?;
    assert_eq!(written, b" a,\" b\",c ,\"  \"\n");
    assert_eq!(read_headerless(&written, FormatOptions::PYTHON_CSV)?, records);
    Ok(())
}

#[test]
fn a_format_that_cannot_quote_refuses_edge_whitespace_it_would_lose() {
    let escaped_skip = FormatOptions::PYTHON_ESCAPED.initial_space(coseva::config::InitialSpace::Skip);
    let escaped_trim = FormatOptions::PYTHON_ESCAPED.trim(Whitespace::ALL.unquoted_only());
    let never_trim = FormatOptions::CSV.trim(Whitespace::ALL.unquoted_only()).quoting(Quoting::Never);
    for (format, record) in [(escaped_skip, ["a", " b"]), (escaped_trim, ["a ", "b"]), (never_trim, ["a", "\tb"])] {
        let error = write_headerless(&[&record], format).expect_err("the parser would strip the whitespace");
        assert_eq!(error.kind(), ErrorKind::Encode, "{format:?}");
    }
    // A first field's leading space survives `skip_initial_space` unquoted.
    assert_eq!(write_headerless(&[&[" a", "b"]], escaped_skip).expect("nothing is lost"), b" a,b\n");
}

#[cfg(feature = "std")]
fn test_directory(name: &str) -> tempfile::TempDir {
    tempfile::Builder::new()
        .prefix(name)
        .tempdir()
        .expect("create temporary test directory")
}

#[test]
#[cfg(feature = "std")]
#[cfg_attr(
    miri,
    ignore = "filesystem integration runs natively and under cargo careful; in-memory reader and writer tests are the manual Miri targets"
)]
fn segment_buffer_threshold_controls_when_bytes_reach_the_file() {
    #[derive(Clone, Copy)]
    struct Row(u32);

    impl CsvEncode for Row {
        fn csv_encode<V: EncodeVisitor + ?Sized>(&self, visitor: &mut V) -> Result<(), Error> {
            visitor.visit_field(0, "value", self.0.to_string().as_bytes())
        }

        fn field_names() -> &'static [&'static str] {
            &["value"]
        }
    }

    fn length_before_second_record(capacity: usize, name: &str) -> u64 {
        let directory = test_directory(name);
        let path = directory.path().join("part.csv");
        let mut next = 0_u32;
        let mut observed = None;
        let rows = core::iter::from_fn(|| {
            if next == 1 {
                observed = Some(std::fs::metadata(&path).expect("segment exists").len());
            }
            if next == 2 {
                return None;
            }
            next += 1;
            Some(Row(next))
        });

        encode_to_segments(
            100,
            rows,
            FormatOptions::CSV,
            EmitOptions::new()
                .headers(coseva::config::WriteHeaders::None)
                .output_chunk_size(NonZeroUsize::new(capacity).expect("non-zero")),
            |_| path.clone(),
        )
        .expect("segments are generated");
        observed.expect("the iterator inspected the second record boundary")
    }

    assert_eq!(length_before_second_record(8, "buffer-not-ready"), 0);
    assert_eq!(length_before_second_record(2, "buffer-ready"), 2);
}

#[test]
#[cfg(feature = "std")]
fn zero_segment_size_returns_configuration_error() {
    struct Row;
    impl CsvEncode for Row {
        fn csv_encode<V: EncodeVisitor + ?Sized>(&self, _visitor: &mut V) -> Result<(), Error> {
            Ok(())
        }

        fn field_names() -> &'static [&'static str] {
            &[]
        }
    }

    let error = encode_to_segments::<_, _, Row, _>(0, Vec::new(), FormatOptions::CSV, EmitOptions::new(), |_| PathBuf::from("unused"))
        .expect_err("zero is not a valid segment size");
    assert_eq!(error.kind(), ErrorKind::Configuration);
}

#[test]
#[cfg(feature = "std")]
#[cfg_attr(
    miri,
    ignore = "filesystem integration runs natively and under cargo careful; in-memory reader and writer tests are the manual Miri targets"
)]
fn segments_check_data_width_against_the_header() {
    struct Row;

    impl CsvEncode for Row {
        fn csv_encode<V: EncodeVisitor + ?Sized>(&self, visitor: &mut V) -> Result<(), Error> {
            visitor.visit_field(0, "a", b"1")?;
            visitor.visit_field(1, "b", b"2")?;
            visitor.visit_field(2, "c", b"3")
        }

        fn field_names() -> &'static [&'static str] {
            &["a", "b"]
        }
    }

    let options = EmitOptions::new().field_count(coseva::config::FieldCount::MatchFirst);
    let mismatch = ErrorKind::FieldCountMismatch { expected: 2, actual: 3 };
    let whole = encode_to_vec([Row], FormatOptions::CSV, options).expect_err("the data is wider than the header");
    assert_eq!(whole.kind(), mismatch);

    let directory = test_directory("segment-width");
    let segmented = encode_to_segments(1024, [Row], FormatOptions::CSV, options, |index| {
        directory.path().join(format!("part-{index}.csv"))
    })
    .expect_err("the data is wider than the header");
    assert_eq!(segmented.kind(), mismatch);
}

#[test]
#[cfg(feature = "serde")]
#[cfg_attr(
    miri,
    ignore = "filesystem integration runs natively and under cargo careful; in-memory reader and writer tests are the manual Miri targets"
)]
fn test_serialize_to_vec() {
    let items = [("a", 1), ("b", 2)];
    let res = serialize_to_vec(items, FormatOptions::CSV, EmitOptions::new()).unwrap();
    assert_eq!(res, b"a,1\nb,2\n");

    #[cfg(feature = "std")]
    {
        let mut writer = Vec::new();
        serialize_to_writer(&mut writer, items, FormatOptions::CSV, EmitOptions::new()).unwrap();
        assert_eq!(writer, res);
        let directory = test_directory("serialize");
        let path = directory.path().join("coseva_test_ser_path.csv");
        serialize_to_path(&path, items, FormatOptions::CSV, EmitOptions::new()).unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), res);
    }
}

#[derive(Clone, DeriveCsvEncode)]
struct GenerateErrorRow {
    a: u32,
    b: &'static str,
}

#[test]
fn encode_to_memory_rejects_invalid_format_options() {
    let items = [GenerateErrorRow { a: 1, b: "x" }];
    let invalid_fmt = FormatOptions::CSV.delimiter(b'"').quote(b'"');
    let options = EmitOptions::new();

    assert_eq!(
        encode_to_vec(items.clone(), invalid_fmt, options)
            .expect_err("invalid format")
            .kind(),
        ErrorKind::Configuration
    );
    #[cfg(feature = "std")]
    {
        assert_eq!(
            encode_to_writer(Vec::new(), items.clone(), invalid_fmt, options)
                .expect_err("invalid format")
                .kind(),
            ErrorKind::Configuration
        );
        assert_eq!(
            encode_to_segments(100, items, invalid_fmt, options, |_| PathBuf::from("unused"))
                .expect_err("invalid format")
                .kind(),
            ErrorKind::Configuration
        );
    }
}

#[test]
#[cfg(feature = "std")]
#[cfg_attr(
    miri,
    ignore = "filesystem integration runs natively and under cargo careful; in-memory reader and writer tests are the manual Miri targets"
)]
fn encode_to_filesystem_reports_missing_directory() {
    let items = [GenerateErrorRow { a: 1, b: "x" }];
    let options = EmitOptions::new();
    let directory = test_directory("errors-missing");
    let missing = directory.path().join("missing").join("test.csv");

    assert_eq!(
        encode_to_path(&missing, items.clone(), FormatOptions::CSV, options)
            .expect_err("missing directory")
            .kind(),
        ErrorKind::Io(io::ErrorKind::NotFound)
    );
    assert_eq!(
        encode_append_path(&missing, items.clone(), FormatOptions::CSV, options)
            .expect_err("missing directory")
            .kind(),
        ErrorKind::Io(io::ErrorKind::NotFound)
    );
    assert_eq!(
        encode_to_segments(100, items, FormatOptions::CSV, options, |_| &missing)
            .expect_err("missing directory")
            .kind(),
        ErrorKind::Io(io::ErrorKind::NotFound)
    );
}

#[test]
fn encode_to_memory_reports_field_count_mismatch() {
    let items = [GenerateErrorRow { a: 1, b: "x" }];
    let mismatch = ErrorKind::FieldCountMismatch { expected: 5, actual: 2 };
    let fc_options = EmitOptions::new().field_count(coseva::config::FieldCount::Exact(5));
    let fc_hdr_opts = fc_options.headers(coseva::config::WriteHeaders::Auto);

    for options in [fc_options, fc_hdr_opts] {
        assert_eq!(
            encode_to_vec(items.clone(), FormatOptions::CSV, options)
                .expect_err("field count mismatch")
                .kind(),
            mismatch
        );
        #[cfg(feature = "std")]
        assert_eq!(
            encode_to_writer(Vec::new(), items.clone(), FormatOptions::CSV, options)
                .expect_err("field count mismatch")
                .kind(),
            mismatch
        );
    }
}

#[test]
#[cfg(feature = "std")]
#[cfg_attr(
    miri,
    ignore = "filesystem integration runs natively and under cargo careful; in-memory reader and writer tests are the manual Miri targets"
)]
fn encode_to_filesystem_reports_field_count_mismatch() {
    let items = [GenerateErrorRow { a: 1, b: "x" }];
    let mismatch = ErrorKind::FieldCountMismatch { expected: 5, actual: 2 };
    let directory = test_directory("errors-width");
    let fc_options = EmitOptions::new().field_count(coseva::config::FieldCount::Exact(5));
    let fc_hdr_opts = fc_options.headers(coseva::config::WriteHeaders::Auto);

    assert_eq!(
        encode_to_path(directory.path().join("test_fc.csv"), items.clone(), FormatOptions::CSV, fc_options)
            .expect_err("field count mismatch")
            .kind(),
        mismatch
    );
    assert_eq!(
        encode_to_path(
            directory.path().join("test_fc_hdr.csv"),
            items.clone(),
            FormatOptions::CSV,
            fc_hdr_opts
        )
        .expect_err("header field count mismatch")
        .kind(),
        mismatch
    );
    assert_eq!(
        encode_to_segments(128, items, FormatOptions::CSV, fc_options, |i| {
            directory.path().join(format!("seg-{i}.csv"))
        })
        .expect_err("segment field count mismatch")
        .kind(),
        mismatch
    );
}

#[test]
#[cfg(feature = "serde")]
fn serialize_to_memory_reports_encode_error() {
    let ser_items = [("a,with,comma", 1)];
    let nq_fmt = FormatOptions::CSV.quoting(coseva::config::Quoting::Never);

    assert_eq!(
        serialize_to_vec(ser_items, nq_fmt, EmitOptions::new())
            .expect_err("unrepresentable comma")
            .kind(),
        ErrorKind::Encode
    );
    #[cfg(feature = "std")]
    assert_eq!(
        serialize_to_writer(Vec::new(), ser_items, nq_fmt, EmitOptions::new())
            .expect_err("unrepresentable comma")
            .kind(),
        ErrorKind::Encode
    );
}

#[test]
#[cfg(all(feature = "std", feature = "serde"))]
#[cfg_attr(
    miri,
    ignore = "filesystem integration runs natively and under cargo careful; in-memory reader and writer tests are the manual Miri targets"
)]
fn serialize_to_path_reports_missing_directory_and_encode_error() {
    let ser_items = [("a,with,comma", 1)];
    let nq_fmt = FormatOptions::CSV.quoting(coseva::config::Quoting::Never);
    let directory = test_directory("errors-serde");
    let missing = directory.path().join("missing").join("test.csv");

    assert_eq!(
        serialize_to_path(&missing, ser_items, FormatOptions::CSV, EmitOptions::new())
            .expect_err("missing directory")
            .kind(),
        ErrorKind::Io(io::ErrorKind::NotFound)
    );
    assert_eq!(
        serialize_to_path(directory.path().join("test_ser_err.csv"), ser_items, nq_fmt, EmitOptions::new())
            .expect_err("unrepresentable comma")
            .kind(),
        ErrorKind::Encode
    );
}

#[test]
#[cfg(feature = "std")]
#[cfg_attr(
    miri,
    ignore = "filesystem integration runs natively and under cargo careful; in-memory reader and writer tests are the manual Miri targets"
)]
fn test_encode_functions() {
    #[derive(Clone, Copy)]
    struct Row {
        a: u32,
        b: &'static str,
    }
    impl CsvEncode for Row {
        fn csv_encode<V: EncodeVisitor + ?Sized>(&self, visitor: &mut V) -> Result<(), Error> {
            visitor.visit_field(0, "a", self.a.to_string().as_bytes())?;
            visitor.visit_field(1, "b", self.b.as_bytes())?;
            Ok(())
        }
        fn field_names() -> &'static [&'static str] {
            &["a", "b"]
        }
    }
    let items = [Row { a: 1, b: "x" }, Row { a: 2, b: "y" }, Row { a: 3, b: "z" }];
    let directory = test_directory("encode-functions");

    // encode_to_vec with headers
    let vec_out = encode_to_vec(
        items,
        FormatOptions::CSV,
        EmitOptions::new().headers(coseva::config::WriteHeaders::Auto),
    );
    assert_eq!(vec_out.unwrap(), b"a,b\n1,x\n2,y\n3,z\n");

    // encode_to_writer with headers
    let mut writer = Vec::new();
    encode_to_writer(
        &mut writer,
        items,
        FormatOptions::CSV,
        EmitOptions::new().headers(coseva::config::WriteHeaders::Auto),
    )
    .unwrap();
    assert_eq!(writer, b"a,b\n1,x\n2,y\n3,z\n");

    // encode_to_writer with empty iterator and no headers leaves the output empty
    let mut empty_writer = Vec::new();
    encode_to_writer(
        &mut empty_writer,
        std::iter::empty::<Row>(),
        FormatOptions::CSV,
        EmitOptions::new().headers(coseva::config::WriteHeaders::None),
    )
    .unwrap();
    assert!(empty_writer.is_empty());

    // serialize_to_vec
    #[cfg(feature = "serde")]
    {
        let ser_items = [("alice", 30), ("bob", 25)];
        assert_eq!(
            serialize_to_vec(ser_items, FormatOptions::CSV, EmitOptions::new()).unwrap(),
            b"alice,30\nbob,25\n"
        );

        let mut ser_writer = Vec::new();
        serialize_to_writer(&mut ser_writer, ser_items, FormatOptions::CSV, EmitOptions::new()).unwrap();
        assert_eq!(ser_writer, b"alice,30\nbob,25\n");

        let ser_path = directory.path().join("coseva_test_ser_path.csv");
        serialize_to_path(&ser_path, ser_items, FormatOptions::CSV, EmitOptions::new()).unwrap();
        assert_eq!(std::fs::read(ser_path).unwrap(), ser_writer);
    }

    // encode_to_path
    let path = directory.path().join("coseva_test_enc_path.csv");
    encode_to_path(&path, items, FormatOptions::CSV, EmitOptions::new()).unwrap();
    assert_eq!(std::fs::read(&path).unwrap(), b"a,b\n1,x\n2,y\n3,z\n");

    // encode_append_path
    encode_append_path(&path, items, FormatOptions::CSV, EmitOptions::new()).unwrap();
    assert_eq!(std::fs::read(&path).unwrap(), b"a,b\n1,x\n2,y\n3,z\n1,x\n2,y\n3,z\n");

    // encode_to_segments zero bytes
    let items_empty: Vec<Row> = Vec::new();
    let res = encode_to_segments(0, items_empty, FormatOptions::CSV, EmitOptions::new(), |i| {
        directory.path().join(format!("zero-seg-{i}.csv"))
    });
    assert_eq!(res.unwrap_err().kind(), ErrorKind::Configuration);

    // encode_to_segments with small max_bytes and threshold to trigger segment roll & buffer flush
    let many_items: Vec<Row> = (0..50)
        .map(|i| Row {
            a: i,
            b: "some relatively long text value to fill buffer",
        })
        .collect();
    let emit_opts = EmitOptions::new()
        .output_chunk_size(NonZeroUsize::new(32).expect("non-zero"))
        .headers(coseva::config::WriteHeaders::Auto);
    let seg_paths = encode_to_segments(
        128,
        many_items,
        FormatOptions::CSV.write_bom(coseva::config::WriteBom::Emit),
        emit_opts,
        |i| directory.path().join(format!("seg-{i}.csv")),
    )
    .unwrap();
    assert!(seg_paths.len() > 1);
}

#[test]
fn failed_emitter_retained_suffix_and_retry_are_exact() {
    #[derive(Debug, Default)]
    struct OneThenFail {
        bytes: Vec<u8>,
        wrote: bool,
        allow_recovery: bool,
    }

    impl io::Write for OneThenFail {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            if self.wrote && !self.allow_recovery {
                return Err(io::Error::new(io::ErrorKind::BrokenPipe, "stopped"));
            }
            self.wrote = true;
            if self.allow_recovery {
                self.bytes.extend_from_slice(buf);
                return Ok(buf.len());
            }
            self.bytes.push(buf[0]);
            Ok(1)
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    let memory = GlobalPool::new();
    let mut emitter = IoWriter::with_options(
        OneThenFail::default(),
        FormatOptions::CSV,
        EmitOptions::new().output_chunk_size(NonZeroUsize::new(1).expect("non-zero")),
        &memory,
    )
    .expect("writer");
    let error = emitter.push(["abc"]).expect_err("partial write returns I/O error");
    assert!(error.record_accepted());
    assert_eq!(error.error().kind(), ErrorKind::Io(io::ErrorKind::BrokenPipe));
    assert_eq!(emitter.pending().to_vec(), b"bc\n");
    assert_eq!(emitter.get_ref().bytes, b"a");
    assert!(emitter.failure().is_none());
    let pre_err = emitter.push(["later"]).expect_err("pending bytes still cannot drain");
    assert!(!pre_err.record_accepted());
    assert_eq!(pre_err.error().kind(), ErrorKind::Io(io::ErrorKind::BrokenPipe));

    emitter.get_mut().allow_recovery = true;
    emitter.flush().expect("flush retries unwritten suffix");
    assert!(emitter.pending().is_empty());
    emitter.push(["later"]).expect("writer remains usable");
    emitter.finish().expect("finish");
    let sink = emitter.into_inner().expect("finished writer");
    assert_eq!(sink.bytes, b"abc\nlater\n");
}

#[test]
fn null_aware_records_take_the_nullable_encoding_path() {
    let memory = GlobalPool::new();
    let format = FormatOptions::CSV.nulls(Nulls::Mysql);
    let mut bytes = ByteRecord::new();
    bytes.push_field(b"value");
    bytes.push_null();
    let mut byte_emitter = RecordWriter::with_options(format, EmitOptions::new(), &memory).expect("writer");
    let mut out = Vec::new();
    collect_chunks(byte_emitter.push_byte_record(&bytes).expect("byte record"), &mut out);
    if let Some(tail) = byte_emitter.finish().expect("finish") {
        out.extend_from_slice(&tail.to_vec());
    }
    assert_eq!(out, b"value,\\N\n");

    let mut text = TextRecord::new();
    text.push_field("value");
    text.push_null();
    let mut text_emitter = RecordWriter::with_options(format, EmitOptions::new(), &memory).expect("writer");
    let mut out = Vec::new();
    collect_chunks(text_emitter.push_text_record(&text).expect("text record"), &mut out);
    if let Some(tail) = text_emitter.finish().expect("finish") {
        out.extend_from_slice(&tail.to_vec());
    }
    assert_eq!(out, b"value,\\N\n");
}

#[test]
#[cfg_attr(
    miri,
    ignore = "filesystem integration runs natively and under cargo careful; in-memory reader and writer tests are the manual Miri targets"
)]
fn dynamic_path_generators_propagate_file_creation_errors() {
    struct StaticRow;

    impl coseva::encoding::CsvEncode for StaticRow {
        fn csv_encode<V: coseva::encoding::EncodeVisitor + ?Sized>(&self, visitor: &mut V) -> Result<(), coseva::Error> {
            visitor.visit_field(0, "heading", b"value")
        }

        fn field_names() -> &'static [&'static str] {
            &["heading"]
        }
    }

    let directory = tempfile::tempdir().expect("create temporary test directory");
    let path = directory.path().join("absent").join("output.tsv");
    let error = coseva::encode_to_path(&path, [StaticRow], FormatOptions::TSV, EmitOptions::new()).unwrap_err();
    assert_eq!(error.kind(), ErrorKind::Io(std::io::ErrorKind::NotFound));
    #[cfg(feature = "serde")]
    {
        let error = coseva::serde::serialize_to_path(&path, [7], FormatOptions::TSV, EmitOptions::new()).unwrap_err();
        assert_eq!(error.kind(), ErrorKind::Io(std::io::ErrorKind::NotFound));
    }
}

#[test]
#[cfg_attr(
    miri,
    ignore = "filesystem integration runs natively and under cargo careful; in-memory reader and writer tests are the manual Miri targets"
)]
fn segmented_path_output_boundaries_are_exact() {
    use core::num::NonZeroUsize;

    #[derive(Clone, Copy)]
    struct Row {
        a: u32,
        b: &'static str,
    }

    impl coseva::encoding::CsvEncode for Row {
        fn csv_encode<V: coseva::encoding::EncodeVisitor + ?Sized>(&self, visitor: &mut V) -> Result<(), coseva::Error> {
            visitor.visit_field(0, "a", self.a.to_string().as_bytes())?;
            visitor.visit_field(1, "b", self.b.as_bytes())
        }

        fn field_names() -> &'static [&'static str] {
            &["a", "b"]
        }
    }

    let directory = tempfile::tempdir().expect("create temporary test directory");
    let rows = [
        Row { a: 1, b: "x" },
        Row { a: 2, b: "x" },
        Row { a: 3, b: "x" },
        Row { a: 4, b: "x" },
    ];
    for chunk_size in [4, 8192] {
        let paths = coseva::encode_to_segments(
            12,
            rows,
            FormatOptions::CSV,
            EmitOptions::new()
                .headers(coseva::config::WriteHeaders::Auto)
                .output_chunk_size(NonZeroUsize::new(chunk_size).expect("nonzero")),
            |index| directory.path().join(format!("part-{index}.csv")),
        )
        .expect("segments are generated");

        assert_eq!(paths, [directory.path().join("part-0.csv"), directory.path().join("part-1.csv")]);
        assert_eq!(std::fs::read(&paths[0]).expect("read first segment"), b"a,b\n1,x\n2,x\n");
        assert_eq!(std::fs::read(&paths[1]).expect("read second segment"), b"a,b\n3,x\n4,x\n");
    }
}

#[test]
fn inflated_field_size_hint_emits_csv_without_oversized_allocation() -> Result<(), Box<dyn StdError>> {
    struct InflatedHintIter<I> {
        inner: I,
    }

    impl<I: Iterator> Iterator for InflatedHintIter<I> {
        type Item = I::Item;

        fn next(&mut self) -> Option<Self::Item> {
            self.inner.next()
        }

        fn size_hint(&self) -> (usize, Option<usize>) {
            (usize::MAX, None)
        }
    }

    let memory = GlobalPool::new();
    let fields: [&[u8]; 2] = [b"alpha", b"beta"];

    let mut bytes_writer = BytesWriter::with_options(FormatOptions::CSV, EmitOptions::new(), &memory)?;
    bytes_writer.push(InflatedHintIter { inner: fields.into_iter() })?;
    assert_eq!(bytes_writer.finish_vec()?, b"alpha,beta\n");

    let mut io_writer = IoWriter::with_options(Vec::new(), FormatOptions::CSV, EmitOptions::new(), &memory)?;
    io_writer.push(InflatedHintIter { inner: fields.into_iter() })?;
    assert_eq!(finish_io(io_writer)?, b"alpha,beta\n");
    Ok(())
}
