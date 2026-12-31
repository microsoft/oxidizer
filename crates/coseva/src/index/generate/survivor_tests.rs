// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use core::num::NonZeroUsize;
use std::io::SeekFrom;

use super::*;
use crate::config::WriteHeaders;
use crate::encoding::EncodeVisitor;
use crate::index::CsvIndex;
#[test]
fn dangling_destination_links_resolve_relative_to_their_parent() {
    for (source, target) in [
        (Path::new("directory").join("source"), Path::new("directory").join("index")),
        (PathBuf::from("source"), Path::new(".").join("index")),
    ] {
        let actual = resolved_destination_with(
            &source,
            &mut |path| {
                if path == source {
                    Err(io::Error::from(io::ErrorKind::NotFound))
                } else {
                    Ok(path.to_path_buf())
                }
            },
            &mut |_| Ok(PathBuf::from("index")),
        )
        .unwrap();
        assert_eq!(actual, target);
    }
}

#[test]
fn parser_validation_propagates_field_errors_before_and_during_finish() {
    for record in [b"too-long\n".as_slice(), b"too-long".as_slice()] {
        let mut validator = RecordValidator::new(FormatOptions::CSV, Limits::new(100, 3, 2)).unwrap();
        assert_eq!(
            validator.validate_with_parser(record).unwrap_err().kind(),
            ErrorKind::FieldTooLarge { limit: 3 }
        );
        validator.validate_with_parser(b"ok\n").unwrap();
    }
    let mut validator = RecordValidator::new(FormatOptions::CSV, Limits::DEFAULT).unwrap();
    assert_eq!(
        validator.validate_with_parser(b"\"unterminated").unwrap_err().kind(),
        ErrorKind::UnterminatedQuotedField
    );
    validator.validate_with_parser(b"valid\n").unwrap();
}

#[test]
fn multiple_record_errors_take_precedence_over_a_later_malformed_record() {
    let mut validator = RecordValidator::new(FormatOptions::CSV, Limits::DEFAULT).unwrap();
    let error = validator.validate_with_parser(b"a,b\nc,d\n\"bad\"x\n").unwrap_err();
    assert_eq!(error.kind(), ErrorKind::Encode);
    assert_eq!(error.to_string(), ENCODED_VALUE_MULTIPLE_RECORDS);
    validator.validate_with_parser(b"single\n").unwrap();
    validator.validate_with_parser(b"two,fields").unwrap();
}

#[test]
fn incomplete_quoted_fields_defer_to_the_parser_without_panicking() {
    for format in [FormatOptions::CSV, FormatOptions::CSV.escape(Escape::Backslash(b'\\'))] {
        let fast = FastValidator::for_format(format).unwrap();
        for record in [b"\"unterminated\n".as_slice(), b"\"a\\\\\n".as_slice()] {
            assert_eq!(fast.validate(record, Limits::DEFAULT).unwrap(), None);
            let mut validator = None;
            assert_eq!(
                validate_record(Some(&fast), &mut validator, record, format, Limits::DEFAULT,)
                    .unwrap_err()
                    .kind(),
                ErrorKind::UnterminatedQuotedField
            );
        }
    }
}

#[test]
fn crlf_and_blank_skipping_preserve_real_records_and_their_line_counts() {
    let format = FormatOptions::CSV
        .record_ending(RecordEnding::CrLf)
        .blank_records(BlankRecords::Skip);
    let fast = FastValidator::for_format(format).unwrap();
    assert_eq!(fast.validate(b"x\r\n", Limits::DEFAULT).unwrap(), Some(1));
    assert_eq!(fast.validate(b"\"x\ny\"\r\n", Limits::DEFAULT).unwrap(), Some(2));
    assert_eq!(fast.validate(b"\r\n", Limits::DEFAULT).unwrap_err().kind(), ErrorKind::Encode);
    assert_eq!(
        fast.validate(b"x\r\n", Limits::new(3, 0, 1)).unwrap_err().kind(),
        ErrorKind::FieldTooLarge { limit: 0 }
    );
}

struct Row(&'static str);

impl CsvEncode for Row {
    fn csv_encode<V: EncodeVisitor + ?Sized>(&self, visitor: &mut V) -> Result<(), Error> {
        visitor.visit_field(0, "value", self.0.as_bytes())
    }

    fn field_names() -> &'static [&'static str] {
        &["value"]
    }
}

#[test]
fn generated_offsets_include_the_bom_across_multiple_buffer_flushes() {
    for chunk_size in [1, 8192] {
        let mut output = Vec::new();
        let mut index = generate(
            &mut output,
            io::Cursor::new(Vec::new()),
            [Row("alpha"), Row("quoted\nvalue"), Row("last")],
            IndexOptions {
                format: FormatOptions::CSV.write_bom(WriteBom::Emit),
                ..IndexOptions::default()
            },
            EmitOptions::new()
                .headers(WriteHeaders::None)
                .output_chunk_size(NonZeroUsize::new(chunk_size).unwrap()),
        )
        .unwrap();
        assert_eq!(output, b"\xEF\xBB\xBFalpha\n\"quoted\nvalue\"\nlast\n");
        index.verify().unwrap();
        index.validate_reader(output.as_slice()).unwrap();
        for (record, offset, line) in [(0, 3, 1), (1, 9, 2), (2, 24, 4)] {
            assert_eq!(index.record_offset(record).unwrap(), Some(offset));
            assert_eq!(index.record_line(record).unwrap(), Some(line));
        }
    }
}

#[test]
fn parser_validation_rejects_a_second_record_completed_only_at_eof() {
    let mut validator = RecordValidator::new(FormatOptions::CSV, Limits::DEFAULT).unwrap();
    for input in [b"a,b\nc,d".as_slice(), b"\"a\nb\",c\nlast,row"] {
        let error = validator.validate_with_parser(input).unwrap_err();
        assert_eq!(error.kind(), ErrorKind::Encode);
        assert_eq!(error.to_string(), ENCODED_VALUE_MULTIPLE_RECORDS);
        validator.validate_with_parser(b"one,record").unwrap();
        validator.validate_with_parser(b"different,field,count\n").unwrap();
    }
}

#[test]
fn parser_validation_reports_eof_syntax_errors_and_recovers_for_the_next_value() {
    let mut validator = RecordValidator::new(FormatOptions::CSV, Limits::DEFAULT).unwrap();
    for input in [b"\"unfinished".as_slice(), b"first\n\"unfinished"] {
        let error = validator.validate_with_parser(input).unwrap_err();
        assert_eq!(error.kind(), ErrorKind::UnterminatedQuotedField);
        assert_eq!(
            validator.validate_and_count_newlines(b"\"valid\nvalue\",tail").unwrap(),
            ValidatedRecord::plain(1)
        );
    }
    let mut validator = RecordValidator::new(FormatOptions::CSV.blank_records(BlankRecords::Skip), Limits::DEFAULT).unwrap();
    let error = validator.validate_with_parser(b"\n\n").unwrap_err();
    assert_eq!(error.kind(), ErrorKind::Encode);
    assert_eq!(error.to_string(), ENCODED_VALUE_NO_RECORD);
    validator.validate_with_parser(b"visible").unwrap();
}

#[test]
fn generated_custom_terminators_keep_shared_lines_and_embedded_lf_counts() {
    let base = FormatOptions::CSV.record_ending(RecordEnding::Byte(b'|'));
    for (format, rows, bytes, positions) in [
        (
            base,
            [Fields(&["alpha"]), Fields(&["two\nlines"]), Fields(&["last"])],
            b"alpha|two\nlines|last|".as_slice(),
            [(0, 1), (6, 1), (16, 2)],
        ),
        (
            base.delimiter(b'\n'),
            [Fields(&["a", "b"]), Fields(&["x\ny", "z"]), Fields(&["c", "d"])],
            b"a\nb|\"x\ny\"\nz|c\nd|",
            [(0, 1), (4, 2), (12, 4)],
        ),
        (
            base.quote(b'\n').quoting(Quoting::Always),
            [Fields(&["a", "b"]), Fields(&["x\ny", "z"]), Fields(&["c", "d"])],
            b"\na\n,\nb\n|\nx\n\ny\n,\nz\n|\nc\n,\nd\n|",
            [(0, 1), (8, 5), (19, 11)],
        ),
    ] {
        let options = IndexOptions::new().format(format);
        let mut output = Vec::new();
        PARSER_BUILDS.set(0);
        let mut index = generate(
            &mut output,
            io::Cursor::new(Vec::new()),
            rows,
            options,
            EmitOptions::new().headers(WriteHeaders::None),
        )
        .unwrap();
        assert_eq!(PARSER_BUILDS.get(), 0, "the fast validator must handle these fields");
        assert_eq!(output, bytes);
        index.verify().unwrap();
        index.validate_reader(output.as_slice()).unwrap();
        let rebuilt = CsvIndex::build(&output, options).unwrap();
        assert_eq!(rebuilt.len(), positions.len());
        assert_eq!(index.len(), rebuilt.len() as u64);
        for (record, (offset, line)) in positions.into_iter().enumerate() {
            assert_eq!(index.record_offset(record).unwrap(), Some(offset));
            assert_eq!(index.record_line(record).unwrap(), Some(line));
            assert_eq!(index.record_offset(record).unwrap(), rebuilt.record_offset(record));
            assert_eq!(index.record_line(record).unwrap(), rebuilt.record_line(record));
        }
    }
}

#[derive(Default)]
enum OutputFault {
    #[default]
    None,
    Zero,
    Write,
    Flush,
}

#[derive(Default)]
struct ShortOutput {
    bytes: Vec<u8>,
    interrupt: bool,
    fault: OutputFault,
}

impl Write for ShortOutput {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        if self.interrupt {
            self.interrupt = false;
            return Err(io::ErrorKind::Interrupted.into());
        }
        if matches!(self.fault, OutputFault::Write) {
            return Err(io::Error::new(io::ErrorKind::PermissionDenied, "output write failed"));
        }
        if matches!(self.fault, OutputFault::Zero) {
            return Ok(0);
        }
        let len = buf.len().min(2);
        self.bytes.extend_from_slice(&buf[..len]);
        Ok(len)
    }

    fn flush(&mut self) -> io::Result<()> {
        if matches!(self.fault, OutputFault::Flush) {
            Err(io::Error::new(io::ErrorKind::PermissionDenied, "output flush failed"))
        } else {
            Ok(())
        }
    }
}

#[test]
fn hashed_output_retries_short_writes_and_interruptions_without_losing_the_prefix() {
    for prefix in [b"".as_slice(), b"x", b"earlier output"] {
        let mut output = ShortOutput::default();
        let mut writer = HashingWriter::new(&mut output);
        if !prefix.is_empty() {
            writer.write_all(prefix).unwrap();
        }
        writer.inner.interrupt = true;
        let tail = b"final output";
        let (len, hash) = writer.finish_with_tail(tail).unwrap();
        let expected = [prefix, tail.as_slice()].concat();
        assert_eq!(output.bytes, expected);
        assert_eq!(len, expected.len() as u64);
        assert_eq!(hash, hash_bytes(&expected));
    }
}

#[test]
fn hashed_output_preserves_write_zero_write_errors_and_flush_errors_in_both_paths() {
    for streamed in [false, true] {
        for fault in 0..3 {
            let mut writer = HashingWriter::new(ShortOutput::default());
            if streamed {
                writer.write_all(b"prefix").unwrap();
            }
            writer.inner.fault = match fault {
                0 => OutputFault::Zero,
                1 => OutputFault::Write,
                _ => OutputFault::Flush,
            };
            let error = writer.finish_with_tail(b"tail").unwrap_err();
            assert_eq!(
                error.kind(),
                if fault == 0 {
                    io::ErrorKind::WriteZero
                } else {
                    io::ErrorKind::PermissionDenied
                }
            );
            assert_eq!(
                error.to_string(),
                match fault {
                    0 => "failed to write whole buffer",
                    1 => "output write failed",
                    _ => "output flush failed",
                }
            );
        }
    }
}

#[test]
fn counted_rows_still_enforce_the_record_limit_after_the_first_value() {
    for limit in [4, 5] {
        let mut output = Vec::new();
        let result = generate(
            &mut output,
            io::Cursor::new(Vec::new()),
            [Row("xy"), Row("long")],
            IndexOptions {
                limits: Limits::new(limit, 100, 1),
                ..IndexOptions::default()
            },
            EmitOptions::new().headers(WriteHeaders::None),
        );
        if limit == 4 {
            assert_eq!(result.unwrap_err().kind(), ErrorKind::RecordTooLarge { limit });
        } else {
            let mut reader = result.unwrap();
            reader.verify().unwrap();
            reader.validate_reader(output.as_slice()).unwrap();
            assert_eq!(output, b"xy\nlong\n");
            assert_eq!(reader.record_offset(1).unwrap(), Some(3));
        }
    }
}

struct Fields(&'static [&'static str]);

impl CsvEncode for Fields {
    fn csv_encode<V: EncodeVisitor + ?Sized>(&self, visitor: &mut V) -> Result<(), Error> {
        for (index, value) in self.0.iter().enumerate() {
            visitor.visit_field(index, "value", value.as_bytes())?;
        }
        Ok(())
    }

    fn field_names() -> &'static [&'static str] {
        &["value"]
    }
}

#[test]
fn counted_values_cannot_bypass_independent_field_count_and_field_byte_limits() {
    for (second, limits, expected) in [
        (Fields(&["a", "b"]), Limits::new(100, 100, 1), ErrorKind::TooManyFields { limit: 1 }),
        (Fields(&["ab"]), Limits::new(100, 1, 2), ErrorKind::FieldTooLarge { limit: 1 }),
    ] {
        let error = generate(
            Vec::new(),
            io::Cursor::new(Vec::new()),
            [Fields(&["x"]), second],
            IndexOptions {
                limits,
                ..IndexOptions::default()
            },
            EmitOptions::new().headers(WriteHeaders::None),
        )
        .unwrap_err();
        assert_eq!(error.kind(), expected);
    }
}

#[test]
fn fully_counted_csv_records_at_all_three_limits_are_not_validated_again() {
    RECORD_VALIDATIONS.set(0);
    PARSER_BUILDS.set(0);
    generate(
        Vec::new(),
        io::Cursor::new(Vec::new()),
        [Row("x"), Row("x")],
        IndexOptions {
            limits: Limits::new(2, 1, 1),
            ..IndexOptions::default()
        },
        EmitOptions::new().headers(WriteHeaders::None),
    )
    .unwrap();
    assert_eq!(RECORD_VALIDATIONS.get(), 1);
    assert_eq!(PARSER_BUILDS.get(), 0);
}

#[test]
fn a_preserved_bom_is_not_invented_when_generation_does_not_emit_one() {
    let mut output = Vec::new();
    generate(
        &mut output,
        io::Cursor::new(Vec::new()),
        [Row("abc")],
        IndexOptions {
            format: FormatOptions::CSV.read_bom(ReadBom::Preserve),
            limits: Limits::new(4, 3, 1),
        },
        EmitOptions::new().headers(WriteHeaders::None),
    )
    .unwrap();
    assert_eq!(output, b"abc\n");
}

#[test]
fn header_encoding_errors_propagate_before_either_output_is_written() {
    let mut output = Vec::new();
    let error = generate(
        &mut output,
        io::Cursor::new(Vec::new()),
        [Row("x")],
        IndexOptions::default(),
        EmitOptions::new().field_count(FieldCount::Exact(0)),
    )
    .unwrap_err();
    assert_eq!(error.kind(), ErrorKind::FieldCountMismatch { expected: 0, actual: 1 });
    assert_eq!(output, [] as [u8; 0]);
}

#[test]
fn raw_validation_reports_fast_limit_errors_and_defers_bare_crs_to_the_parser() {
    let format = FormatOptions::CSV.quoting(Quoting::Raw);
    let mut validator = RecordValidator::new(format, Limits::new(100, 3, 2)).unwrap();
    assert_eq!(
        validator.validate_and_count_newlines(b"long\n").unwrap_err().kind(),
        ErrorKind::FieldTooLarge { limit: 3 }
    );
    PARSER_BUILDS.set(0);
    assert_eq!(validator.validate_and_count_newlines(b"x\ry\n").unwrap(), ValidatedRecord::plain(1));
    assert_eq!(PARSER_BUILDS.get(), 1);
}

#[test]
fn validator_construction_errors_preserve_the_invalid_format_in_both_lazy_paths() {
    for quoting in [Quoting::Raw, Quoting::Necessary] {
        let format = FormatOptions::CSV.delimiter(b'"').quoting(quoting);
        let expected = format.validate().unwrap_err().to_string();
        let error = RecordValidator::new(format, Limits::DEFAULT).err().unwrap();
        assert_eq!(error.kind(), ErrorKind::Configuration);
        assert_eq!(error.to_string(), expected);
        let error = validate_record(None, &mut None, b"x\n", format, Limits::DEFAULT).unwrap_err();
        assert_eq!(error.kind(), ErrorKind::Configuration);
        assert_eq!(error.to_string(), expected);
    }
}

#[test]
fn generate_path_rejects_directory_destinations_without_replacing_existing_files() {
    let dir = tempfile::tempdir().unwrap();

    // Case 1: index_path is an existing directory; existing CSV source must stay untouched.
    let source_path = dir.path().join("existing.csv");
    let index_dir = dir.path().join("index_dir");
    fs::write(&source_path, b"original,csv\n").unwrap();
    fs::create_dir(&index_dir).unwrap();
    let error = generate_path(&source_path, &index_dir, [Row("new")], IndexOptions::default(), EmitOptions::new())
        .err()
        .unwrap();
    assert_eq!(error.kind(), ErrorKind::Io(io::ErrorKind::IsADirectory));
    assert_eq!(fs::read(&source_path).unwrap(), b"original,csv\n");

    // Case 2: source_path is an existing directory; existing index file must stay untouched.
    let source_dir = dir.path().join("source_dir");
    let index_path = dir.path().join("existing.idx");
    fs::create_dir(&source_dir).unwrap();
    fs::write(&index_path, b"original-index").unwrap();
    let error = generate_path(&source_dir, &index_path, [Row("new")], IndexOptions::default(), EmitOptions::new())
        .err()
        .unwrap();
    assert_eq!(error.kind(), ErrorKind::Io(io::ErrorKind::IsADirectory));
    assert_eq!(fs::read(&index_path).unwrap(), b"original-index");
}

#[test]
#[cfg_attr(
    miri,
    ignore = "filesystem integration runs natively and under cargo careful; in-memory reader and writer tests are the manual Miri targets"
)]
fn paired_commit_failures_preserve_outputs_and_identify_the_failing_stage() {
    for (target, stage, fail_at) in [
        ("source CSV", "sync", 1),
        ("index", "sync", 2),
        ("source CSV", "rename", 1),
        ("index", "rename", 2),
    ] {
        let directory = tempfile::tempdir().unwrap();
        let source = directory.path().join("data.csv");
        let index = directory.path().join("data.idx");
        fs::write(&source, b"old CSV").unwrap();
        fs::write(&index, b"old index").unwrap();
        let mut syncs = 0;
        let mut renames = 0;
        let fault = || io::Error::new(io::ErrorKind::PermissionDenied, "injected failure");
        let error = generate_path_with(
            &source,
            &index,
            [Row("new")],
            IndexOptions::default(),
            EmitOptions::new().headers(WriteHeaders::None),
            |file| {
                syncs += 1;
                if stage == "sync" && syncs == fail_at {
                    return Err(fault());
                }
                file.sync_all()
            },
            |from, to| {
                renames += 1;
                if stage == "rename" && renames == fail_at {
                    return Err(fault());
                }
                fs::rename(from, to)
            },
        )
        .unwrap_err();

        assert_eq!(error.kind(), ErrorKind::Io(io::ErrorKind::PermissionDenied));
        let output = std::error::Error::source(&error).unwrap();
        assert_eq!(
            output.to_string(),
            format!("{target} output I/O error: commit {stage} failed: injected failure")
        );
        let commit = output.source().unwrap();
        assert_eq!(commit.to_string(), format!("commit {stage} failed: injected failure"));
        let cause = commit.source().unwrap().downcast_ref::<io::Error>().unwrap();
        assert_eq!(cause.kind(), io::ErrorKind::PermissionDenied);
        assert_eq!(cause.to_string(), "injected failure");

        let attempts = if stage == "sync" { (fail_at, 0) } else { (2, fail_at) };
        assert_eq!((syncs, renames), attempts);
        let expected = if stage == "rename" && fail_at == 2 {
            b"new\n".as_slice()
        } else {
            b"old CSV"
        };
        assert_eq!(fs::read(&source).unwrap(), expected);
        assert_eq!(fs::read(&index).unwrap(), b"old index");
        assert_eq!(fs::read_dir(directory.path()).unwrap().count(), 2);
    }
}

#[test]
fn validators_allocate_only_when_the_selected_format_requires_a_parser() {
    for (quoting, builds) in [(Quoting::Raw, 0), (Quoting::Necessary, 1)] {
        PARSER_BUILDS.set(0);
        let mut validator = RecordValidator::new(FormatOptions::CSV.quoting(quoting), Limits::DEFAULT).unwrap();
        assert_eq!(PARSER_BUILDS.get(), builds);
        for _ in 0..3 {
            validator.validate_and_count_newlines(b"one,record\n").unwrap();
        }
        assert_eq!(PARSER_BUILDS.get(), builds);
    }
}

#[test]
fn parser_reuse_survives_eof_completion_and_early_multiple_record_rejection() {
    for input in [b"one,record".as_slice(), b"first,row\nsecond,row\n"] {
        PARSER_BUILDS.set(0);
        let mut validator = RecordValidator::new(FormatOptions::CSV, Limits::DEFAULT).unwrap();
        let result = validator.validate_with_parser(input);
        if input.ends_with(b"\n") {
            assert_eq!(result.unwrap_err().kind(), ErrorKind::Encode);
        } else {
            result.unwrap();
        }
        validator.validate_with_parser(b"next,value").unwrap();
        assert_eq!(PARSER_BUILDS.get(), 1);
    }
}

#[test]
fn multibyte_delimiters_are_validated_as_whole_sequences() {
    let format = FormatOptions::CSV.delimiter_sequence(b"||");
    let mut output = Vec::new();
    let mut reader = generate(
        &mut output,
        io::Cursor::new(Vec::new()),
        [Fields(&["x", "y"]), Fields(&["a", "b"])],
        IndexOptions {
            format,
            limits: Limits::new(100, 100, 2),
        },
        EmitOptions::new().headers(WriteHeaders::None),
    )
    .unwrap();
    assert_eq!(output, b"x||y\na||b\n");
    reader.verify().unwrap();
    reader.validate_reader(output.as_slice()).unwrap();
}

struct FailingIndex(io::Cursor<Vec<u8>>);

impl Read for FailingIndex {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.0.read(buf)
    }
}

impl Seek for FailingIndex {
    fn seek(&mut self, pos: SeekFrom) -> io::Result<u64> {
        self.0.seek(pos)
    }
}

impl Write for FailingIndex {
    fn write(&mut self, _: &[u8]) -> io::Result<usize> {
        Err(io::Error::new(io::ErrorKind::PermissionDenied, "entry flush failed"))
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

#[test]
fn writing_a_full_entry_buffer_propagates_the_index_sink_failure() {
    let error = generate(
        Vec::new(),
        FailingIndex(io::Cursor::new(Vec::new())),
        (0..10_000).map(|_| Row("x")),
        IndexOptions::default(),
        EmitOptions::new().headers(WriteHeaders::None),
    )
    .err()
    .unwrap();
    assert_eq!(error.kind(), ErrorKind::Io(io::ErrorKind::PermissionDenied));
    assert_eq!(
        error.into_io_error().unwrap().to_string(),
        "index output I/O error: entry flush failed"
    );
}

#[test]
fn newline_dialects_do_not_rescan_unquoted_fields_to_count_impossible_line_feeds() {
    let fast = FastValidator::for_format(FormatOptions::CSV).unwrap();
    for (record, lines, scanned) in [
        (b"x,y\n".as_slice(), 1, 0),
        (b"last\n".as_slice(), 1, 0),
        (b"empty,\n".as_slice(), 1, 0),
        (b"\"a\nb\",tail\n".as_slice(), 2, 3),
    ] {
        NEWLINE_SCAN_BYTES.set(0);
        assert_eq!(fast.validate(record, Limits::DEFAULT).unwrap(), Some(lines));
        assert_eq!(NEWLINE_SCAN_BYTES.get(), scanned);
    }
}

#[test]
fn resolved_destination_rejects_nameless_paths_and_propagates_non_missing_errors() {
    for path in [Path::new(""), Path::new("/")] {
        let error = resolved_destination_with(path, &mut |_| Ok(PathBuf::new()), &mut |_| Ok(PathBuf::new())).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::InvalidInput);
        assert_eq!(error.to_string(), "a destination path must name a file");
    }

    let error = resolved_destination_with(
        Path::new("dir/source.csv"),
        &mut |_| Err(io::Error::new(io::ErrorKind::PermissionDenied, "denied")),
        &mut |_| Ok(PathBuf::new()),
    )
    .unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::PermissionDenied);
}

#[test]
#[cfg_attr(
    miri,
    ignore = "filesystem integration runs natively and under cargo careful; in-memory reader and writer tests are the manual Miri targets"
)]
fn bind_distinct_destinations_rejects_identical_normalized_and_hardlinked_paths() {
    let directory = tempfile::tempdir().unwrap();
    let canonical = fs::canonicalize(directory.path()).unwrap();
    let source = directory.path().join("data.csv");
    let hardlink = directory.path().join("hardlink.idx");
    fs::write(&source, b"a,b\n").unwrap();
    fs::hard_link(&source, &hardlink).unwrap();

    for (src, idx) in [
        (source.clone(), source.clone()),
        (directory.path().join("./data.csv"), source.clone()),
        (source.clone(), hardlink),
    ] {
        let error = bind_distinct_destinations(&src, &idx).err().unwrap();
        assert_eq!(error.kind(), ErrorKind::Configuration);
        assert_eq!(error.to_string(), "source and index paths must name distinct files");
    }

    let distinct = directory.path().join("distinct.idx");
    let bound = bind_distinct_destinations(&source, &distinct).unwrap();
    assert_eq!(bound.source, canonical.join("data.csv"));
    assert_eq!(bound.index_directory, canonical);
    assert_eq!(bound.index_name, "distinct.idx");
    assert_eq!(bound.index_resolved, canonical.join("distinct.idx"));
}

#[cfg(unix)]
#[test]
#[cfg_attr(
    miri,
    ignore = "filesystem integration runs natively and under cargo careful; in-memory reader and writer tests are the manual Miri targets"
)]
fn generate_path_reuses_bound_paths_even_if_directory_symlink_changes_mid_generation() {
    use std::os::unix::fs::symlink;

    let root = tempfile::tempdir().unwrap();
    let dir_a = root.path().join("a");
    let dir_b = root.path().join("b");
    let link = root.path().join("active");
    fs::create_dir(&dir_a).unwrap();
    fs::create_dir(&dir_b).unwrap();
    symlink(&dir_a, &link).unwrap();

    // Reject symlinked alias before creating either file.
    let alias = dir_a.join("alias.idx");
    symlink(dir_a.join("out.csv"), &alias).unwrap();
    let error = generate_path(
        link.join("out.csv"),
        &alias,
        [Row("alpha")],
        IndexOptions::default(),
        EmitOptions::new(),
    )
    .err()
    .unwrap();
    assert_eq!(error.kind(), ErrorKind::Configuration);
    assert!(!dir_a.join("out.csv").exists());
    fs::remove_file(&alias).unwrap();

    // Repoint the parent symlink while the iterator is running; both outputs stay in dir_a.
    let mut repointed = false;
    let rows = ["alpha", "beta"].into_iter().map(|value| {
        if !repointed {
            repointed = true;
            fs::remove_file(&link).unwrap();
            symlink(&dir_b, &link).unwrap();
        }
        Row(value)
    });
    let mut reader = generate_path(
        link.join("out.csv"),
        link.join("out.idx"),
        rows,
        IndexOptions::default(),
        EmitOptions::new().headers(WriteHeaders::None),
    )
    .unwrap();
    reader.verify().unwrap();
    assert_eq!(fs::read(dir_a.join("out.csv")).unwrap(), b"alpha\nbeta\n");
    assert_eq!(reader.len(), 2);
    assert_eq!(fs::read_dir(&dir_b).unwrap().count(), 0);
}
