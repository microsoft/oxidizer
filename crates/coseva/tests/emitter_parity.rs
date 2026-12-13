// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Parity tests for writer adapters: `IoWriter`, `BytesWriter`,
//! `push_byte_record`, `push_text_record`, `get_mut`, `pending`, and the
//! field-at-a-time `PendingIoRecord` / `PendingBytesRecord` guards.

use std::error::Error as StdError;
use std::fs::File;
use std::io;
use std::num::NonZeroUsize;

use bytesbuf::mem::GlobalPool;
use coseva::config::{EmitOptions, FieldCount, FormatOptions, Headers, ParseOptions, Quoting, WriteBom};
use coseva::format::Csv;
use coseva::stream::adapters::{BytesWriter, IoWriter, SliceReader};
use coseva::{ByteRecord, Error, ErrorKind, TextRecord, csv_format};

mod common;

use common::FailingSink;

csv_format! {
    struct CsvWithBom = FormatOptions::CSV.write_bom(WriteBom::Emit);
}

#[test]
fn specialized_slices_preserve_empty_fields_quoting_and_bom() -> Result<(), Error> {
    let rows: &[&[&[u8]]] = &[
        &[],
        &[b""],
        &[b"", b""],
        &[b"\xEF\xBB\xBFfirst", b"comma,quote\"", b"line\nbreak"],
        &[b"plain", b"tail"],
    ];
    let memory = GlobalPool::new();

    let mut specialized_plain = BytesWriter::<Csv>::new(EmitOptions::new(), &memory)?;
    let mut reference_plain = BytesWriter::with_options(FormatOptions::CSV, EmitOptions::new(), &memory)?;
    for row in rows {
        specialized_plain.push_slices(row)?;
        reference_plain.push(row.iter().copied())?;
    }
    let plain_out = specialized_plain.finish_vec()?;
    let expected_plain = reference_plain.finish_vec()?;
    assert_eq!(plain_out, expected_plain);

    let bom_format = FormatOptions::CSV.write_bom(WriteBom::Emit);
    let mut specialized_bom = BytesWriter::<CsvWithBom>::new(EmitOptions::new(), &memory)?;
    let mut reference_bom = BytesWriter::with_options(bom_format, EmitOptions::new(), &memory)?;
    for row in rows {
        specialized_bom.push_slices(row)?;
        reference_bom.push(row.iter().copied())?;
    }
    let bom_out = specialized_bom.finish_vec()?;
    let expected_bom = reference_bom.finish_vec()?;
    assert_eq!(bom_out, expected_bom);
    // The static `Csv` preset omits the BOM while `CsvWithBom` emits the literal UTF-8 BOM.
    let body = bom_out
        .strip_prefix(b"\xEF\xBB\xBF")
        .expect("BOM-emitting static format must prefix the literal UTF-8 BOM");
    assert_eq!(body, plain_out);
    Ok(())
}

#[test]
fn push_slices_validates_exact_field_count_before_committing() -> Result<(), Error> {
    let memory = GlobalPool::new();
    let mut emitter = BytesWriter::<Csv>::new(EmitOptions::new().field_count(FieldCount::Exact(2)), &memory)?;
    let error = emitter.push_slices(&[b"one"]).expect_err("wrong-width slice row must be rejected");
    assert_eq!(error.kind(), ErrorKind::FieldCountMismatch { expected: 2, actual: 1 });
    emitter.push_slices(&[b"", b"two"])?;
    assert_eq!(emitter.finish_vec()?, b",two\n");
    Ok(())
}

#[test]
fn dynamic_constructor_matches_static_new() -> Result<(), Error> {
    let fields = [b"city".as_ref(), b"pop".as_ref()];
    let memory = GlobalPool::new();
    let mut w1 = IoWriter::with_options(Vec::<u8>::new(), FormatOptions::CSV, EmitOptions::new(), &memory)?;
    let mut w2 = IoWriter::<_, Csv>::new(Vec::<u8>::new(), EmitOptions::new(), &memory)?;
    w1.push(fields)?;
    w2.push(fields)?;
    w1.finish()?;
    w2.finish()?;
    assert_eq!(w1.into_inner().expect("finished writer"), w2.into_inner().expect("finished writer"));
    Ok(())
}

#[test]
fn impossible_writer_buffer_capacity_is_rejected_without_allocating() {
    let memory = GlobalPool::new();
    let result = IoWriter::with_options(
        Vec::new(),
        FormatOptions::CSV,
        EmitOptions::new().output_chunk_size(NonZeroUsize::new(usize::MAX).expect("non-zero")),
        &memory,
    );
    let _error = result.expect_err("chunk size above isize::MAX should be rejected");
}

#[test]
#[cfg_attr(
    miri,
    ignore = "filesystem integration runs natively and under cargo careful; in-memory reader and writer tests are the manual Miri targets"
)]
fn from_path_errors_on_nonexistent_parent_directory() {
    let directory = common::temp_dir("emitter-parity-missing").expect("temporary directory");
    let memory = GlobalPool::new();
    let result = IoWriter::<File>::create_path(
        directory.path().join("missing").join("output.csv"),
        FormatOptions::CSV,
        EmitOptions::new(),
        &memory,
    );
    let _error = result.expect_err("a missing parent directory should fail");
}

#[test]
fn write_byte_record_round_trips() -> Result<(), Box<dyn StdError>> {
    let mut record = ByteRecord::new();
    record.push_field(b"Boston");
    record.push_field(b"650706");
    record.push_field(b"has,comma");

    let memory = GlobalPool::new();
    let mut writer = IoWriter::with_options(Vec::<u8>::new(), FormatOptions::CSV, EmitOptions::new(), &memory)?;
    writer.push_byte_record(&record)?;
    writer.finish()?;
    let output = writer.into_inner().expect("finished writer");

    let mut reader = SliceReader::with_options(&output, FormatOptions::CSV, ParseOptions::new().headers(Headers::None))?;
    let mut line = reader.next_line()?.expect("missing row");
    let row = line.record()?;
    let got: Vec<&[u8]> = row.iter().collect();
    assert_eq!(got, [b"Boston" as &[u8], b"650706" as &[u8], b"has,comma" as &[u8]]);
    Ok(())
}

#[test]
fn write_byte_record_empty_field_is_quoted() -> Result<(), Error> {
    let mut record = ByteRecord::new();
    record.push_field(b"");

    let memory = GlobalPool::new();
    let mut writer = IoWriter::with_options(Vec::<u8>::new(), FormatOptions::CSV, EmitOptions::new(), &memory)?;
    writer.push_byte_record(&record)?;
    writer.finish()?;
    assert_eq!(writer.into_inner().expect("finished"), b"\"\"\n");
    Ok(())
}

#[test]
fn write_string_record_round_trips() -> Result<(), Box<dyn StdError>> {
    let mut record = TextRecord::new();
    record.push_field("Paris");
    record.push_field("2161000");
    record.push_field("say \"hello\"");

    let memory = GlobalPool::new();
    let mut writer = IoWriter::with_options(Vec::<u8>::new(), FormatOptions::CSV, EmitOptions::new(), &memory)?;
    writer.push_text_record(&record)?;
    writer.finish()?;
    let output = writer.into_inner().expect("finished");

    let mut reader = SliceReader::with_options(&output, FormatOptions::CSV, ParseOptions::new().headers(Headers::None))?;
    let mut line = reader.next_line()?.expect("missing row");
    let row = line.record()?;
    assert_eq!(row.get_str(0)?, Some("Paris"));
    assert_eq!(row.get_str(1)?, Some("2161000"));
    assert_eq!(row.get_str(2)?, Some("say \"hello\""));
    Ok(())
}

#[test]
fn get_mut_gives_mutable_access_to_inner_writer() -> Result<(), Error> {
    let memory = GlobalPool::new();
    let mut writer = IoWriter::with_options(Vec::<u8>::new(), FormatOptions::CSV, EmitOptions::new(), &memory)?;
    writer.push([b"x", b"y"])?;
    writer.flush()?;
    let inner: &mut Vec<u8> = writer.get_mut();
    assert_ne!(inner.as_slice(), []);
    Ok(())
}

#[test]
fn record_guard_commits_exactly_one_row_on_finish() -> Result<(), Error> {
    let memory = GlobalPool::new();
    let mut writer = IoWriter::with_options(Vec::<u8>::new(), FormatOptions::CSV, EmitOptions::new(), &memory)?;
    let mut row = writer.begin_record()?;
    row.write_field(b"Boston")?;
    row.write_field(b"650706")?;
    row.finish()?;
    writer.finish()?;
    assert_eq!(writer.into_inner().expect("finished"), b"Boston,650706\n");
    Ok(())
}

#[test]
fn record_guard_dropped_without_finish_commits_nothing() -> Result<(), Error> {
    let memory = GlobalPool::new();
    let mut writer = IoWriter::with_options(Vec::<u8>::new(), FormatOptions::CSV, EmitOptions::new(), &memory)?;
    let mut row = writer.begin_record()?;
    row.write_field(b"never")?;
    row.write_field(b"written")?;
    drop(row);
    writer.finish()?;
    assert_eq!(writer.into_inner().expect("finished"), b"");
    Ok(())
}

#[test]
fn record_guard_interleaves_correctly_with_write_record() -> Result<(), Error> {
    let memory = GlobalPool::new();
    let mut writer = IoWriter::with_options(Vec::<u8>::new(), FormatOptions::CSV, EmitOptions::new(), &memory)?;

    writer.push([b"header1", b"header2"])?;

    let mut row = writer.begin_record()?;
    row.write_field(b"a")?;
    row.write_field(b"b")?;
    row.finish()?;

    writer.push([b"c", b"d"])?;
    writer.finish()?;

    assert_eq!(writer.into_inner().expect("finished"), b"header1,header2\na,b\nc,d\n");
    Ok(())
}

#[test]
fn record_guard_empty_row_writes_terminator() -> Result<(), Error> {
    let memory = GlobalPool::new();
    let mut writer = IoWriter::with_options(Vec::<u8>::new(), FormatOptions::CSV, EmitOptions::new(), &memory)?;
    let row = writer.begin_record()?;
    row.finish()?;
    writer.finish()?;
    assert_eq!(writer.into_inner().expect("finished"), b"\n");
    Ok(())
}

#[test]
fn record_guard_single_empty_field_is_quoted() -> Result<(), Error> {
    let memory = GlobalPool::new();
    let mut writer = IoWriter::with_options(Vec::<u8>::new(), FormatOptions::CSV, EmitOptions::new(), &memory)?;
    let mut row = writer.begin_record()?;
    row.write_field(b"")?;
    row.finish()?;
    writer.finish()?;
    assert_eq!(writer.into_inner().expect("finished"), b"\"\"\n");
    Ok(())
}

#[test]
fn bytes_writer_finish_vec_and_finish_bytes_agree() -> Result<(), Error> {
    let memory = GlobalPool::new();
    let mut w1 = BytesWriter::with_options(FormatOptions::CSV, EmitOptions::new(), &memory)?;
    let mut w2 = BytesWriter::with_options(FormatOptions::CSV, EmitOptions::new(), &memory)?;
    w1.push([b"hello", b"world"])?;
    w2.push([b"hello", b"world"])?;
    assert_eq!(w1.finish_vec()?, w2.finish_bytes()?.to_vec());
    Ok(())
}

#[test]
fn vec_write_byte_record_round_trips() -> Result<(), Box<dyn StdError>> {
    let mut record = ByteRecord::new();
    record.push_field(b"Berlin");
    record.push_field(b"3677000");

    let memory = GlobalPool::new();
    let mut writer = BytesWriter::with_options(FormatOptions::CSV, EmitOptions::new(), &memory)?;
    writer.push_byte_record(&record)?;
    let output = writer.finish_vec()?;

    let mut reader = SliceReader::with_options(&output, FormatOptions::CSV, ParseOptions::new().headers(Headers::None))?;
    let mut line = reader.next_line()?.expect("missing row");
    let row = line.record()?;
    assert_eq!(row.get(0), Some(b"Berlin".as_ref()));
    assert_eq!(row.get(1), Some(b"3677000".as_ref()));
    Ok(())
}

#[test]
fn vec_write_string_record_round_trips() -> Result<(), Box<dyn StdError>> {
    let mut record = TextRecord::new();
    record.push_field("Tokyo");
    record.push_field("13960000");

    let memory = GlobalPool::new();
    let mut writer = BytesWriter::with_options(FormatOptions::CSV, EmitOptions::new(), &memory)?;
    writer.push_text_record(&record)?;
    let output = writer.finish_vec()?;

    let mut reader = SliceReader::with_options(&output, FormatOptions::CSV, ParseOptions::new().headers(Headers::None))?;
    let mut line = reader.next_line()?.expect("missing row");
    let row = line.record()?;
    assert_eq!(row.get_str(0)?, Some("Tokyo"));
    assert_eq!(row.get_str(1)?, Some("13960000"));
    Ok(())
}

#[test]
fn vec_record_guard_commits_exactly_one_row_on_finish() -> Result<(), Error> {
    let memory = GlobalPool::new();
    let mut writer = BytesWriter::with_options(FormatOptions::CSV, EmitOptions::new(), &memory)?;
    let mut row = writer.begin_record()?;
    row.write_field(b"Chicago")?;
    row.write_field(b"2696000")?;
    row.finish()?;
    assert_eq!(writer.finish_vec()?, b"Chicago,2696000\n");
    Ok(())
}

#[test]
fn vec_record_guard_dropped_without_finish_commits_nothing() -> Result<(), Error> {
    let memory = GlobalPool::new();
    let mut writer = BytesWriter::with_options(FormatOptions::CSV, EmitOptions::new(), &memory)?;
    let mut row = writer.begin_record()?;
    row.write_field(b"phantom")?;
    drop(row);
    assert_eq!(writer.finish_vec()?, b"");
    Ok(())
}

#[test]
fn vec_record_guard_partial_drop_preserves_prior_rows() -> Result<(), Error> {
    let memory = GlobalPool::new();
    let mut writer = BytesWriter::with_options(FormatOptions::CSV, EmitOptions::new(), &memory)?;
    writer.push([b"row1"])?;
    let mut row = writer.begin_record()?;
    row.write_field(b"discarded")?;
    drop(row);
    writer.push([b"row2"])?;
    assert_eq!(writer.finish_vec()?, b"row1\nrow2\n");
    Ok(())
}

#[test]
fn writer_emits_one_bom_before_the_first_record() -> Result<(), Box<dyn StdError>> {
    let memory = GlobalPool::new();
    let mut writer = IoWriter::with_options(
        Vec::new(),
        FormatOptions::CSV.write_bom(WriteBom::Emit),
        EmitOptions::new(),
        &memory,
    )?;
    writer.push([b"a", b"b"])?;
    writer.push([b"c", b"d"])?;
    writer.finish()?;
    assert_eq!(writer.into_inner().expect("finished"), b"\xEF\xBB\xBFa,b\nc,d\n");
    Ok(())
}

#[test]
fn writers_quote_bom_leading_first_fields() -> Result<(), Box<dyn StdError>> {
    let expected = [b"\xEF\xBB\xBFdata".as_slice(), b"value".as_slice()];
    let memory = GlobalPool::new();
    let mut generic = IoWriter::with_options(Vec::new(), FormatOptions::CSV, EmitOptions::new(), &memory)?;
    generic.push(expected)?;
    generic.finish()?;
    let generic_output = generic.into_inner().expect("finished");
    assert_eq!(generic_output, b"\"\xEF\xBB\xBFdata\",value\n");

    let mut direct = BytesWriter::with_options(FormatOptions::CSV, EmitOptions::new(), &memory)?;
    direct.push(expected)?;
    let direct_output = direct.finish_vec()?;
    assert_eq!(direct_output, generic_output);

    for output in [generic_output.as_slice(), direct_output.as_slice()] {
        let mut reader = SliceReader::with_options(output, FormatOptions::CSV, ParseOptions::new().headers(Headers::None))?;
        let mut line = reader.next_line()?.expect("missing row");
        let row = line.record()?;
        assert_eq!(row.iter().collect::<Vec<_>>(), expected);
    }
    Ok(())
}

#[test]
fn append_writer_never_inserts_a_bom_into_existing_bytes() -> Result<(), Box<dyn StdError>> {
    let memory = GlobalPool::new();
    let mut writer = IoWriter::append(
        io::Cursor::new(b"existing\n".to_vec()),
        FormatOptions::CSV.write_bom(WriteBom::Emit),
        EmitOptions::new(),
        &memory,
    )?;
    writer.push([b"a", b"b"])?;
    writer.finish()?;
    assert_eq!(writer.into_inner().expect("finished").into_inner(), b"existing\na,b\n");
    Ok(())
}

#[test]
fn generic_writer_keeps_partial_io_failures_recoverable() {
    let memory = GlobalPool::new();
    let mut writer = IoWriter::with_options(
        FailingSink::new().fail_after_bytes(2, io::ErrorKind::BrokenPipe),
        FormatOptions::CSV,
        EmitOptions::new(),
        &memory,
    )
    .expect("the default CSV format is valid");
    writer.push([b"alpha".as_slice(), b"beta".as_slice()]).expect("record is buffered");
    let first = writer.flush().expect_err("sink should fail after a partial write");
    assert_eq!(first.kind(), ErrorKind::Io(io::ErrorKind::BrokenPipe));
    let committed = writer.get_ref().bytes().len();

    let second = writer
        .push([b"must".as_slice(), b"not".as_slice(), b"continue".as_slice()])
        .expect_err("writer must drain pending bytes before accepting new rows");
    assert_eq!(second.error().kind(), ErrorKind::Io(io::ErrorKind::BrokenPipe));
    assert_eq!(writer.into_inner_unflushed().bytes().len(), committed);
}

#[test]
fn generic_writer_reports_flush_failures_and_retains_writer() -> Result<(), Error> {
    let memory = GlobalPool::new();
    let mut writer = IoWriter::with_options(
        FailingSink::new().fail_flush(io::ErrorKind::BrokenPipe),
        FormatOptions::CSV,
        EmitOptions::new(),
        &memory,
    )?;
    writer.push([b"complete"])?;
    let error = writer.flush().expect_err("flush should fail");
    assert_eq!(error.kind(), ErrorKind::Io(io::ErrorKind::BrokenPipe));
    let error = writer.finish().expect_err("finish should also report flush error");
    assert_eq!(error.kind(), ErrorKind::Io(io::ErrorKind::BrokenPipe));
    let writer = writer.into_inner().expect_err("unfinished writer must return Err(self)");
    assert_eq!(writer.into_inner_unflushed().bytes(), b"complete\n");
    Ok(())
}

#[test]
fn writer_validates_field_count_before_committing() -> Result<(), Box<dyn StdError>> {
    let memory = GlobalPool::new();
    let mut writer = BytesWriter::with_options(FormatOptions::CSV, EmitOptions::new().field_count(FieldCount::Exact(2)), &memory)?;
    writer.push([b"a", b"b"])?;
    writer.push([b"invalid"]).expect_err("wrong-width row should fail");
    assert_eq!(writer.finish_vec()?, b"a,b\n");
    Ok(())
}

#[test]
fn raw_quote_style_is_explicitly_ambiguous() -> Result<(), Box<dyn StdError>> {
    let memory = GlobalPool::new();
    let mut writer = BytesWriter::with_options(FormatOptions::CSV.quoting(Quoting::Raw), EmitOptions::new(), &memory)?;
    writer.push([b"a,b" as &[u8], b"c" as &[u8]])?;
    assert_eq!(writer.finish_vec()?, b"a,b,c\n");
    Ok(())
}

#[test]
fn non_numeric_quote_style_only_leaves_f64_values_unquoted() -> Result<(), Box<dyn StdError>> {
    let memory = GlobalPool::new();
    let mut writer = BytesWriter::with_options(FormatOptions::CSV.quoting(Quoting::NonNumeric), EmitOptions::new(), &memory)?;
    writer.push([
        b"42".as_slice(),
        b"-3.5e2".as_slice(),
        b"NaN".as_slice(),
        b"text".as_slice(),
        b"".as_slice(),
    ])?;
    assert_eq!(writer.finish_vec()?, b"42,-3.5e2,NaN,\"text\",\"\"\n");
    Ok(())
}

#[test]
fn partial_write_retains_exactly_the_unconfirmed_suffix() {
    let memory = GlobalPool::new();
    let mut writer = IoWriter::with_options(
        FailingSink::new().fail_after_bytes(2, io::ErrorKind::BrokenPipe),
        FormatOptions::CSV,
        EmitOptions::new(),
        &memory,
    )
    .expect("the default CSV format is valid");
    writer.push([b"alpha".as_slice(), b"beta".as_slice()]).expect("record is buffered");
    writer.flush().expect_err("sink should fail after a partial write");

    // The sink took two bytes and then refused. Concatenating what it kept
    // with what the writer still holds must reproduce the whole record, with
    // no byte lost and none written twice.
    let encoded = b"alpha,beta\n";
    assert_eq!(writer.get_ref().bytes(), b"al");
    let pending = writer.pending().to_vec();
    assert_eq!(pending, &encoded[2..]);

    let mut recovered = writer.get_ref().bytes().to_vec();
    recovered.extend_from_slice(&pending);
    assert_eq!(recovered, encoded);
}
