// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Persistent index tests.
//!
//! Exercises `CsvIndex`, `CsvIndexReader`, and `IndexOptions`: index
//! construction and seeking, persistence and format encoding, validation
//! against a source, rejection of corrupted indexes, and the error paths of
//! both the eager and the lazy index readers.

use std::cell::RefCell;
use std::error::Error as StdError;
use std::fs;
use std::io::{self, Cursor, Read, Seek, SeekFrom, Write};
use std::rc::Rc;

use coseva::config::{
    BlankRecords, EmitOptions, Escape, FormatOptions, Limits, Nulls, Quoting, ReadBom, RecordEnding, Recovery, Syntax, Whitespace, WriteBom,
};
use coseva::encoding::CsvEncode;
use coseva::index::{CsvIndex, CsvIndexReader, IndexOptions};
use coseva::{Error, ErrorKind, Location};
use xxhash_rust::xxh3::xxh3_128;

mod common;

use common::{FailingReader, FailingSink};

#[test]
fn indexes_roundtrip_identically_with_native_and_fallback_hashing() {
    for records in [0, 1, 128, 129, 4_097, 20_000] {
        let source = b"a,b\n".repeat(records);
        let expected = CsvIndex::build(&source, IndexOptions::new()).unwrap();
        assert_eq!(expected.len(), records);
        let mut native = Vec::new();
        expected.save_to(&mut native).unwrap();
        coseva_unsafe::test_support::without_avx2(|| {
            let rebuilt = CsvIndex::build(&source, IndexOptions::new()).unwrap();
            let mut fallback = Vec::new();
            rebuilt.save_to(&mut fallback).unwrap();
            assert_eq!(fallback, native);
            let loaded = CsvIndex::load_from(Cursor::new(&fallback)).unwrap();
            assert_eq!(loaded, expected);
            loaded.validate_source(&source).unwrap();
            let mut reader = CsvIndexReader::new(Cursor::new(fallback)).unwrap();
            reader.verify().unwrap();
            for record in [0, records / 2, records.saturating_sub(1)] {
                if record < records {
                    assert_eq!(reader.record_offset(record).unwrap(), expected.record_offset(record));
                    assert_eq!(reader.record_line(record).unwrap(), expected.record_line(record));
                }
            }
        });
    }
}

#[test]
fn nondefault_multiblock_golden_pins_offsets_lines_and_wire_bytes() -> Result<(), Box<dyn StdError>> {
    let source = include_bytes!("fixtures/index/golden-v11-dialect.csv");
    let stored = include_bytes!("fixtures/index/golden-v11-dialect.idx");
    let format = FormatOptions::CSV
        .delimiter(b';')
        .record_ending(RecordEnding::CrLf)
        .escape(Escape::Backslash(b'\\'))
        .comment(Some(b'#'))
        .trim(Whitespace::ALL.unquoted_only())
        .nulls(Nulls::PostgresCsv);
    let loaded = CsvIndex::load_from(Cursor::new(stored))?;
    assert_eq!(loaded.len(), 130);
    assert_eq!(loaded.format(), format);
    assert_eq!(loaded.record_offset(1), Some(2118));
    assert_eq!(loaded.record_line(1), Some(303));
    loaded.validate_source(source)?;
    let mut produced = Vec::new();
    CsvIndex::build(source, IndexOptions::new().format(format))?.save_to(&mut produced)?;
    assert_eq!(produced, stored.as_slice());

    let mut reader = CsvIndexReader::new(Cursor::new(stored))?;
    reader.verify()?;
    for record in [0, 1, 63, 64, 65, 127, 128, 129] {
        assert_eq!(reader.record_offset(record)?, loaded.record_offset(record));
        assert_eq!(reader.record_line(record)?, loaded.record_line(record));
        let location = reader.location(record)?;
        assert_eq!(location.byte as u64, loaded.record_offset(record).unwrap());
        assert_eq!(location.line, if record == 0 { 1 } else { 301 + 2 * record as u64 });
        let mut parser = reader.parser_at_reader(Cursor::new(source), record)?;
        let mut line = parser.next_line()?.expect("indexed row");
        assert_eq!(line.record()?.get(0), Some(record.to_string().as_bytes()));
    }
    Ok(())
}

#[test]
fn reader_verification_is_cached_after_the_first_seek() -> Result<(), Box<dyn StdError>> {
    struct Counted {
        inner: Cursor<Vec<u8>>,
        bytes: Rc<std::cell::Cell<usize>>,
    }
    impl Read for Counted {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            let count = self.inner.read(buf)?;
            self.bytes.set(self.bytes.get() + count);
            Ok(count)
        }
    }
    impl Seek for Counted {
        fn seek(&mut self, pos: io::SeekFrom) -> io::Result<u64> {
            self.inner.seek(pos)
        }
    }
    let source = b"a,b\n".repeat(20_000);
    let mut stored = Vec::new();
    CsvIndex::build(&source, IndexOptions::default())?.save_to(&mut stored)?;
    let length = stored.len();
    let bytes = Rc::new(std::cell::Cell::new(0));
    let mut reader = CsvIndexReader::new(Counted {
        inner: Cursor::new(stored),
        bytes: Rc::clone(&bytes),
    })?;
    bytes.set(0);
    drop(reader.parser_at_reader(Cursor::new(&source), 64)?);
    assert!(bytes.get() >= length, "the first seek verifies the whole index");
    bytes.set(0);
    drop(reader.parser_at_reader(Cursor::new(&source), 128)?);
    assert!(bytes.get() > 0);
    assert!(
        bytes.get() < 512,
        "a verified index only reads one directory entry and block: {}",
        bytes.get()
    );
    Ok(())
}

#[cfg(feature = "multibyte")]
#[test]
#[cfg_attr(
    miri,
    ignore = "filesystem integration runs natively and under cargo careful; in-memory reader and writer tests are the manual Miri targets"
)]
fn multibyte_indexes_build_stream_save_load_and_seek() -> Result<(), Box<dyn StdError>> {
    let source = b"a::\"multi\nline\"<>b::tail<>";
    let format = FormatOptions::CSV.delimiter_sequence(b"::").record_ending_sequence(b"<>");
    let options = IndexOptions::new().format(format);
    let directory = common::temp_dir("index-multibyte")?;
    let source_path = directory.path().join("source.csv");
    let index_path = directory.path().join("source.idx");
    fs::write(&source_path, source)?;
    let built = CsvIndex::build(source, options)?;
    built.save(&index_path)?;
    assert_eq!(CsvIndex::load(&index_path)?, built);
    coseva::index::create_path(&source_path, &index_path, options)?;
    let mut reader = CsvIndexReader::open(&index_path)?;
    reader.verify()?;
    assert_eq!(reader.len(), 2);
    for record in 0..2 {
        assert_eq!(reader.record_offset(record)?, built.record_offset(record));
        assert_eq!(reader.record_line(record)?, built.record_line(record));
        let mut parser = reader.parser_at_path(&source_path, record)?;
        let mut line = parser.next_line()?.expect("indexed row");
        let row = line.record()?;
        assert_eq!(row.get(0), Some(if record == 0 { b"a".as_slice() } else { b"b".as_slice() }));
        assert_eq!(
            row.get(1),
            Some(if record == 0 {
                b"multi\nline".as_slice()
            } else {
                b"tail".as_slice()
            })
        );
    }
    Ok(())
}

#[cfg(not(feature = "multibyte"))]
#[test]
fn persisted_multibyte_separator_tails_are_rejected_without_multibyte_feature() -> Result<(), Box<dyn StdError>> {
    // Fixed header layout: 8 magic + 4 version + 8 source_len + 16 hash = 36,
    // followed by 17 single-byte format fields, then two 4-byte tail slots
    // (delimiter tail at 53..57, record-ending tail at 57..61).
    const DELIMITER_TAIL_OFF: usize = 36 + 17;
    const ENDING_TAIL_OFF: usize = DELIMITER_TAIL_OFF + 4;

    let base = valid_index_bytes(b"a,b\n1,2\n")?;
    for (label, offset, tail_byte) in [
        ("delimiter tail", DELIMITER_TAIL_OFF, b'|'),
        ("record-ending tail", ENDING_TAIL_OFF, b'@'),
    ] {
        let mut bytes = base.clone();
        bytes[offset] = 1;
        bytes[offset + 1] = tail_byte;
        bytes[offset + 2] = 0;
        bytes[offset + 3] = 0;
        reseal(&mut bytes);

        let eager = CsvIndex::load_from(Cursor::new(&bytes)).expect_err("nonempty multibyte tail must be rejected");
        assert_eq!(eager.kind(), ErrorKind::Configuration, "load_from {label}");
        assert!(eager.to_string().contains("multibyte"), "load_from {label}: {eager}");

        let lazy = CsvIndexReader::new(Cursor::new(bytes)).expect_err("nonempty multibyte tail must be rejected");
        assert_eq!(lazy.kind(), ErrorKind::Configuration, "CsvIndexReader::new {label}");
        assert!(lazy.to_string().contains("multibyte"), "CsvIndexReader::new {label}: {lazy}");
    }
    Ok(())
}

#[test]
fn load_retries_interrupted_block_refills_and_reports_truncation() -> Result<(), Box<dyn StdError>> {
    let source = b"a,b\n".repeat(20_000);
    let index = CsvIndex::build(&source, IndexOptions::default())?;
    let mut bytes = Vec::new();
    index.save_to(&mut bytes)?;
    let loaded = CsvIndex::load_from(FailingReader::new(bytes.clone()).interrupt_on_read(2))?;
    assert_eq!(loaded, index);

    let error = CsvIndex::load_from(FailingReader::new(bytes).fail_on_read(2, io::ErrorKind::UnexpectedEof))
        .expect_err("a truncated block refill must fail");
    assert!(matches!(error.kind(), ErrorKind::InvalidIndex));
    Ok(())
}

fn create_private_test_directory() -> Result<common::TempDir, Box<dyn StdError>> {
    Ok(common::temp_dir("coseva-index")?)
}

/// Bytes of the fixed header shared by every persisted index. Index files
/// trail the stored positions with two 16-byte checksums (entries, then
/// header) — see `TRAILER_BYTES`. This mirrors the private
/// `FIXED_HEADER_BYTES` constant in `crates/coseva/src/index/format.rs` and is
/// a stable part of the on-disk format.
const FIXED_HEADER_BYTES: usize = 93;

/// Byte offset of encoded format options within the fixed header.
const FORMAT_OFFSET: usize = 36;

/// Byte offset of the stored positions within a saved index. They begin with
/// the first block, whose first 16 bytes are record zero's offset and line,
/// followed by the block's widths byte and its deltas.
const ENTRY_OFFSET: usize = FIXED_HEADER_BYTES;

/// Byte offset of the declared record count within the fixed header.
const COUNT_OFFSET: usize = FIXED_HEADER_BYTES - 8;

/// Size in bytes of a single `xxh3_128` checksum.
const CHECKSUM_BYTES: usize = 16;

/// Size in bytes of the trailer written after the stored positions: an
/// entries checksum followed by a header checksum.
const TRAILER_BYTES: usize = 2 * CHECKSUM_BYTES;

const GOLDEN_SOURCE: &[u8] = include_bytes!("fixtures/index/golden.csv");
const GOLDEN_V11_INDEX: &[u8] = include_bytes!("fixtures/index/golden-v11.idx");
const GOLDEN_V10_INDEX: &[u8] = include_bytes!("fixtures/index/golden-v10.idx");

/// The trailer the current version writes after `header` and `entries`: the
/// entries checksum (binding the header checksum to the entries' digest), then
/// the header checksum.
fn current_trailer(header: &[u8], entries: &[u8]) -> Vec<u8> {
    let header_checksum = xxh3_128(header).to_le_bytes();
    let entries_digest = xxh3_128(entries).to_le_bytes();
    let mut trailer = xxh3_128(&[header_checksum, entries_digest].concat()).to_le_bytes().to_vec();
    trailer.extend_from_slice(&header_checksum);
    trailer
}

/// Rewrite both trailer checksums of a current-version index to match its
/// header and entries as they now are.
fn reseal(bytes: &mut [u8]) {
    let trailer_at = bytes.len() - TRAILER_BYTES;
    let trailer = current_trailer(&bytes[..FIXED_HEADER_BYTES], &bytes[ENTRY_OFFSET..trailer_at]);
    bytes[trailer_at..].copy_from_slice(&trailer);
}

/// Build an index for `source` with `format`, save it, then load it back.
/// Returns (original, round-tripped) pair.
fn save_and_load(
    source: &[u8],
    format: FormatOptions,
    dir: &std::path::Path,
    stem: &str,
) -> Result<(CsvIndex, CsvIndex), Box<dyn StdError>> {
    let options = IndexOptions::new().format(format).limits(Limits::DEFAULT);
    let original = CsvIndex::build(source, options)?;
    let path = dir.join(format!("{stem}.idx"));
    original.save(&path)?;
    let loaded = CsvIndex::load(&path)?;
    fs::remove_file(&path)?;
    Ok((original, loaded))
}

/// Build a [`CsvIndex`], save it to disk, and open it as a <code>[CsvIndexReader]<File></code>.
fn build_and_open_reader(
    source: &[u8],
    format: FormatOptions,
    dir: &std::path::Path,
    stem: &str,
) -> Result<(std::path::PathBuf, CsvIndexReader<std::fs::File>), Box<dyn StdError>> {
    let options = IndexOptions::new().format(format).limits(Limits::DEFAULT);
    let index = CsvIndex::build(source, options)?;
    let path = dir.join(format!("{stem}.idx"));
    index.save(&path)?;
    let reader = CsvIndexReader::open(&path)?;
    Ok((path, reader))
}

/// Build a valid index over `source`, save it, and return the raw bytes.
fn valid_index_bytes(source: &[u8]) -> Result<Vec<u8>, Box<dyn StdError>> {
    let mut bytes = Vec::new();
    CsvIndex::build(source, IndexOptions::default())?.save_to(&mut bytes)?;
    Ok(bytes)
}

/// Build a valid index for `source` entirely in memory (no file I/O).
fn index_bytes_in_memory(source: &[u8]) -> Result<Vec<u8>, Box<dyn StdError>> {
    let reader = coseva::index::create(Cursor::new(source.to_vec()), Cursor::new(Vec::<u8>::new()), IndexOptions::default())?;
    Ok(reader.into_inner().into_inner())
}

#[test]
fn index_seeks_to_exact_records() -> Result<(), Box<dyn StdError>> {
    let source = b"a,b\n\"c\nc\",d\ne,f\n";
    let index = CsvIndex::build(source, IndexOptions::default())?;
    assert_eq!(index.len(), 3);
    assert_eq!(index.record_offset(0), Some(0));
    assert_eq!(index.record_offset(1), Some(4));
    assert_eq!(index.record_line(0), Some(1));
    assert_eq!(index.record_line(1), Some(2));
    assert_eq!(index.record_line(2), Some(4));

    let mut reader = index.parser_at(source, 1)?;
    assert_eq!(reader.location().line, 2);
    let (first, second) = {
        let mut line = reader.next_line()?.expect("missing indexed row");
        let row = line.record()?;
        (row.get(0).map(<[u8]>::to_vec), row.get(1).map(<[u8]>::to_vec))
    };
    assert_eq!(first.as_deref(), Some(b"c\nc".as_slice()));
    assert_eq!(second.as_deref(), Some(b"d".as_slice()));
    assert_eq!(reader.location().line, 4);
    Ok(())
}

#[test]
fn indexed_parsers_report_positions_against_the_whole_source() -> Result<(), Box<dyn StdError>> {
    let source = b"a,1\nb,2\nc,3\nd,4\n";
    let index = CsvIndex::build(source, IndexOptions::default())?;

    let mut reader = index.parser_at(source, 2)?;
    // The seek restores all three counters, not just the physical line.
    assert_eq!(reader.location().byte, 8);
    assert_eq!(reader.location().line, 3);
    assert_eq!(reader.location().record, 2);

    let (field, range, position) = {
        let mut line = reader.next_line()?.expect("missing indexed row");
        let row = line.record()?;
        (row.get(0).map(<[u8]>::to_vec), row.byte_range(), row.index())
    };
    assert_eq!(field.as_deref(), Some(b"c".as_slice()));
    // Extents are absolute against the file rather than a seeked suffix.
    assert_eq!(range, 8..12);
    assert_eq!(position, 2);

    // Reading on keeps counting from the seeked record.
    let next = {
        let mut line = reader.next_line()?.expect("missing following row");
        let row = line.record()?;
        (row.get(0).map(<[u8]>::to_vec), row.byte_range(), row.index())
    };
    assert_eq!(next.0.as_deref(), Some(b"d".as_slice()));
    assert_eq!(next.1, 12..16);
    assert_eq!(next.2, 3);
    assert_eq!(reader.location().line, 5);
    Ok(())
}

#[test]
fn index_preserves_bom_bytes_at_noninitial_record_offsets() -> Result<(), Box<dyn StdError>> {
    let source = b"a,b\n\"\xEF\xBB\xBFdata\",value\n";
    let index = CsvIndex::build(source, IndexOptions::default())?;
    let mut reader = index.parser_at(source, 1)?;
    let mut line = reader.next_line()?.expect("missing indexed row");
    let row = line.record()?;
    assert_eq!(row.get(0), Some(b"\xEF\xBB\xBFdata".as_slice()));
    assert_eq!(row.get(1), Some(b"value".as_slice()));
    Ok(())
}

#[test]
fn index_entry_points_accept_any_byte_source() -> Result<(), Box<dyn StdError>> {
    let source = String::from("a,b\nc,d\n");
    let index = CsvIndex::build(&source, IndexOptions::default())?;
    assert_eq!(index.len(), 2);
    index.validate_source(&source)?;
    let mut reader = index.parser_at(&source, 1)?;
    let mut line = reader.next_line()?.expect("missing record");
    let record = line.record()?;
    assert_eq!(record.get(0), Some(b"c".as_slice()));
    Ok(())
}

#[test]
fn commented_preset_indexes_only_data_records() -> Result<(), Box<dyn StdError>> {
    let source = b"# ignored\n\nvalue,row\n";
    let index = CsvIndex::build(
        source,
        IndexOptions::new().format(FormatOptions::COMMENTED_CSV).limits(Limits::DEFAULT),
    )?;
    assert_eq!(index.len(), 1);
    assert_eq!(index.record_offset(0), Some(11));
    let mut reader = index.parser_at(source, 0)?;
    let mut line = reader.next_line()?.expect("missing indexed record");
    let record = line.record()?;
    assert_eq!(record.iter().collect::<Vec<_>>(), [b"value".as_slice(), b"row".as_slice()],);
    Ok(())
}

#[test]
fn csv_index_is_empty_returns_true_for_empty_source() -> Result<(), Box<dyn StdError>> {
    let index = CsvIndex::build(b"", IndexOptions::default())?;
    assert!(index.is_empty());
    assert_eq!(index.len(), 0);
    Ok(())
}

#[test]
fn csv_index_is_empty_returns_false_for_nonempty_source() -> Result<(), Box<dyn StdError>> {
    let index = CsvIndex::build(b"a,b\n", IndexOptions::default())?;
    assert!(!index.is_empty());
    Ok(())
}

#[test]
fn parser_at_reports_absolute_record_index() -> Result<(), Box<dyn StdError>> {
    // `parser_at` seeks over the whole source, so the counters it restores
    // must be absolute. The first record read back through record 2 has to
    // report index 2, not a suffix-local zero.
    let source = b"a,1\nb,2\nc,3\nd,4\n";
    let index = CsvIndex::build(source, IndexOptions::default())?;
    let mut reader = index.parser_at(source, 2)?;
    assert_eq!(reader.location().record, 2);
    assert_eq!(reader.location().byte, 8);
    assert_eq!(reader.location().line, 3);
    let mut line = reader.next_line()?.expect("record present");
    let record = line.record()?;
    assert_eq!(record.index(), 2);
    assert_eq!(record.get(0), Some(b"c".as_slice()));
    Ok(())
}

#[test]
fn indexes_a_single_record_without_a_terminator() -> Result<(), Box<dyn StdError>> {
    // A source whose only record has no trailing newline still yields one
    // entry whose offset is the record start and whose line is 1.
    let source = b"solo,row";
    let index = CsvIndex::build(source, IndexOptions::default())?;
    assert_eq!(index.len(), 1);
    assert_eq!(index.record_offset(0), Some(0));
    assert_eq!(index.record_line(0), Some(1));
    assert_eq!(
        index.parser_at(source, 1).expect_err("record 1 does not exist").kind(),
        ErrorKind::RecordOutOfRange { record: 1 },
    );
    let mut reader = index.parser_at(source, 0)?;
    let mut line = reader.next_line()?.expect("record present");
    let record = line.record()?;
    assert_eq!(record.get(0), Some(b"solo".as_slice()));
    assert_eq!(record.get(1), Some(b"row".as_slice()));
    Ok(())
}

#[test]
fn csv_index_parser_at_reader_seeks_via_cursor() -> Result<(), Box<dyn StdError>> {
    let source = b"aa,1\nbb,2\ncc,3\n";
    let index = CsvIndex::build(source, IndexOptions::default())?;
    let cursor = Cursor::new(source.to_vec());
    let mut parser = index.parser_at_reader(cursor, 1)?;
    let mut line = parser.next_line()?.expect("record present");
    let record = line.record()?;
    assert_eq!(record.get(0), Some(b"bb".as_slice()));
    assert_eq!(record.index(), 1);
    Ok(())
}

#[test]
fn csv_index_parser_at_reader_rejects_length_mismatch() -> Result<(), Box<dyn StdError>> {
    let source = b"a,1\nb,2\n";
    let index = CsvIndex::build(source, IndexOptions::default())?;
    // Source with different length
    let wrong = Cursor::new(b"a,1\nb,2\nc,3\n".to_vec());
    let error = index.parser_at_reader(wrong, 0).expect_err("length mismatch must be rejected");
    assert_eq!(error.kind(), ErrorKind::SourceMismatch);
    Ok(())
}

#[test]
#[cfg_attr(
    miri,
    ignore = "filesystem integration runs natively and under cargo careful; in-memory reader and writer tests are the manual Miri targets"
)]
fn csv_index_parser_at_path_seeks_to_indexed_record() -> Result<(), Box<dyn StdError>> {
    let source = b"p,1\nq,2\nr,3\n";
    let index = CsvIndex::build(source, IndexOptions::default())?;
    let dir = create_private_test_directory()?;
    let source_path = dir.join("source.csv");
    fs::write(&source_path, source)?;
    let mut parser = index.parser_at_path(&source_path, 2)?;
    let mut line = parser.next_line()?.expect("record present");
    let record = line.record()?;
    assert_eq!(record.get(0), Some(b"r".as_slice()));
    assert_eq!(record.index(), 2);
    fs::remove_file(&source_path)?;
    fs::remove_dir(&dir)?;
    Ok(())
}

#[test]
#[cfg_attr(
    miri,
    ignore = "filesystem integration runs natively and under cargo careful; in-memory reader and writer tests are the manual Miri targets"
)]
fn csv_index_parser_at_path_rejects_out_of_range_record() -> Result<(), Box<dyn StdError>> {
    let source = b"a,b\n";
    let index = CsvIndex::build(source, IndexOptions::default())?;
    let dir = create_private_test_directory()?;
    let source_path = dir.join("source.csv");
    fs::write(&source_path, source)?;
    let error = index.parser_at_path(&source_path, 99).expect_err("out-of-range must fail");
    assert_eq!(error.kind(), ErrorKind::RecordOutOfRange { record: 99 });
    fs::remove_file(&source_path)?;
    fs::remove_dir(&dir)?;
    Ok(())
}

#[test]
fn parser_at_rejects_wrong_source() -> Result<(), Box<dyn StdError>> {
    // validate_source fails when a different buffer is supplied.
    let source = b"a,b\nc,d\n";
    let index = CsvIndex::build(source, IndexOptions::default())?;
    let wrong_source = b"totally different bytes";
    let err = index.parser_at(wrong_source, 0).expect_err("wrong source must be rejected");
    assert_eq!(err.kind(), ErrorKind::SourceMismatch);
    Ok(())
}

#[test]
fn parser_at_rejects_out_of_range_record() -> Result<(), Box<dyn StdError>> {
    // location_at fails for a record beyond the index.
    let source = b"a,b\nc,d\n";
    let index = CsvIndex::build(source, IndexOptions::default())?;
    let err = index.parser_at(source, 99).expect_err("out-of-range record must be rejected");
    assert!(matches!(err.kind(), ErrorKind::RecordOutOfRange { .. }));
    Ok(())
}

/// A byte source that counts how many times [`AsRef::as_ref`] is invoked.
///
/// `bind` acquires the slice through [`AsRef::as_ref`] once to validate and
/// hash it; subsequent `BoundSource::parser_at` seeks borrow the retained
/// slice without calling `AsRef::as_ref` or rehashing the source again.
struct CountingSource<'a> {
    bytes: &'a [u8],
    calls: std::cell::Cell<usize>,
}

impl<'a> CountingSource<'a> {
    fn new(bytes: &'a [u8]) -> Self {
        Self {
            bytes,
            calls: std::cell::Cell::new(0),
        }
    }
}

impl AsRef<[u8]> for CountingSource<'_> {
    fn as_ref(&self) -> &[u8] {
        self.calls.set(self.calls.get() + 1);
        self.bytes
    }
}

#[test]
fn bind_rejects_a_mismatched_source() -> Result<(), Box<dyn StdError>> {
    let source = b"a,b\nc,d\n";
    let index = CsvIndex::build(source, IndexOptions::default())?;
    let wrong_source = b"totally different bytes";
    let err = index
        .bind(wrong_source)
        .expect_err("a mismatched source must be rejected before any seek");
    assert_eq!(err.kind(), ErrorKind::SourceMismatch);
    Ok(())
}

#[test]
fn bound_source_parser_at_rejects_out_of_range_record() -> Result<(), Box<dyn StdError>> {
    let source = b"a,b\nc,d\n";
    let index = CsvIndex::build(source, IndexOptions::default())?;
    let bound = index.bind(source)?;
    let err = bound.parser_at(99).expect_err("out-of-range record must be rejected");
    assert!(matches!(err.kind(), ErrorKind::RecordOutOfRange { .. }));
    Ok(())
}

#[test]
fn bound_source_seeks_match_one_shot_parser_at() -> Result<(), Box<dyn StdError>> {
    // A `BoundSource` must find the exact same records `parser_at` would,
    // since the only thing `bind` changes is when the source is validated.
    let source = b"a,1\nb,2\nc,3\nd,4\n";
    let index = CsvIndex::build(source.as_slice(), IndexOptions::default())?;
    let bound = index.bind(source.as_slice())?;

    for record in 0..index.len() {
        let mut one_shot = index.parser_at(source.as_slice(), record)?;
        let mut bound_parser = bound.parser_at(record)?;
        let mut one_shot_line = one_shot.next_line()?.expect("one-shot record");
        let expected = one_shot_line.record()?;
        let mut bound_line = bound_parser.next_line()?.expect("bound record");
        let actual = bound_line.record()?;
        assert_eq!(expected.get(0), actual.get(0));
        assert_eq!(expected.get(1), actual.get(1));
        assert_eq!(expected.index(), actual.index());
        assert_eq!(expected.byte_range(), actual.byte_range());
    }
    Ok(())
}

#[test]
fn bound_reader_seeks_across_blocks_and_multiline_records() -> Result<(), Box<dyn StdError>> {
    let source = b"\"first\nfield\",second\n".repeat(132);
    let mut index = coseva::index::create(source.as_slice(), Cursor::new(Vec::new()), IndexOptions::default())?;
    let positions =
        [0, 62, 63, 64, 65, 130, 131, 127, 0].map(|record| (record, index.location(record).expect("record must be in the index")));
    let mut bound = index.bind_reader(Cursor::new(source.as_slice()))?;
    assert_eq!(
        bound.parser_at(132).unwrap_err().kind(),
        ErrorKind::RecordOutOfRange { record: 132 }
    );
    for (record, location) in positions {
        let parser = bound.parser_at(record)?;
        assert_eq!(parser.location(), location);
        let mut line = parser.next_line()?.expect("record present");
        let fields = line.record()?;
        assert_eq!(fields.index(), location.record);
        assert_eq!(fields.get(0), Some(b"first\nfield".as_slice()));
    }
    Ok(())
}

#[test]
fn bound_source_seeks_do_not_rehash_the_source() -> Result<(), Box<dyn StdError>> {
    // `parser_at` revalidates, and therefore rehashes, `source` on every call.
    // `bind` calls `AsRef::as_ref` once to hash and retain the slice; later
    // seeks borrow that retained slice for parsing without repeating
    // `AsRef::as_ref` or source identity rehashing.
    let source = b"a,b\nc,d\ne,f\ng,h\n";
    let index = CsvIndex::build(source.as_slice(), IndexOptions::default())?;
    let counting = CountingSource::new(source.as_slice());

    let bound = index.bind(&counting)?;
    assert_eq!(counting.calls.get(), 1, "bind must call AsRef::as_ref once to hash the source");

    for record in 0..index.len() {
        let mut parser = bound.parser_at(record)?;
        let mut line = parser.next_line()?.expect("indexed record");
        assert_eq!(line.record()?.index(), record as u64);
    }
    assert_eq!(
        counting.calls.get(),
        1,
        "repeated seeks through a BoundSource must not rehash the source"
    );
    Ok(())
}

#[test]
fn streaming_parsers_reject_a_source_of_the_wrong_length() -> Result<(), Box<dyn StdError>> {
    let index = CsvIndex::build(b"a,b\nc,d\n", IndexOptions::default())?;
    assert_eq!(
        index
            .parser_at_reader(io::Cursor::new(b"a,b\nc,d\ne,f\n".to_vec()), 0)
            .expect_err("a longer source must be rejected")
            .kind(),
        ErrorKind::SourceMismatch,
    );
    Ok(())
}

#[test]
fn index_is_bound_to_source_content() -> Result<(), Box<dyn StdError>> {
    let index = CsvIndex::build(b"a,b\n", IndexOptions::default())?;
    assert_eq!(
        index
            .validate_source(b"a,c\n")
            .expect_err("a different source must be rejected")
            .kind(),
        ErrorKind::SourceMismatch,
    );
    Ok(())
}

#[test]
fn csv_index_validate_reader_accepts_matching_source() -> Result<(), Box<dyn StdError>> {
    let source = b"x,y\n1,2\n";
    let index = CsvIndex::build(source, IndexOptions::default())?;
    index.validate_reader(source.as_slice())?;
    Ok(())
}

#[test]
fn csv_index_validate_reader_rejects_different_content() -> Result<(), Box<dyn StdError>> {
    let source = b"x,y\n1,2\n";
    let index = CsvIndex::build(source, IndexOptions::default())?;
    let error = index
        .validate_reader(b"x,y\n1,3\n".as_slice())
        .expect_err("different content should be rejected");
    assert_eq!(error.kind(), ErrorKind::SourceMismatch);
    Ok(())
}

#[test]
#[cfg_attr(
    miri,
    ignore = "filesystem integration runs natively and under cargo careful; in-memory reader and writer tests are the manual Miri targets"
)]
fn save_and_load_round_trip_reproduces_every_field() -> Result<(), Box<dyn StdError>> {
    // The success path: saving a real index and loading it back must
    // reproduce every field exactly.
    let source = b"a,1\nb,2\nc,3\n";
    let index = CsvIndex::build(source, IndexOptions::default())?;
    let directory = create_private_test_directory()?;
    let path = directory.join("roundtrip.idx");
    index.save(&path)?;
    let loaded = CsvIndex::load(&path)?;
    assert_eq!(loaded, index);
    fs::remove_file(path)?;
    fs::remove_dir(directory)?;
    Ok(())
}

#[test]
#[cfg_attr(
    miri,
    ignore = "filesystem integration runs natively and under cargo careful; in-memory reader and writer tests are the manual Miri targets"
)]
fn persisted_index_retains_parsing_limits() -> Result<(), Box<dyn StdError>> {
    let source = b"abc,d\n";
    let options = IndexOptions::default().limits(Limits::new(6, 3, 2));
    let index = CsvIndex::build(source, options)?;
    let directory = create_private_test_directory()?;
    let path = directory.join("limits.idx");
    index.save(&path)?;
    let loaded = CsvIndex::load(&path)?;
    assert_eq!(loaded.limits(), options.limits);
    let mut reader = loaded.parser_at(source, 0)?;
    let mut line = reader.next_line()?.expect("missing indexed row");
    let row = line.record()?;
    assert_eq!(row.get(0), Some(b"abc".as_slice()));
    fs::remove_file(path)?;
    fs::remove_dir(directory)?;
    Ok(())
}

#[test]
#[cfg_attr(
    miri,
    ignore = "filesystem integration runs natively and under cargo careful; in-memory reader and writer tests are the manual Miri targets"
)]
fn indexed_reader_enforces_persisted_limits() -> Result<(), Box<dyn StdError>> {
    let source = b"abc,d\n";
    let index = CsvIndex::build(source, IndexOptions::default())?;
    let directory = create_private_test_directory()?;
    let path = directory.join("limits.idx");
    index.save(&path)?;
    let mut bytes = fs::read(&path)?;
    // Patch max_field_bytes in place: 8 magic + 4 version + 8 source_len
    // + 16 hash + 25 format + 8 max_record_bytes = 69.
    bytes[69..77].copy_from_slice(&2_u64.to_le_bytes());
    reseal(&mut bytes);
    fs::write(&path, bytes)?;
    let loaded = CsvIndex::load(&path)?;
    let mut parser = loaded.parser_at(source, 0)?;
    let mut line = parser.next_line()?.expect("missing indexed row");
    let error = line.record().expect_err("persisted field limit should be enforced");
    assert_eq!(error.kind(), ErrorKind::FieldTooLarge { limit: 2 });
    fs::remove_file(path)?;
    fs::remove_dir(directory)?;
    Ok(())
}

/// A source of one record of 16 MiB + 1 bytes, one byte over the default
/// record limit, split into fields that each fit the default field limit.
#[cfg(target_pointer_width = "64")]
fn source_with_one_record_over_the_default_limit() -> Vec<u8> {
    let record_bytes = Limits::DEFAULT.max_record_bytes + 1;
    let mut source = Vec::with_capacity(record_bytes + 1);
    while source.len() < record_bytes {
        if !source.is_empty() {
            source.push(b',');
        }
        let field = (record_bytes - source.len()).min(Limits::DEFAULT.max_field_bytes - 1);
        source.resize(source.len() + field, b'x');
    }
    source.push(b'\n');
    source
}

#[cfg(target_pointer_width = "64")]
#[test]
#[cfg_attr(
    miri,
    ignore = "filesystem integration runs natively and under cargo careful; in-memory reader and writer tests are the manual Miri targets"
)]
fn an_index_cannot_raise_the_limits_of_the_parsers_it_creates() -> Result<(), Box<dyn StdError>> {
    let source = source_with_one_record_over_the_default_limit();
    let unlimited = IndexOptions::new()
        .format(FormatOptions::CSV)
        .limits(Limits::new(usize::MAX, usize::MAX, usize::MAX));
    let mut bytes = Vec::new();
    CsvIndex::build(&source, unlimited)?.save_to(&mut bytes)?;
    bytes[61..85].fill(0xFF);
    reseal(&mut bytes);
    let dir = create_private_test_directory()?;
    let index_path = dir.join("unlimited.idx");
    let source_path = dir.join("source.csv");
    fs::write(&index_path, &bytes)?;
    fs::write(&source_path, &source)?;

    let index = CsvIndex::load(&index_path)?;
    assert_eq!(index.limits(), Limits::DEFAULT);
    let mut reader = CsvIndexReader::open(&index_path)?;
    assert_eq!(reader.limits(), Limits::DEFAULT);
    let expected = ErrorKind::RecordTooLarge {
        limit: Limits::DEFAULT.max_record_bytes,
    };
    for mut parser in [index.parser_at_path(&source_path, 0)?, reader.parser_at_path(&source_path, 0)?] {
        let mut line = parser.next_line()?.expect("one record");
        let error = line.record().map(drop).expect_err("the record is over the limit");
        assert_eq!(error.kind(), expected);
    }
    Ok(())
}

#[test]
fn caller_options_cap_the_stored_limits_and_pin_the_format() -> Result<(), Box<dyn StdError>> {
    let large = Limits::new(
        Limits::DEFAULT.max_record_bytes * 2,
        Limits::DEFAULT.max_field_bytes * 2,
        Limits::DEFAULT.max_fields * 2,
    );
    let source = b"a\tb\nc\td\n";
    let mut bytes = Vec::new();
    CsvIndex::build(source, IndexOptions::new().format(FormatOptions::TSV).limits(large))?.save_to(&mut bytes)?;

    assert_eq!(CsvIndex::load_from(Cursor::new(&bytes))?.limits(), Limits::DEFAULT);
    let trusted = IndexOptions::new()
        .format(FormatOptions::TSV)
        .limits(Limits::new(usize::MAX, usize::MAX, usize::MAX));
    assert_eq!(CsvIndex::load_with_options(Cursor::new(&bytes), trusted)?.limits(), large);
    assert_eq!(CsvIndexReader::with_options(Cursor::new(&bytes), trusted)?.limits(), large);
    let mixed = IndexOptions::new().format(FormatOptions::TSV).limits(Limits::new(usize::MAX, 3, 1));
    let capped = Limits::new(large.max_record_bytes, 3, 1);
    let index = CsvIndex::load_with_options(Cursor::new(&bytes), mixed)?;
    assert_eq!(index.limits(), capped);
    let error = index
        .parser_at(source, 0)?
        .next_line()?
        .expect("one record")
        .record()
        .expect_err("the record has two fields");
    assert_eq!(error.kind(), ErrorKind::TooManyFields { limit: 1 });
    assert_eq!(CsvIndexReader::with_options(Cursor::new(&bytes), mixed)?.limits(), capped);

    let csv = IndexOptions::new().format(FormatOptions::CSV).limits(Limits::DEFAULT);
    for error in [
        CsvIndex::load_with_options(Cursor::new(&bytes), csv).expect_err("a TSV index is not a CSV index"),
        CsvIndexReader::with_options(Cursor::new(&bytes), csv).expect_err("a TSV index is not a CSV index"),
    ] {
        assert_eq!(error.kind(), ErrorKind::InvalidIndex);
        assert!(error.to_string().contains("format does not match"), "unexpected error: {error}");
    }
    Ok(())
}

#[test]
#[cfg_attr(
    miri,
    ignore = "filesystem integration runs natively and under cargo careful; in-memory reader and writer tests are the manual Miri targets"
)]
fn persisted_index_reconstructs_named_reader_preset() -> Result<(), Box<dyn StdError>> {
    let source = b"first,   \"second\"\nnext, value\n";
    let index = CsvIndex::build(
        source,
        IndexOptions::new().format(FormatOptions::PYTHON_CSV).limits(Limits::DEFAULT),
    )?;
    let directory = create_private_test_directory()?;
    let path = directory.join("format.idx");
    index.save(&path)?;

    let loaded = CsvIndex::load(&path)?;
    assert_eq!(loaded.format(), FormatOptions::PYTHON_CSV);
    let mut reader = loaded.parser_at(source, 0)?;
    let mut line = reader.next_line()?.expect("missing indexed record");
    let record = line.record()?;
    assert_eq!(record.iter().collect::<Vec<_>>(), [b"first".as_slice(), b"second".as_slice()],);

    fs::remove_file(path)?;
    fs::remove_dir(directory)?;
    Ok(())
}

#[test]
#[cfg_attr(
    miri,
    ignore = "filesystem integration runs natively and under cargo careful; in-memory reader and writer tests are the manual Miri targets"
)]
fn persisted_indexes_retain_new_dialect_semantics() -> Result<(), Box<dyn StdError>> {
    for (name, source, format, expected_records) in [
        ("rfc4180", b"alpha,beta\r\ngamma,delta\r\n".as_slice(), FormatOptions::RFC4180, 2),
        ("postgres", b",\"\"\nvalue,\n".as_slice(), FormatOptions::POSTGRES_COPY_CSV, 2),
        ("mysql", b"\\N\tline\\nbreak\nvalue\t\\\\N\n".as_slice(), FormatOptions::MYSQL, 2),
    ] {
        let index = CsvIndex::build(source, IndexOptions::new().format(format).limits(Limits::DEFAULT))?;
        assert_eq!(index.len(), expected_records);
        let directory = create_private_test_directory()?;
        let path = directory.join(format!("{name}.idx"));
        index.save(&path)?;
        let loaded = CsvIndex::load(&path)?;
        assert_eq!(loaded.format(), format);

        let mut reader = loaded.parser_at(source, 0)?;
        let mut line = reader.next_line()?.expect("missing indexed record");
        let record = line.record()?;
        if format == FormatOptions::POSTGRES_COPY_CSV || format == FormatOptions::MYSQL {
            assert_eq!(record.is_null(0), Some(true));
        }

        fs::remove_file(path)?;
        fs::remove_dir(directory)?;
    }
    Ok(())
}

#[test]
#[cfg_attr(
    miri,
    ignore = "filesystem integration runs natively and under cargo careful; in-memory reader and writer tests are the manual Miri targets"
)]
fn created_indexes_match_materialized_ones() -> Result<(), Box<dyn StdError>> {
    let source = b"a,1\n\"b\nb\",2\nc,3\n";
    let expected = CsvIndex::build(source, IndexOptions::default())?;

    let mut written = io::Cursor::new(Vec::new());
    let mut reader = coseva::index::create(source.as_slice(), &mut written, IndexOptions::default())?;
    assert_eq!(reader.len(), 3);
    assert!(!reader.is_empty());
    assert_eq!(reader.source_len(), source.len() as u64);
    assert_eq!(reader.format(), expected.format());
    assert_eq!(reader.limits(), expected.limits());
    for record in 0..3 {
        assert_eq!(reader.record_offset(record)?, expected.record_offset(record));
        assert_eq!(reader.record_line(record)?, expected.record_line(record));
    }
    assert_eq!(reader.record_offset(3)?, None);
    assert_eq!(
        reader.location(3).expect_err("record 3 does not exist").kind(),
        ErrorKind::RecordOutOfRange { record: 3 },
    );
    reader.verify()?;
    reader.validate_reader(source.as_slice())?;

    // A constant-memory build produces exactly the format a full build saves.
    let directory = create_private_test_directory()?;
    let saved = directory.join("saved.idx");
    expected.save(&saved)?;
    assert_eq!(fs::read(&saved)?, written.into_inner());

    fs::remove_file(saved)?;
    fs::remove_dir(directory)?;
    Ok(())
}

/// Build index with format, save, load, verify format is preserved,
/// then check the record count matches [`CsvIndex::build`].
macro_rules! format_round_trip_test {
    ($name:ident, $source:expr, $format:expr) => {
        #[test]
        #[cfg_attr(
            miri,
            ignore = "filesystem integration runs natively and under cargo careful; in-memory index generation retains format round trips"
        )]
        fn $name() -> Result<(), Box<dyn StdError>> {
            let source: &[u8] = $source;
            let format: FormatOptions = $format;
            let dir = create_private_test_directory()?;
            let (original, loaded) = save_and_load(source, format, &dir, stringify!($name))?;
            assert_eq!(original.len(), loaded.len(), "record count must survive round-trip");
            assert_eq!(original.format(), loaded.format(), "format must survive round-trip");
            assert_eq!(original.limits(), loaded.limits(), "limits must survive round-trip");
            fs::remove_dir(&dir)?;
            Ok(())
        }
    };
}

format_round_trip_test!(
    format_backslash_escape_round_trips,
    b"hello\\,world\nnext,row\n",
    FormatOptions::BACKSLASH_CSV
);

format_round_trip_test!(
    format_custom_byte_record_ending_round_trips,
    b"a,1|b,2|c,3|",
    FormatOptions::new().delimiter(b',').record_ending(RecordEnding::Byte(b'|'))
);

format_round_trip_test!(
    format_skip_blank_records_round_trips,
    b"a,1\n\nb,2\n",
    FormatOptions::new().blank_records(BlankRecords::Skip)
);

format_round_trip_test!(
    format_read_bom_preserve_round_trips,
    b"a,b\n1,2\n",
    FormatOptions::new().read_bom(ReadBom::Preserve)
);

format_round_trip_test!(
    format_read_bom_reject_round_trips,
    b"a,b\n1,2\n",
    FormatOptions::new().read_bom(ReadBom::Reject)
);

format_round_trip_test!(
    format_write_bom_emit_round_trips,
    b"a,b\n1,2\n",
    FormatOptions::new().write_bom(WriteBom::Emit)
);

format_round_trip_test!(
    format_syntax_compatible_round_trips,
    b"a,b\n1,2\n",
    FormatOptions::new().syntax(Syntax::Compatible(Recovery::PERMISSIVE))
);

format_round_trip_test!(
    format_nulls_postgres_round_trips,
    b"a,b\n1,2\n",
    FormatOptions::new().nulls(Nulls::PostgresCsv)
);

format_round_trip_test!(
    format_nulls_mysql_round_trips,
    b"a,b\n1,2\n",
    FormatOptions::new().nulls(Nulls::Mysql)
);

format_round_trip_test!(
    format_quoting_always_round_trips,
    b"a,b\n1,2\n",
    FormatOptions::new().quoting(Quoting::Always)
);

format_round_trip_test!(
    format_quoting_never_round_trips,
    b"a\\,b,c\n",
    FormatOptions::new().escape(Escape::Unquoted(b'\\')).quoting(Quoting::Never)
);

format_round_trip_test!(
    format_quoting_non_numeric_round_trips,
    b"a,b\n1,2\n",
    FormatOptions::new().quoting(Quoting::NonNumeric)
);

format_round_trip_test!(
    format_quoting_raw_round_trips,
    b"a,b\n1,2\n",
    FormatOptions::new().quoting(Quoting::Raw)
);

format_round_trip_test!(
    format_comment_byte_round_trips,
    b"# ignored\na,b\n1,2\n",
    FormatOptions::COMMENTED_CSV
);

format_round_trip_test!(
    format_mysql_escape_round_trips,
    b"a\\,b,c\n",
    FormatOptions::new().escape(Escape::Mysql).quoting(Quoting::Never)
);

format_round_trip_test!(
    format_unquoted_escape_round_trips,
    b"a\\,b,c\n",
    FormatOptions::new().escape(Escape::Unquoted(b'\\')).quoting(Quoting::Never)
);

format_round_trip_test!(
    format_crlf_record_ending_round_trips,
    b"a,b\r\n1,2\r\n",
    FormatOptions::new().record_ending(RecordEnding::CrLf)
);

format_round_trip_test!(
    format_trim_whitespace_round_trips,
    b"  a  ,  b  \n1,2\n",
    FormatOptions::new().trim(Whitespace::ALL)
);

#[test]
#[cfg_attr(
    miri,
    ignore = "filesystem integration runs natively and under cargo careful; in-memory reader and writer tests are the manual Miri targets"
)]
fn golden_v11_index_loads_expected_records() -> Result<(), Box<dyn StdError>> {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/index/golden-v11.idx");
    let loaded = CsvIndex::load(path)?;
    assert_eq!(loaded.len(), 3);
    assert_eq!(loaded.record_offset(0), Some(0));
    assert_eq!(loaded.record_offset(1), Some(8));
    assert_eq!(loaded.record_offset(2), Some(15));
    assert_eq!(loaded.record_line(0), Some(1));
    assert_eq!(loaded.record_line(1), Some(2));
    assert_eq!(loaded.record_line(2), Some(3));
    loaded.validate_source(GOLDEN_SOURCE)?;
    let mut parser = loaded.parser_at(GOLDEN_SOURCE, 1)?;
    let mut line = parser.next_line()?.expect("missing indexed row");
    assert_eq!(line.record()?.get(0), Some(b"beta".as_slice()));

    let mut reader = CsvIndexReader::new(Cursor::new(GOLDEN_V11_INDEX))?;
    reader.verify()?;
    assert_eq!(reader.record_line(2)?, Some(3));
    let mut parser = reader.parser_at_reader(Cursor::new(GOLDEN_SOURCE), 1)?;
    let mut line = parser.next_line()?.expect("missing indexed row");
    assert_eq!(line.record()?.get(0), Some(b"beta".as_slice()));
    Ok(())
}

/// The three records start at bytes 0, 8 and 15, on lines 1 to 3, so they
/// fill one block: record zero whole, a widths byte of zero (one-byte offset
/// deltas, every line its ordinal's), the two later offsets less record
/// zero's, 8 and 15, and a directory naming the block at 0.
#[test]
fn golden_v11_index_bytes_match_current_encoder() -> Result<(), Box<dyn StdError>> {
    let generated = index_bytes_in_memory(GOLDEN_SOURCE)?;
    assert_eq!(generated, GOLDEN_V11_INDEX);

    let header = &GOLDEN_V11_INDEX[..FIXED_HEADER_BYTES];
    let mut entries = Vec::new();
    entries.extend_from_slice(&0_u64.to_le_bytes());
    entries.extend_from_slice(&1_u64.to_le_bytes());
    entries.extend_from_slice(&[0x00, 8, 15]);
    entries.extend_from_slice(&0_u64.to_le_bytes());
    let mut expected = header.to_vec();
    expected.extend_from_slice(&entries);
    expected.extend_from_slice(&current_trailer(header, &entries));
    assert_eq!(generated, expected);
    Ok(())
}

/// A record offset past `u32::MAX` loads, and reading its location succeeds
/// only where `usize` can hold it.
#[test]
fn an_index_offset_past_u32_max_is_read_only_where_usize_holds_it() -> Result<(), Box<dyn StdError>> {
    let offset = u64::from(u32::MAX) + 1;
    let mut bytes = index_bytes_in_memory(b"a\n")?;
    bytes[12..20].copy_from_slice(&(offset + 1).to_le_bytes());
    bytes[ENTRY_OFFSET..ENTRY_OFFSET + 8].copy_from_slice(&offset.to_le_bytes());
    reseal(&mut bytes);
    let mut reader = CsvIndexReader::new(Cursor::new(bytes))?;
    reader.verify()?;
    let location = reader.location(0);
    if usize::try_from(offset).is_ok() {
        assert_eq!(u64::try_from(location?.byte)?, offset);
    } else {
        let error = location.expect_err("a record offset above usize::MAX must be rejected");
        assert_eq!(error.kind(), ErrorKind::InvalidIndex);
        assert!(
            error
                .to_string()
                .contains("record offset does not fit this platform's address width"),
            "{error}"
        );
    }
    Ok(())
}

#[test]
#[cfg_attr(
    miri,
    ignore = "filesystem integration runs natively and under cargo careful; in-memory reader and writer tests are the manual Miri targets"
)]
fn persisted_index_detects_corruption() -> Result<(), Box<dyn StdError>> {
    let source = b"a,b\nc,d\n";
    let index = CsvIndex::build(source, IndexOptions::default())?;
    let directory = create_private_test_directory()?;
    let path = directory.join("index.bin");
    index.save(&path)?;
    let loaded = CsvIndex::load(&path)?;
    loaded.validate_source(source)?;
    assert_eq!(loaded.record_offset(1), Some(4));

    let mut bytes = fs::read(&path)?;
    bytes[10] ^= 0x55;
    fs::write(&path, bytes)?;
    assert_eq!(
        CsvIndex::load(&path).expect_err("a truncated index must be rejected").kind(),
        ErrorKind::InvalidIndex,
    );
    fs::remove_file(path)?;
    fs::remove_dir(directory)?;
    Ok(())
}

#[test]
#[cfg_attr(
    miri,
    ignore = "filesystem integration runs natively and under cargo careful; in-memory reader and writer tests are the manual Miri targets"
)]
fn load_rejects_file_shorter_than_header() -> Result<(), Box<dyn StdError>> {
    // Fewer than FIXED_HEADER_BYTES (93) bytes, so reading the header fails.
    let dir = create_private_test_directory()?;
    let path = dir.join("short.idx");
    fs::write(&path, b"BCSVIDX2")?; // 8 bytes — far too short
    let error = CsvIndex::load(&path).expect_err("truncated file must fail");
    assert_eq!(error.kind(), ErrorKind::InvalidIndex);
    fs::remove_file(&path)?;
    fs::remove_dir(&dir)?;
    Ok(())
}

#[test]
#[cfg_attr(
    miri,
    ignore = "filesystem integration runs natively and under cargo careful; in-memory reader and writer tests are the manual Miri targets"
)]
fn load_rejects_file_with_wrong_declared_size() -> Result<(), Box<dyn StdError>> {
    // Build a valid 2-record index (133 bytes), then truncate it to 100 bytes.
    // The header still says count=2 → expected_len=133 ≠ file_len=100.
    let source = b"a,b\nc,d\n";
    let dir = create_private_test_directory()?;
    let path = dir.join("trunc.idx");
    CsvIndex::build(source, IndexOptions::default())?.save(&path)?;
    let mut bytes = fs::read(&path)?;
    bytes.truncate(100);
    fs::write(&path, &bytes)?;
    let error = CsvIndex::load(&path).expect_err("wrong length must fail");
    assert_eq!(error.kind(), ErrorKind::InvalidIndex);
    fs::remove_file(&path)?;
    fs::remove_dir(&dir)?;
    Ok(())
}

#[test]
#[cfg_attr(
    miri,
    ignore = "filesystem integration runs natively and under cargo careful; in-memory reader and writer tests are the manual Miri targets"
)]
fn load_rejects_file_with_corrupt_checksum() -> Result<(), Box<dyn StdError>> {
    // Valid header + valid entries + corrupted last byte of checksum.
    let source = b"a,b\nc,d\n";
    let dir = create_private_test_directory()?;
    let path = dir.join("badck.idx");
    CsvIndex::build(source, IndexOptions::default())?.save(&path)?;
    let mut bytes = fs::read(&path)?;
    let last = bytes.len() - 1;
    bytes[last] ^= 0xFF;
    fs::write(&path, &bytes)?;
    let error = CsvIndex::load(&path).expect_err("bad checksum must fail");
    assert_eq!(error.kind(), ErrorKind::InvalidIndex);
    fs::remove_file(&path)?;
    fs::remove_dir(&dir)?;
    Ok(())
}

/// Record one's offset is record zero's plus the one-byte delta that follows
/// the block header. A zero delta repeats record zero's offset, and a delta
/// of 255 lands past the end of the 8-byte source.
#[test]
#[cfg_attr(
    miri,
    ignore = "filesystem integration runs natively and under cargo careful; in-memory reader and writer tests are the manual Miri targets"
)]
fn load_rejects_entry_offsets_that_do_not_increase_or_exceed_the_source() -> Result<(), Box<dyn StdError>> {
    // Two records: offsets [0, 4] in an 8-byte source.
    let source = b"a,b\nc,d\n";
    let dir = create_private_test_directory()?;
    let path = dir.join("offsets.idx");
    CsvIndex::build(source, IndexOptions::default())?.save(&path)?;
    let valid = fs::read(&path)?;
    assert_eq!(valid[ENTRY_OFFSET + 17], 4);
    for (delta, message) in [
        (0, "record offsets are not strictly increasing"),
        (0xFF, "record offset exceeds source"),
    ] {
        let mut bytes = valid.clone();
        bytes[ENTRY_OFFSET + 17] = delta;
        fs::write(&path, &bytes)?;
        // load() checks each entry as it reads it, before the checksums.
        let error = CsvIndex::load(&path).expect_err("a bad record offset must be rejected");
        assert_eq!(error.kind(), ErrorKind::InvalidIndex);
        assert!(error.to_string().contains(message), "{error}");
    }
    fs::remove_file(&path)?;
    fs::remove_dir(&dir)?;
    Ok(())
}

/// Overwrite the declared record count of a persisted index and refresh its
/// trailing checksum accordingly, without touching the location table bytes.
/// This produces headers whose declared count disagrees with the real payload,
/// which is how the count-driven overflow and length checks in `load` are
/// reached without ever writing a location table that large.
fn tamper_declared_count(mut bytes: Vec<u8>, new_count: u64) -> Vec<u8> {
    bytes[COUNT_OFFSET..FIXED_HEADER_BYTES].copy_from_slice(&new_count.to_le_bytes());
    reseal(&mut bytes);
    bytes
}

#[test]
#[cfg_attr(
    miri,
    ignore = "filesystem integration runs natively and under cargo careful; in-memory reader and writer tests are the manual Miri targets"
)]
fn load_rejects_a_file_shorter_than_the_header_and_checksum() -> Result<(), Box<dyn StdError>> {
    // Any file too small to hold even the fixed header plus checksum must be
    // rejected before decoding attempts to read past its end.
    let dir = create_private_test_directory()?;
    let path = dir.join("tiny.idx");
    fs::write(&path, [0; 4])?;
    let error = CsvIndex::load(&path).expect_err("a truncated file must be rejected");
    assert_eq!(error.kind(), ErrorKind::InvalidIndex);
    fs::remove_file(&path)?;
    fs::remove_dir(&dir)?;
    Ok(())
}

#[test]
#[cfg_attr(
    miri,
    ignore = "filesystem integration runs natively and under cargo careful; in-memory reader and writer tests are the manual Miri targets"
)]
fn load_rejects_a_corrupted_payload_byte() -> Result<(), Box<dyn StdError>> {
    let dir = create_private_test_directory()?;
    let path = dir.join("payload.idx");
    CsvIndex::build(b"a,b\nc,d\n", IndexOptions::default())?.save(&path)?;
    let mut bytes = fs::read(&path)?;
    // Flip one payload byte inside the recorded source hash, which spans
    // bytes 20..36 (8 magic + 4 version + 8 source_len). Every field the
    // header decoder validates stays intact and the entry table is untouched,
    // so nothing but the trailing checksum can notice the damage.
    bytes[24] ^= 0xFF;
    fs::write(&path, &bytes)?;
    let error = CsvIndex::load(&path).expect_err("a corrupted payload must be rejected");
    assert_eq!(error.kind(), ErrorKind::InvalidIndex);
    fs::remove_file(&path)?;
    fs::remove_dir(&dir)?;
    Ok(())
}

#[test]
#[cfg_attr(
    miri,
    ignore = "filesystem integration runs natively and under cargo careful; in-memory reader and writer tests are the manual Miri targets"
)]
fn load_rejects_a_declared_count_that_overflows_the_location_table_size() -> Result<(), Box<dyn StdError>> {
    let dir = create_private_test_directory()?;
    let path = dir.join("count_overflow.idx");
    CsvIndex::build(b"a,b\n", IndexOptions::default())?.save(&path)?;
    let bytes = fs::read(&path)?;
    // A declared count this large cannot possibly have a matching location
    // table: multiplying it by the widest 16-byte entry already overflows
    // `u64`, so `load` must reject it before ever trying to size or fill a
    // location table.
    fs::write(&path, tamper_declared_count(bytes, 1u64 << 62))?;
    let error = CsvIndex::load(&path).expect_err("an overflowing declared count must be rejected");
    assert_eq!(error.kind(), ErrorKind::InvalidIndex);
    fs::remove_file(&path)?;
    fs::remove_dir(&dir)?;
    Ok(())
}

#[test]
#[cfg_attr(
    miri,
    ignore = "filesystem integration runs natively and under cargo careful; in-memory reader and writer tests are the manual Miri targets"
)]
fn load_rejects_a_location_table_whose_length_does_not_match_the_declared_count() -> Result<(), Box<dyn StdError>> {
    let dir = create_private_test_directory()?;
    let path = dir.join("count_mismatch.idx");
    CsvIndex::build(b"a,b\n", IndexOptions::default())?.save(&path)?;
    let bytes = fs::read(&path)?;
    // The declared count disagrees with the number of entries actually
    // present, without overflowing the size computation itself.
    fs::write(&path, tamper_declared_count(bytes, 2))?;
    let error = CsvIndex::load(&path).expect_err("a mismatched location table length must be rejected");
    assert_eq!(error.kind(), ErrorKind::InvalidIndex);
    fs::remove_file(&path)?;
    fs::remove_dir(&dir)?;
    Ok(())
}

/// Load an index with a short stored prefix and a virtual zero-filled tail.
fn load_sparse_index_declaring(count: u64) -> Result<coseva::Error, Box<dyn StdError>> {
    struct SparseIndex {
        prefix: Cursor<Vec<u8>>,
        len: u64,
    }

    impl Read for SparseIndex {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            let position = self.prefix.position();
            let take = usize::try_from(self.len.saturating_sub(position).min(buf.len() as u64)).map_err(io::Error::other)?;
            let copied = self.prefix.read(&mut buf[..take])?;
            buf[copied..take].fill(0);
            self.prefix.set_position(position + take as u64);
            Ok(take)
        }
    }

    impl Seek for SparseIndex {
        fn seek(&mut self, pos: io::SeekFrom) -> io::Result<u64> {
            let position = match pos {
                io::SeekFrom::Start(position) => Some(position),
                io::SeekFrom::Current(delta) => self.prefix.position().checked_add_signed(delta),
                io::SeekFrom::End(delta) => self.len.checked_add_signed(delta),
            }
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "invalid sparse index position"))?;
            self.prefix.set_position(position);
            Ok(position)
        }
    }

    let blocks = count.div_ceil(64);
    let sparse_len = FIXED_HEADER_BYTES as u64 + 17 * blocks + (count - blocks) + 8 * blocks + TRAILER_BYTES as u64;
    let mut bytes = Vec::new();
    CsvIndex::build(b"a,b\n", IndexOptions::default())?.save_to(&mut bytes)?;
    let sparse = SparseIndex {
        prefix: Cursor::new(tamper_declared_count(bytes, count)),
        len: sparse_len,
    };
    CsvIndex::load_from(sparse)
        .err()
        .ok_or_else(|| "a sparse index must be rejected".into())
}

/// The loader rejects invalid entries before allocating for the virtual length.
#[cfg(target_pointer_width = "64")]
#[test]
fn load_rejects_a_sparse_index_without_a_count_proportional_allocation() -> Result<(), Box<dyn StdError>> {
    let error = load_sparse_index_declaring(1u64 << 38)?;
    assert_eq!(error.kind(), ErrorKind::InvalidIndex);
    assert!(
        error.to_string().contains("record offsets are not strictly increasing"),
        "unexpected error: {error}"
    );
    Ok(())
}

/// On a 32-bit target, a declared count that the file length accepts but that
/// does not fit `usize` is rejected before any table is sized from it.
#[cfg(not(target_pointer_width = "64"))]
#[test]
fn load_rejects_a_declared_count_that_does_not_fit_usize() -> Result<(), Box<dyn StdError>> {
    let error = load_sparse_index_declaring(u64::from(u32::MAX) + 1)?;
    assert_eq!(error.kind(), ErrorKind::InvalidIndex);
    assert!(
        error.to_string().contains("record count does not fit usize"),
        "unexpected error: {error}"
    );
    Ok(())
}

/// Overwrite the declared record count in a persisted index's header with a
/// value chosen so that the widest blocks it could need -- a 17-byte header
/// per 64 records and up to 16 bytes for every other record -- overflow
/// `u64::MAX`. This reaches the "index length overflows u64" checks in both
/// `CsvIndex::load` and `CsvIndexReader::open` without ever needing a
/// genuinely huge file: the overflow is caught from the header alone, before
/// any comparison against the file's actual length.
fn write_index_with_overflowing_declared_count(source: &[u8], path: &std::path::Path) -> Result<(), Box<dyn StdError>> {
    let index = CsvIndex::build(source, IndexOptions::default())?;
    index.save(path)?;
    let mut bytes = fs::read(path)?;
    // The count spans 2^54 blocks; 16 bytes for each of its other records
    // stay below `u64::MAX`, but their 17-byte headers on top wrap past it.
    let huge_count = (1u64 << 60) - 6;
    bytes[COUNT_OFFSET..FIXED_HEADER_BYTES].copy_from_slice(&huge_count.to_le_bytes());
    fs::write(path, &bytes)?;
    Ok(())
}

#[test]
#[cfg_attr(
    miri,
    ignore = "filesystem integration runs natively and under cargo careful; in-memory reader and writer tests are the manual Miri targets"
)]
fn load_rejects_a_header_whose_declared_count_overflows_the_expected_length() -> Result<(), Box<dyn StdError>> {
    let dir = create_private_test_directory()?;
    let path = dir.join("overflow.idx");
    write_index_with_overflowing_declared_count(b"a,b\n", &path)?;
    let error = CsvIndex::load(&path).expect_err("an overflowing declared count must be rejected");
    assert_eq!(error.kind(), ErrorKind::InvalidIndex);
    assert!(
        error.to_string().contains("index length overflows u64"),
        "unexpected error: {error}"
    );
    fs::remove_dir_all(&dir)?;
    Ok(())
}

#[test]
#[cfg_attr(
    miri,
    ignore = "filesystem integration runs natively and under cargo careful; in-memory reader and writer tests are the manual Miri targets"
)]
fn csv_index_reader_open_rejects_a_header_whose_declared_count_overflows_the_expected_length() -> Result<(), Box<dyn StdError>> {
    let dir = create_private_test_directory()?;
    let path = dir.join("overflow.idx");
    write_index_with_overflowing_declared_count(b"a,b\n", &path)?;
    let error = CsvIndexReader::open(&path).expect_err("an overflowing declared count must be rejected");
    assert_eq!(error.kind(), ErrorKind::InvalidIndex);
    assert!(
        error.to_string().contains("index length overflows u64"),
        "unexpected error: {error}"
    );
    fs::remove_dir_all(&dir)?;
    Ok(())
}

#[test]
fn csv_index_reader_new_rejects_truncated_header() {
    let too_short = vec![0u8; 10];
    let error = CsvIndexReader::new(Cursor::new(too_short)).expect_err("truncated header must fail");
    assert_eq!(error.kind(), ErrorKind::InvalidIndex);
}

#[test]
#[cfg_attr(
    miri,
    ignore = "filesystem integration runs natively and under cargo careful; in-memory reader and writer tests are the manual Miri targets"
)]
fn csv_index_reader_new_rejects_bad_magic() -> Result<(), Box<dyn StdError>> {
    let source = b"a,b\n";
    let dir = create_private_test_directory()?;
    let (path, _) = build_and_open_reader(source, FormatOptions::CSV, &dir, "bad_magic")?;
    let mut bytes = fs::read(&path)?;
    // Overwrite magic bytes
    bytes[..8].copy_from_slice(b"WRONGMAG");
    let error = CsvIndexReader::new(Cursor::new(bytes)).expect_err("bad magic must fail");
    assert_eq!(error.kind(), ErrorKind::InvalidIndex);
    fs::remove_file(&path)?;
    fs::remove_dir(&dir)?;
    Ok(())
}

#[test]
#[cfg_attr(
    miri,
    ignore = "filesystem integration runs natively and under cargo careful; in-memory reader and writer tests are the manual Miri targets"
)]
fn csv_index_reader_new_rejects_wrong_version() -> Result<(), Box<dyn StdError>> {
    let source = b"a,b\n";
    let dir = create_private_test_directory()?;
    let (path, _) = build_and_open_reader(source, FormatOptions::CSV, &dir, "bad_ver")?;
    let mut bytes = fs::read(&path)?;
    // Overwrite version (bytes 8..12)
    bytes[8..12].copy_from_slice(&99u32.to_le_bytes());
    let error = CsvIndexReader::new(Cursor::new(bytes)).expect_err("wrong version must fail");
    assert_eq!(error.kind(), ErrorKind::InvalidIndex);
    fs::remove_file(&path)?;
    fs::remove_dir(&dir)?;
    Ok(())
}

#[test]
#[cfg_attr(
    miri,
    ignore = "filesystem integration runs natively and under cargo careful; in-memory reader and writer tests are the manual Miri targets"
)]
fn csv_index_reader_new_rejects_wrong_table_length() -> Result<(), Box<dyn StdError>> {
    let source = b"a,b\n1,2\n";
    let dir = create_private_test_directory()?;
    let (path, _) = build_and_open_reader(source, FormatOptions::CSV, &dir, "bad_len")?;
    let mut bytes = fs::read(&path)?;
    // Append an extra byte so the total length no longer matches the header
    bytes.push(0xFF);
    let error = CsvIndexReader::new(Cursor::new(bytes)).expect_err("wrong length must fail");
    assert_eq!(error.kind(), ErrorKind::InvalidIndex);
    fs::remove_file(&path)?;
    fs::remove_dir(&dir)?;
    Ok(())
}

#[test]
#[cfg_attr(
    miri,
    ignore = "filesystem integration runs natively and under cargo careful; in-memory reader and writer tests are the manual Miri targets"
)]
fn index_reader_rejects_entry_with_offset_exceeding_source() -> Result<(), Box<dyn StdError>> {
    let source = b"a,b\n"; // 4 bytes
    let dir = create_private_test_directory()?;
    let (path, _) = build_and_open_reader(source, FormatOptions::CSV, &dir, "oor_offset")?;
    let mut bytes = fs::read(&path)?;
    // Set record zero's offset, the first block's base at
    // ENTRY_OFFSET..ENTRY_OFFSET+8, to 100, which exceeds source_len=4.
    // CsvIndexReader::new passes without validating entries; the check fires
    // lazily when entry(0) is called.
    bytes[ENTRY_OFFSET..ENTRY_OFFSET + 8].copy_from_slice(&100u64.to_le_bytes());
    let mut reader = CsvIndexReader::new(Cursor::new(bytes)).expect("header is still valid");
    let error = reader.record_offset(0).expect_err("offset exceeding source must be rejected");
    assert_eq!(error.kind(), ErrorKind::InvalidIndex);
    fs::remove_file(&path)?;
    fs::remove_dir(&dir)?;
    Ok(())
}

#[test]
#[cfg_attr(
    miri,
    ignore = "filesystem integration runs natively and under cargo careful; in-memory reader and writer tests are the manual Miri targets"
)]
fn index_reader_rejects_entry_with_zero_line_number() -> Result<(), Box<dyn StdError>> {
    let source = b"a,b\n"; // 4 bytes, 1 record
    let dir = create_private_test_directory()?;
    let (path, _) = build_and_open_reader(source, FormatOptions::CSV, &dir, "zero_line")?;
    let mut bytes = fs::read(&path)?;
    // Set record zero's line, the first block's base at
    // ENTRY_OFFSET+8..ENTRY_OFFSET+16, to 0. Lines are 1-based; 0 is invalid.
    bytes[ENTRY_OFFSET + 8..ENTRY_OFFSET + 16].copy_from_slice(&0u64.to_le_bytes());
    let mut reader = CsvIndexReader::new(Cursor::new(bytes)).expect("header is still valid");
    let error = reader.record_offset(0).expect_err("zero line number must be rejected");
    assert_eq!(error.kind(), ErrorKind::InvalidIndex);
    fs::remove_file(&path)?;
    fs::remove_dir(&dir)?;
    Ok(())
}

#[test]
#[cfg_attr(
    miri,
    ignore = "filesystem integration runs natively and under cargo careful; in-memory reader and writer tests are the manual Miri targets"
)]
fn csv_index_reader_verify_rejects_corrupted_checksum() -> Result<(), Box<dyn StdError>> {
    let source = b"alpha,1\nbeta,2\n";
    let dir = create_private_test_directory()?;
    let (path, _) = build_and_open_reader(source, FormatOptions::CSV, &dir, "verify_corrupt")?;
    // Flip the last byte of the file (part of the checksum)
    let mut bytes = fs::read(&path)?;
    let last = bytes.len() - 1;
    bytes[last] ^= 0xFF;
    fs::write(&path, &bytes)?;
    let mut reader = CsvIndexReader::open(&path)?;
    let error = reader.verify().expect_err("corrupt checksum must fail");
    assert_eq!(error.kind(), ErrorKind::InvalidIndex);
    fs::remove_file(&path)?;
    fs::remove_dir(&dir)?;
    Ok(())
}

#[test]
#[cfg_attr(
    miri,
    ignore = "filesystem integration runs natively and under cargo careful; in-memory reader and writer tests are the manual Miri targets"
)]
fn lazy_index_readers_reject_corrupted_indexes() -> Result<(), Box<dyn StdError>> {
    let directory = create_private_test_directory()?;
    let source_path = directory.join("corrupt.csv");
    let index_path = directory.join("corrupt.idx");
    fs::write(&source_path, b"a,b\nc,d\n")?;
    drop(coseva::index::create_path(&source_path, &index_path, IndexOptions::default())?);

    // Truncation is caught when the header is read.
    let mut bytes = fs::read(&index_path)?;
    let good = bytes.clone();
    bytes.truncate(bytes.len() - 1);
    fs::write(&index_path, &bytes)?;
    assert_eq!(
        CsvIndexReader::open(&index_path)
            .expect_err("a truncated index must be rejected")
            .kind(),
        ErrorKind::InvalidIndex,
    );

    // A flipped position bit survives opening but not verification.
    let mut bytes = good;
    let entry = bytes.len() - TRAILER_BYTES - 16;
    bytes[entry] ^= 0x55;
    fs::write(&index_path, &bytes)?;
    let mut reader = CsvIndexReader::open(&index_path)?;
    assert_eq!(
        reader.verify().expect_err("a corrupted index must be rejected").kind(),
        ErrorKind::InvalidIndex,
    );

    fs::remove_file(source_path)?;
    fs::remove_file(index_path)?;
    fs::remove_dir(directory)?;
    Ok(())
}

#[test]
#[cfg_attr(
    miri,
    ignore = "filesystem integration runs natively and under cargo careful; in-memory reader and writer tests are the manual Miri targets"
)]
fn entries_and_header_checksums_each_report_their_own_damage() -> Result<(), Box<dyn StdError>> {
    let source = b"alpha,1\nbeta,2\ngamma,3\n";
    let dir = create_private_test_directory()?;

    // Corrupting a byte inside the stored positions is reported through the
    // entries checksum, without disturbing the header checksum. Moving record
    // zero, and so its whole block, from byte 0 to byte 1 keeps every
    // position in order and inside the source, so only the checksum can
    // tell.
    let mut entry_bytes = valid_index_bytes(source)?;
    entry_bytes[FIXED_HEADER_BYTES] ^= 0x01;
    let entry_path = dir.join("entry_corrupt.idx");
    fs::write(&entry_path, &entry_bytes)?;
    let mut reader = CsvIndexReader::open(&entry_path)?;
    let error = reader.verify().expect_err("a corrupted entry must fail verification");
    assert_eq!(error.kind(), ErrorKind::InvalidIndex);
    assert!(error.to_string().contains("entries checksum"), "unexpected error: {error}");

    // Corrupting a byte inside the header (here, the recorded source
    // length, which still exceeds every stored offset) is instead reported
    // through the header checksum.
    let mut header_bytes = valid_index_bytes(source)?;
    header_bytes[12] ^= 0x55;
    let header_path = dir.join("header_corrupt.idx");
    fs::write(&header_path, &header_bytes)?;
    let mut reader = CsvIndexReader::open(&header_path)?;
    let error = reader.verify().expect_err("a corrupted header must fail verification");
    assert_eq!(error.kind(), ErrorKind::InvalidIndex);
    assert!(error.to_string().contains("header checksum"), "unexpected error: {error}");

    fs::remove_file(&entry_path)?;
    fs::remove_file(&header_path)?;
    fs::remove_dir(&dir)?;
    Ok(())
}

#[test]
fn trailer_binds_the_entries_checksum_to_the_header_checksum() -> Result<(), Box<dyn StdError>> {
    let source = b"alpha,1\nbeta,2\n";
    let bytes = valid_index_bytes(source)?;
    let entries_checksum_at = bytes.len() - TRAILER_BYTES;
    let header_checksum_at = bytes.len() - CHECKSUM_BYTES;

    let header_checksum = xxh3_128(&bytes[..FIXED_HEADER_BYTES]).to_le_bytes();
    let entries_digest = xxh3_128(&bytes[ENTRY_OFFSET..entries_checksum_at]).to_le_bytes();
    let entries_checksum = xxh3_128(&[header_checksum, entries_digest].concat());

    assert_eq!(&bytes[entries_checksum_at..header_checksum_at], entries_checksum.to_le_bytes(),);
    assert_eq!(&bytes[header_checksum_at..], header_checksum);
    Ok(())
}

/// The header and header checksum of `first` spliced onto the entries and
/// entries checksum of `second`, two indexes with the same number of records.
/// Each checksum still matches what it covered when it was written, so only
/// checksums bound together can reject the result.
fn splice(first: &[u8], second: &[u8]) -> Vec<u8> {
    let mut spliced = first[..FIXED_HEADER_BYTES].to_vec();
    spliced.extend_from_slice(&second[ENTRY_OFFSET..second.len() - CHECKSUM_BYTES]);
    spliced.extend_from_slice(&first[first.len() - CHECKSUM_BYTES..]);
    assert_eq!(spliced.len(), second.len());
    spliced
}

#[test]
fn an_index_spliced_from_two_others_is_rejected() -> Result<(), Box<dyn StdError>> {
    let spliced = splice(&valid_index_bytes(b"a,b\nc,d\n")?, &valid_index_bytes(b"x\ny\n")?);
    for error in [
        CsvIndex::load_from(Cursor::new(&spliced)).expect_err("a spliced index must not load"),
        CsvIndexReader::new(Cursor::new(&spliced))?
            .verify()
            .expect_err("a spliced index must not verify"),
        CsvIndexReader::new(Cursor::new(&spliced))?
            .parser_at_reader(Cursor::new(b"a,b\nc,d\n"), 1)
            .expect_err("a spliced index must not seek"),
    ] {
        assert_eq!(error.kind(), ErrorKind::InvalidIndex);
        assert!(error.to_string().contains("entries checksum"), "unexpected error: {error}");
    }
    Ok(())
}

/// A current index rewritten as version 10 wrote it: the same header and
/// blocks under version 10, with an entries checksum that covers the entries
/// alone, so it does not bind them to the header.
fn index_as_v10(bytes: &[u8]) -> Vec<u8> {
    let mut bytes = bytes.to_vec();
    bytes[8..12].copy_from_slice(&10_u32.to_le_bytes());
    let entries_checksum_at = bytes.len() - TRAILER_BYTES;
    let header_checksum_at = bytes.len() - CHECKSUM_BYTES;
    let entries_checksum = xxh3_128(&bytes[ENTRY_OFFSET..entries_checksum_at]).to_le_bytes();
    let header_checksum = xxh3_128(&bytes[..FIXED_HEADER_BYTES]).to_le_bytes();
    bytes[entries_checksum_at..header_checksum_at].copy_from_slice(&entries_checksum);
    bytes[header_checksum_at..].copy_from_slice(&header_checksum);
    bytes
}

fn assert_unsupported_version<T: std::fmt::Debug>(result: Result<T, coseva::Error>) {
    let error = result.expect_err("an index of an earlier format version must be rejected");
    assert_eq!(error.kind(), ErrorKind::InvalidIndex);
    assert!(error.to_string().contains("unsupported index version"), "unexpected error: {error}");
}

#[test]
#[cfg_attr(
    miri,
    ignore = "filesystem integration runs natively and under cargo careful; in-memory reader and writer tests are the manual Miri targets"
)]
fn an_index_of_an_earlier_format_version_is_rejected() -> Result<(), Box<dyn StdError>> {
    assert_eq!(index_as_v10(GOLDEN_V11_INDEX), GOLDEN_V10_INDEX);
    let dir = create_private_test_directory()?;
    let path = dir.join("v10.idx");
    fs::write(&path, GOLDEN_V10_INDEX)?;
    let options = IndexOptions::default();

    assert_unsupported_version(CsvIndex::load(&path));
    assert_unsupported_version(CsvIndex::load_from(Cursor::new(GOLDEN_V10_INDEX)));
    assert_unsupported_version(CsvIndex::load_with_options(Cursor::new(GOLDEN_V10_INDEX), options));
    assert_unsupported_version(CsvIndexReader::open(&path));
    assert_unsupported_version(CsvIndexReader::new(Cursor::new(GOLDEN_V10_INDEX)));
    assert_unsupported_version(CsvIndexReader::with_options(Cursor::new(GOLDEN_V10_INDEX), options));

    fs::remove_dir_all(&dir)?;
    Ok(())
}

/// Version 10's two checksums are independent, so a version 10 index spliced
/// from two others passes both and is rejected only by its version.
#[test]
fn a_version_10_index_spliced_from_two_others_is_rejected() -> Result<(), Box<dyn StdError>> {
    let spliced = splice(
        &index_as_v10(&valid_index_bytes(b"a,b\nc,d\n")?),
        &index_as_v10(&valid_index_bytes(b"x\ny\n")?),
    );
    assert_unsupported_version(CsvIndex::load_from(Cursor::new(&spliced)));
    assert_unsupported_version(CsvIndex::load_with_options(Cursor::new(&spliced), IndexOptions::default()));
    assert_unsupported_version(CsvIndexReader::new(Cursor::new(&spliced)).and_then(|mut reader| reader.verify()));
    Ok(())
}

#[test]
#[cfg_attr(
    miri,
    ignore = "filesystem integration runs natively and under cargo careful; in-memory reader and writer tests are the manual Miri targets"
)]
fn the_lazy_reader_rejects_an_edited_entry_before_it_seeks() -> Result<(), Box<dyn StdError>> {
    // Record 1 starts at byte 8. Moved to byte 12, it would start inside the
    // quoted field and read `2,evil` as if it were a record.
    let source = b"id,note\n1,\"\n2,evil\n\"\n";
    let dir = create_private_test_directory()?;
    let source_path = dir.join("source.csv");
    let index_path = dir.join("source.idx");
    fs::write(&source_path, source)?;
    let mut bytes = Vec::new();
    CsvIndex::build(source, IndexOptions::default())?.save_to(&mut bytes)?;
    let record_one_delta = ENTRY_OFFSET + 17;
    assert_eq!(bytes[record_one_delta], 8);
    bytes[record_one_delta] = 12;
    fs::write(&index_path, &bytes)?;

    let mut reader = CsvIndexReader::open(&index_path)?;
    let error = reader
        .parser_at_path(&source_path, 1)
        .expect_err("an edited entry must not be used");
    assert_eq!(error.kind(), ErrorKind::InvalidIndex);
    let error = reader
        .parser_at_path(&source_path, 1)
        .expect_err("a reader that failed to verify must not seek later");
    assert_eq!(error.kind(), ErrorKind::InvalidIndex);
    Ok(())
}

#[test]
fn the_lazy_reader_rejects_positions_out_of_order_before_it_seeks() -> Result<(), Box<dyn StdError>> {
    let source = b"a,b\nc,d\ne,f\n";
    let mut bytes = Vec::new();
    CsvIndex::build(source, IndexOptions::default())?.save_to(&mut bytes)?;
    // Records one and two are one-byte deltas from record zero after the
    // 17-byte block header; swap them so record two comes before record one.
    assert_eq!(bytes[ENTRY_OFFSET + 17..ENTRY_OFFSET + 19], [4, 8]);
    bytes[ENTRY_OFFSET + 17] = 8;
    bytes[ENTRY_OFFSET + 18] = 4;
    reseal(&mut bytes);

    let mut reader = CsvIndexReader::new(Cursor::new(&bytes))?;
    assert_eq!(reader.record_offset(1)?, Some(8));
    let error = reader
        .parser_at_reader(Cursor::new(source), 1)
        .expect_err("positions out of order must not be used");
    assert_eq!(error.kind(), ErrorKind::InvalidIndex);
    assert!(error.to_string().contains("not strictly increasing"), "unexpected error: {error}");
    Ok(())
}

#[test]
fn verifying_rejects_a_directory_that_does_not_match_its_blocks() -> Result<(), Box<dyn StdError>> {
    let source: Vec<u8> = (0..130).flat_map(|_| *b"a,b\n").collect();
    let mut bytes = Vec::new();
    CsvIndex::build(&source, IndexOptions::default())?.save_to(&mut bytes)?;
    let directory = bytes.len() - TRAILER_BYTES - 3 * 8;
    let second_block = directory + 8;
    let mut start = [0; 8];
    start.copy_from_slice(&bytes[second_block..second_block + 8]);
    let moved = u64::from_le_bytes(start) + 1;
    bytes[second_block..second_block + 8].copy_from_slice(&moved.to_le_bytes());
    reseal(&mut bytes);

    let error = CsvIndexReader::new(Cursor::new(&bytes))?
        .verify()
        .expect_err("a directory that disagrees with its blocks must not verify");
    assert_eq!(error.kind(), ErrorKind::InvalidIndex);
    let error = CsvIndex::load_from(Cursor::new(&bytes)).expect_err("a directory that disagrees with its blocks must not load");
    assert_eq!(error.kind(), ErrorKind::InvalidIndex);
    Ok(())
}

/// An in-memory index that a test can still change while a reader holds it.
#[derive(Clone, Default)]
struct SharedIndex(Rc<RefCell<Cursor<Vec<u8>>>>);

impl Read for SharedIndex {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.0.borrow_mut().read(buf)
    }
}

impl Seek for SharedIndex {
    fn seek(&mut self, pos: io::SeekFrom) -> io::Result<u64> {
        self.0.borrow_mut().seek(pos)
    }
}

#[test]
fn verifying_rejects_an_index_whose_header_changed_after_opening() -> Result<(), Box<dyn StdError>> {
    let shared = SharedIndex::default();
    CsvIndex::build(b"a,b\nc,d\n", IndexOptions::default())?.save_to(shared.0.borrow_mut().get_mut())?;
    let mut reader = CsvIndexReader::new(shared.clone())?;
    let mut index = shared.0.borrow_mut();
    let bytes = index.get_mut();
    bytes[69..77].copy_from_slice(&1_u64.to_le_bytes());
    reseal(bytes);
    drop(index);
    let error = reader.verify().expect_err("verification must cover the header the reader decoded");
    assert_eq!(error.kind(), ErrorKind::InvalidIndex);
    assert!(
        error.to_string().contains("changed after it was opened"),
        "unexpected error: {error}"
    );
    Ok(())
}

// Each test corrupts one byte in the 93-byte header of a valid in-memory
// index and feeds it to `CsvIndexReader::new`, which decodes the header, the
// format, and the dialect. The format section occupies header bytes 36..53:
//   byte 36 : delimiter
//   byte 37 : quote
//   bytes 38-39 : record_ending type + payload
//   bytes 40-41 : escape type + payload
//   bytes 42-43 : comment type + payload
//   byte 44 : Whitespace trim bits (valid range 0..=7)
//   byte 45 : blank_records (0 or 1)
//   byte 46 : read_bom (0, 1, or 2)
//   byte 47 : write_bom (0 or 1)
//   bytes 48-49 : syntax type + flags
//   byte 50 : nulls (0, 1, or 2)
//   byte 51 : quoting (0..=4)
//   byte 52 : skip_initial_space (0 or 1)

#[test]
#[cfg_attr(
    miri,
    ignore = "filesystem integration runs natively and under cargo careful; in-memory reader and writer tests are the manual Miri targets"
)]
fn corrupt_dialect_delimiter_equals_quote_is_rejected() -> Result<(), Box<dyn StdError>> {
    // Set the delimiter byte (format offset 0) to the same value as the quote
    // byte (format offset 1 = b'"' for CSV), making the dialect invalid.
    // decode_dialect decodes the bytes successfully but Dialect::new rejects them.
    let dir = create_private_test_directory()?;
    let options = IndexOptions::new().format(FormatOptions::CSV).limits(Limits::DEFAULT);
    let index = CsvIndex::build(b"a,b\n", options)?;
    let path = dir.join("bad_dialect.idx");
    index.save(&path)?;
    let mut bytes = fs::read(&path)?;
    // format offset 0 = delimiter; set it to b'"' (== quote)
    bytes[36] = b'"';
    let error = CsvIndexReader::new(Cursor::new(bytes)).expect_err("delimiter==quote must fail");
    assert_eq!(error.kind(), ErrorKind::InvalidIndex);
    fs::remove_file(&path)?;
    fs::remove_dir(&dir)?;
    Ok(())
}

#[test]
#[cfg_attr(
    miri,
    ignore = "filesystem integration runs natively and under cargo careful; in-memory reader and writer tests are the manual Miri targets"
)]
fn corrupt_dialect_comment_conflicts_with_delimiter_is_rejected() -> Result<(), Box<dyn StdError>> {
    // Build an index with a plain CSV dialect (no comment byte).
    // Corrupt the format bytes to indicate a comment byte equal to the delimiter.
    // decode_dialect calls with_comment which detects the conflict.
    let dir = create_private_test_directory()?;
    let options = IndexOptions::new().format(FormatOptions::CSV).limits(Limits::DEFAULT);
    let index = CsvIndex::build(b"a,b\n", options)?;
    let path = dir.join("bad_comment.idx");
    index.save(&path)?;
    let mut bytes = fs::read(&path)?;
    // Format byte layout: [0]=delimiter(b','), [1]=quote, [2..4]=record_ending,
    // [4..6]=escape, [6]=comment_type(0=None), [7]=comment_byte.
    // Set comment_type=1 (Some) and comment_byte=b',' (conflicts with delimiter).
    bytes[36 + 6] = 1;
    bytes[36 + 7] = b',';
    let error = CsvIndexReader::new(Cursor::new(bytes)).expect_err("comment conflicting with delimiter must fail");
    assert_eq!(error.kind(), ErrorKind::InvalidIndex);
    fs::remove_file(&path)?;
    fs::remove_dir(&dir)?;
    Ok(())
}

/// Corrupt one byte of `bytes[pos]` to `val`, then try `CsvIndexReader::new`.
/// Panics if `new()` unexpectedly succeeds.
fn assert_new_rejects_corrupt_byte(bytes: &[u8], pos: usize, val: u8, label: &str, detail: &str) {
    let mut corrupt = bytes.to_vec();
    corrupt[pos] = val;
    let error = CsvIndexReader::new(Cursor::new(corrupt)).expect_err(&format!("corrupt {label} (byte {pos}=0x{val:02X}) must be rejected"));
    assert_eq!(error.kind(), ErrorKind::InvalidIndex);
    assert!(
        error.to_string().contains(detail),
        "{label} rejection must contain {detail:?}, got {error}"
    );
}

#[test]
fn decode_header_rejects_unknown_record_ending() -> Result<(), Box<dyn StdError>> {
    // RecordEnding type byte = 3 → "unknown record_ending encoding".
    let bytes = index_bytes_in_memory(b"a,b\n")?;
    assert_new_rejects_corrupt_byte(&bytes, FORMAT_OFFSET + 2, 3, "record_ending", "unknown record_ending encoding");
    Ok(())
}

#[test]
fn decode_header_rejects_unknown_escape() -> Result<(), Box<dyn StdError>> {
    // Escape type byte = 4 → "unknown escape encoding". 3 is `Unquoted`.
    let bytes = index_bytes_in_memory(b"a,b\n")?;
    assert_new_rejects_corrupt_byte(&bytes, FORMAT_OFFSET + 4, 4, "escape", "unknown escape encoding");
    Ok(())
}

#[test]
fn decode_header_rejects_unknown_comment() -> Result<(), Box<dyn StdError>> {
    // Comment type byte = 2 → "unknown comment encoding".
    let bytes = index_bytes_in_memory(b"a,b\n")?;
    assert_new_rejects_corrupt_byte(&bytes, FORMAT_OFFSET + 6, 2, "comment", "unknown comment encoding");
    Ok(())
}

#[test]
fn decode_header_rejects_unknown_trim_bits() -> Result<(), Box<dyn StdError>> {
    // Whitespace uses bits 0–2 only; 0x08 sets bit 3, which from_bits rejects
    // as "unknown trim encoding".
    let bytes = index_bytes_in_memory(b"a,b\n")?;
    assert_new_rejects_corrupt_byte(&bytes, FORMAT_OFFSET + 8, 0x08, "trim", "unknown trim encoding");
    Ok(())
}

#[test]
fn decode_header_rejects_unknown_blank_records() -> Result<(), Box<dyn StdError>> {
    // blank_records has only two valid values (0 and 1); 2 → "unknown
    // blank-record encoding".
    let bytes = index_bytes_in_memory(b"a,b\n")?;
    assert_new_rejects_corrupt_byte(&bytes, FORMAT_OFFSET + 9, 2, "blank_records", "unknown blank-record encoding");
    Ok(())
}

#[test]
fn decode_header_rejects_unknown_read_bom() -> Result<(), Box<dyn StdError>> {
    // read_bom has three valid values (0–2); 3 → "unknown read BOM encoding"
    //.
    let bytes = index_bytes_in_memory(b"a,b\n")?;
    assert_new_rejects_corrupt_byte(&bytes, FORMAT_OFFSET + 10, 3, "read_bom", "unknown read BOM encoding");
    Ok(())
}

#[test]
fn decode_header_rejects_unknown_write_bom() -> Result<(), Box<dyn StdError>> {
    // write_bom has two valid values (0 and 1); 2 → "unknown write BOM encoding"
    //.
    let bytes = index_bytes_in_memory(b"a,b\n")?;
    assert_new_rejects_corrupt_byte(&bytes, FORMAT_OFFSET + 11, 2, "write_bom", "unknown write BOM encoding");
    Ok(())
}

#[test]
fn decode_header_rejects_unknown_syntax_type() -> Result<(), Box<dyn StdError>> {
    // syntax type has two valid values (0=Strict, 1=Compatible); 2 →
    // "unknown syntax mode encoding".
    let bytes = index_bytes_in_memory(b"a,b\n")?;
    assert_new_rejects_corrupt_byte(&bytes, FORMAT_OFFSET + 12, 2, "syntax type", "unknown syntax mode encoding");
    Ok(())
}

#[test]
fn decode_header_rejects_unknown_recovery_rules() -> Result<(), Box<dyn StdError>> {
    // Set syntax type = 1 (Compatible) and flags byte = 0x10 (bit 4 set, which
    // is beyond Recovery::ALL_FLAGS = 0x0F) → "unknown recovery rule encoding"
    //.
    let bytes = index_bytes_in_memory(b"a,b\n")?;
    let mut corrupt = bytes;
    corrupt[FORMAT_OFFSET + 12] = 1; // syntax = Compatible
    corrupt[FORMAT_OFFSET + 13] = 0x10; // flags with an unknown bit
    let error = CsvIndexReader::new(Cursor::new(corrupt)).expect_err("unknown recovery flags must fail");
    assert_eq!(error.kind(), ErrorKind::InvalidIndex);
    assert!(error.to_string().contains("unknown recovery rule encoding"), "{error}");
    Ok(())
}

#[test]
fn decode_header_rejects_unknown_nulls() -> Result<(), Box<dyn StdError>> {
    // nulls has three valid values (0–2); 3 → "unknown NULL policy encoding"
    //.
    let bytes = index_bytes_in_memory(b"a,b\n")?;
    assert_new_rejects_corrupt_byte(&bytes, FORMAT_OFFSET + 14, 3, "nulls", "unknown NULL policy encoding");
    Ok(())
}

#[test]
fn decode_header_rejects_unknown_quoting() -> Result<(), Box<dyn StdError>> {
    // quoting has five valid values (0–4); 5 → "unknown quote policy encoding"
    //.
    let bytes = index_bytes_in_memory(b"a,b\n")?;
    assert_new_rejects_corrupt_byte(&bytes, FORMAT_OFFSET + 15, 5, "quoting", "unknown quote policy encoding");
    Ok(())
}

#[test]
fn decode_header_rejects_unknown_skip_initial_space() -> Result<(), Box<dyn StdError>> {
    // skip_initial_space has two valid values (0 and 1); 2 → "unknown
    // initial-space encoding".
    let bytes = index_bytes_in_memory(b"a,b\n")?;
    assert_new_rejects_corrupt_byte(
        &bytes,
        FORMAT_OFFSET + 16,
        2,
        "skip_initial_space",
        "unknown initial-space encoding",
    );
    Ok(())
}

#[test]
#[cfg_attr(
    miri,
    ignore = "filesystem integration runs natively and under cargo careful; in-memory reader and writer tests are the manual Miri targets"
)]
fn csv_index_reader_open_and_metadata_accessors() -> Result<(), Box<dyn StdError>> {
    let source = b"col1,col2\nval1,val2\n";
    let dir = create_private_test_directory()?;
    let (path, reader) = build_and_open_reader(source, FormatOptions::CSV, &dir, "meta")?;
    assert_eq!(reader.len(), 2);
    assert!(!reader.is_empty());
    assert_eq!(reader.format(), FormatOptions::CSV);
    assert_eq!(reader.limits(), Limits::DEFAULT);
    assert_eq!(reader.source_len(), source.len() as u64);
    fs::remove_file(&path)?;
    fs::remove_dir(&dir)?;
    Ok(())
}

#[test]
#[cfg_attr(
    miri,
    ignore = "filesystem integration runs natively and under cargo careful; in-memory reader and writer tests are the manual Miri targets"
)]
fn csv_index_reader_is_empty_for_empty_source() -> Result<(), Box<dyn StdError>> {
    let source = b"";
    let dir = create_private_test_directory()?;
    let (path, reader) = build_and_open_reader(source, FormatOptions::CSV, &dir, "empty")?;
    assert!(reader.is_empty());
    assert_eq!(reader.len(), 0);
    fs::remove_file(&path)?;
    fs::remove_dir(&dir)?;
    Ok(())
}

#[test]
#[cfg_attr(
    miri,
    ignore = "filesystem integration runs natively and under cargo careful; in-memory reader and writer tests are the manual Miri targets"
)]
fn csv_index_reader_record_offset_and_line_return_none_out_of_range() -> Result<(), Box<dyn StdError>> {
    let source = b"a,1\nb,2\n";
    let dir = create_private_test_directory()?;
    let (path, mut reader) = build_and_open_reader(source, FormatOptions::CSV, &dir, "oor")?;
    // Within range
    assert!(reader.record_offset(0)?.is_some());
    assert!(reader.record_line(0)?.is_some());
    // Out of range
    assert_eq!(reader.record_offset(99)?, None);
    assert_eq!(reader.record_line(99)?, None);
    fs::remove_file(&path)?;
    fs::remove_dir(&dir)?;
    Ok(())
}

#[test]
fn csv_index_reader_record_line_returns_correct_value() -> Result<(), Box<dyn StdError>> {
    // record_line() reports the 1-based physical line each record starts on.
    let bytes = index_bytes_in_memory(b"first\nsecond\nthird\n")?;
    let mut reader = CsvIndexReader::new(Cursor::new(bytes))?;
    // Record 0 starts on physical line 1.
    let line = reader.record_line(0)?.expect("record 0 must exist");
    assert_eq!(line, 1, "first record starts on line 1");
    // Record 1 starts on physical line 2.
    let line = reader.record_line(1)?.expect("record 1 must exist");
    assert_eq!(line, 2, "second record starts on line 2");
    // Out-of-range returns None.
    assert!(reader.record_line(99)?.is_none());
    Ok(())
}

#[test]
#[cfg_attr(
    miri,
    ignore = "filesystem integration runs natively and under cargo careful; in-memory reader and writer tests are the manual Miri targets"
)]
fn csv_index_reader_location_rejects_out_of_range_record() -> Result<(), Box<dyn StdError>> {
    let source = b"x,1\ny,2\n";
    let dir = create_private_test_directory()?;
    let (path, mut reader) = build_and_open_reader(source, FormatOptions::CSV, &dir, "loc")?;
    let error = reader.location(999).expect_err("out-of-range record must fail");
    assert_eq!(error.kind(), ErrorKind::RecordOutOfRange { record: 999 });
    fs::remove_file(&path)?;
    fs::remove_dir(&dir)?;
    Ok(())
}

#[test]
#[cfg_attr(
    miri,
    ignore = "filesystem integration runs natively and under cargo careful; in-memory reader and writer tests are the manual Miri targets"
)]
fn csv_index_reader_validate_reader_accepts_matching_source() -> Result<(), Box<dyn StdError>> {
    let source = b"first,second\nalpha,beta\n";
    let dir = create_private_test_directory()?;
    let (path, reader) = build_and_open_reader(source, FormatOptions::CSV, &dir, "validate")?;
    reader.validate_reader(source.as_slice())?;
    fs::remove_file(&path)?;
    fs::remove_dir(&dir)?;
    Ok(())
}

#[test]
#[cfg_attr(
    miri,
    ignore = "filesystem integration runs natively and under cargo careful; in-memory reader and writer tests are the manual Miri targets"
)]
fn csv_index_reader_validate_reader_rejects_wrong_source() -> Result<(), Box<dyn StdError>> {
    let source = b"a,b\n1,2\n";
    let dir = create_private_test_directory()?;
    let (path, reader) = build_and_open_reader(source, FormatOptions::CSV, &dir, "validate_wrong")?;
    let error = reader
        .validate_reader(b"a,b\n1,9\n".as_slice())
        .expect_err("wrong source must fail");
    assert_eq!(error.kind(), ErrorKind::SourceMismatch);
    fs::remove_file(&path)?;
    fs::remove_dir(&dir)?;
    Ok(())
}

#[test]
#[cfg_attr(
    miri,
    ignore = "filesystem integration runs natively and under cargo careful; in-memory reader and writer tests are the manual Miri targets"
)]
fn csv_index_reader_verify_passes_for_valid_index() -> Result<(), Box<dyn StdError>> {
    let source = b"a,1\nb,2\nc,3\n";
    let dir = create_private_test_directory()?;
    let (path, mut reader) = build_and_open_reader(source, FormatOptions::CSV, &dir, "verify")?;
    reader.verify()?;
    fs::remove_file(&path)?;
    fs::remove_dir(&dir)?;
    Ok(())
}

#[test]
#[cfg_attr(
    miri,
    ignore = "filesystem integration runs natively and under cargo careful; in-memory reader and writer tests are the manual Miri targets"
)]
fn csv_index_reader_parser_at_reader_seeks_via_cursor() -> Result<(), Box<dyn StdError>> {
    let source = b"one,1\ntwo,2\nthree,3\n";
    let dir = create_private_test_directory()?;
    let (path, mut reader) = build_and_open_reader(source, FormatOptions::CSV, &dir, "par")?;
    let cursor = Cursor::new(source.to_vec());
    let mut parser = reader.parser_at_reader(cursor, 2)?;
    let mut line = parser.next_line()?.expect("record present");
    let record = line.record()?;
    assert_eq!(record.get(0), Some(b"three".as_slice()));
    assert_eq!(record.index(), 2);
    fs::remove_file(&path)?;
    fs::remove_dir(&dir)?;
    Ok(())
}

#[test]
#[cfg_attr(
    miri,
    ignore = "filesystem integration runs natively and under cargo careful; in-memory reader and writer tests are the manual Miri targets"
)]
fn csv_index_reader_parser_at_path_seeks_via_file() -> Result<(), Box<dyn StdError>> {
    let source = b"row0,0\nrow1,1\nrow2,2\n";
    let dir = create_private_test_directory()?;
    let source_path = dir.join("src.csv");
    fs::write(&source_path, source)?;
    let (index_path, mut reader) = build_and_open_reader(source, FormatOptions::CSV, &dir, "pap")?;
    let mut parser = reader.parser_at_path(&source_path, 1)?;
    let mut line = parser.next_line()?.expect("record present");
    let record = line.record()?;
    assert_eq!(record.get(0), Some(b"row1".as_slice()));
    assert_eq!(record.index(), 1);
    fs::remove_file(&source_path)?;
    fs::remove_file(&index_path)?;
    fs::remove_dir(&dir)?;
    Ok(())
}

#[test]
fn csv_index_reader_parser_at_reader_location_error() -> Result<(), Box<dyn StdError>> {
    // parser_at_reader calls self.location(record) first; an out-of-range
    // record makes location() return Err, propagating to the caller
    //.
    let bytes = index_bytes_in_memory(b"a,b\nc,d\n")?;
    let mut reader = CsvIndexReader::new(Cursor::new(bytes))?;
    let source = b"a,b\nc,d\n";
    let err = reader
        .parser_at_reader(Cursor::new(source.to_vec()), 99)
        .expect_err("out-of-range record must fail");
    assert!(matches!(err.kind(), ErrorKind::RecordOutOfRange { .. }));
    Ok(())
}

#[test]
#[cfg_attr(
    miri,
    ignore = "filesystem integration runs natively and under cargo careful; in-memory reader and writer tests are the manual Miri targets"
)]
fn csv_index_reader_into_inner_recovers_underlying_reader() -> Result<(), Box<dyn StdError>> {
    let source = b"a,b\n";
    let dir = create_private_test_directory()?;
    let (path, reader) = build_and_open_reader(source, FormatOptions::CSV, &dir, "inner")?;
    // Consuming into_inner gives back the File; verify we can still read it
    let mut file = reader.into_inner();
    file.seek(io::SeekFrom::Start(0)).expect("seek on recovered file");
    let mut buf = Vec::new();
    file.read_to_end(&mut buf).expect("read recovered file");
    assert_ne!(buf, b"");
    fs::remove_file(&path)?;
    fs::remove_dir(&dir)?;
    Ok(())
}

#[test]
#[cfg_attr(
    miri,
    ignore = "filesystem integration runs natively and under cargo careful; in-memory reader and writer tests are the manual Miri targets"
)]
fn lazy_index_readers_seek_streaming_sources() -> Result<(), Box<dyn StdError>> {
    let directory = create_private_test_directory()?;
    let source_path = directory.join("lazy.csv");
    let index_path = directory.join("lazy.idx");
    let source = b"a,1\n\"b\nb\",2\nc,3\nd,4\n";
    fs::write(&source_path, source)?;

    // Build without ever materialising the location table, then reopen it.
    let created = coseva::index::create_path(&source_path, &index_path, IndexOptions::default())?;
    assert_eq!(created.len(), 4);
    drop(created);

    let mut reader = CsvIndexReader::open(&index_path)?;
    reader.verify()?;
    reader.validate_reader(fs::File::open(&source_path)?)?;
    assert_eq!(reader.location(1)?.byte, 4);
    assert_eq!(reader.location(1)?.line, 2);

    let mut parser = reader.parser_at_path(&source_path, 1)?;
    let (first, second) = {
        let mut line = parser.next_line()?.expect("missing indexed record");
        let row = line.record()?;
        (row.get(0).map(<[u8]>::to_vec), row.get(1).map(<[u8]>::to_vec))
    };
    assert_eq!(first.as_deref(), Some(b"b\nb".as_slice()));
    assert_eq!(second.as_deref(), Some(b"2".as_slice()));
    assert_eq!(parser.location().line, 4);

    // The eagerly loaded index agrees with the lazily read one.
    let loaded = CsvIndex::load(&index_path)?;
    assert_eq!(loaded.len(), 4);
    for record in 0..4 {
        assert_eq!(reader.record_offset(record)?, loaded.record_offset(record));
        assert_eq!(reader.record_line(record)?, loaded.record_line(record));
    }

    fs::remove_file(source_path)?;
    fs::remove_file(index_path)?;
    fs::remove_dir(directory)?;
    Ok(())
}

#[test]
#[cfg_attr(
    miri,
    ignore = "filesystem integration runs natively and under cargo careful; in-memory reader and writer tests are the manual Miri targets"
)]
fn build_path_streams_and_binds_the_complete_source() -> Result<(), Box<dyn StdError>> {
    let directory = create_private_test_directory()?;
    let source_path = directory.join("source.csv");
    let index_path = directory.join("source.idx");
    let source = b"a,b\n\"c\nc\",d\n";
    fs::write(&source_path, source)?;
    let index = CsvIndex::build_path(&source_path, &index_path, IndexOptions::default())?;
    index.validate_source(source)?;
    assert_eq!(CsvIndex::load(&index_path)?, index);
    fs::remove_file(source_path)?;
    fs::remove_file(index_path)?;
    fs::remove_dir(directory)?;
    Ok(())
}

#[test]
#[cfg_attr(
    miri,
    ignore = "filesystem integration runs natively and under cargo careful; in-memory reader and writer tests are the manual Miri targets"
)]
fn indexes_seek_streaming_sources_without_holding_them() -> Result<(), Box<dyn StdError>> {
    let directory = create_private_test_directory()?;
    let source_path = directory.join("streamed.csv");
    let index_path = directory.join("streamed.idx");
    let source = b"a,1\n\"b\nb\",2\nc,3\nd,4\n";
    fs::write(&source_path, source)?;
    let index = CsvIndex::build_path(&source_path, &index_path, IndexOptions::default())?;

    // A seekable source is validated by length and then seeked in place.
    let mut reader = index.parser_at_path(&source_path, 2)?;
    assert_eq!(reader.location().byte, 12);
    assert_eq!(reader.location().line, 4);
    assert_eq!(reader.location().record, 2);
    let (field, range, position) = {
        let mut line = reader.next_line()?.expect("missing indexed record");
        let row = line.record()?;
        (row.get(0).map(<[u8]>::to_vec), row.byte_range(), row.index())
    };
    assert_eq!(field.as_deref(), Some(b"c".as_slice()));
    assert_eq!(range, 12..16);
    assert_eq!(position, 2);

    // Reading on keeps counting against the whole file.
    let next = {
        let mut line = reader.next_line()?.expect("missing following record");
        let row = line.record()?;
        (row.get(0).map(<[u8]>::to_vec), row.index())
    };
    assert_eq!(next.0.as_deref(), Some(b"d".as_slice()));
    assert_eq!(next.1, 3);

    // The full identity check streams the source rather than buffering it.
    index.validate_reader(fs::File::open(&source_path)?)?;
    assert_eq!(
        index
            .validate_reader(b"a,1\n\"b\nb\",2\nc,3\nd,5\n".as_slice())
            .expect_err("a different source must be rejected")
            .kind(),
        ErrorKind::SourceMismatch,
    );

    fs::remove_file(source_path)?;
    fs::remove_file(index_path)?;
    fs::remove_dir(directory)?;
    Ok(())
}

#[test]
#[cfg_attr(
    miri,
    ignore = "filesystem integration runs natively and under cargo careful; in-memory reader and writer tests are the manual Miri targets"
)]
fn csv_index_reader_open_rejects_nonexistent_path() {
    let path = common::temp_file("index-reader-absent");
    let error = CsvIndexReader::open(path.path()).expect_err("nonexistent path must fail");
    assert!(matches!(error.kind(), ErrorKind::Io(_)));
}

#[test]
#[cfg_attr(
    miri,
    ignore = "filesystem integration runs natively and under cargo careful; in-memory reader and writer tests are the manual Miri targets"
)]
fn csv_index_build_path_rejects_nonexistent_source() {
    let directory = common::temp_dir("index-build-absent").expect("temporary directory");
    let error = CsvIndex::build_path(
        directory.path().join("source.csv"),
        directory.path().join("out.idx"),
        IndexOptions::default(),
    )
    .expect_err("nonexistent source must fail");
    assert!(matches!(error.kind(), ErrorKind::Io(_)));
}

#[test]
#[cfg_attr(
    miri,
    ignore = "filesystem integration runs natively and under cargo careful; in-memory reader and writer tests are the manual Miri targets"
)]
fn csv_index_create_path_rejects_nonexistent_source() {
    let directory = common::temp_dir("index-create-absent").expect("temporary directory");
    let error = coseva::index::create_path(
        directory.path().join("source.csv"),
        directory.path().join("out.idx"),
        IndexOptions::default(),
    )
    .expect_err("nonexistent source must fail");
    assert!(matches!(error.kind(), ErrorKind::Io(_)));
}

#[test]
#[cfg_attr(
    miri,
    ignore = "filesystem integration runs natively and under cargo careful; in-memory reader and writer tests are the manual Miri targets"
)]
fn csv_index_create_path_rejects_bad_index_path() -> Result<(), Box<dyn StdError>> {
    let dir = create_private_test_directory()?;
    let source_path = dir.join("s.csv");
    fs::write(&source_path, b"a,b\n")?;
    let index_path = dir.join("missing").join("out.idx");
    let error = coseva::index::create_path(&source_path, &index_path, IndexOptions::default()).expect_err("bad index path must fail");
    assert!(matches!(error.kind(), ErrorKind::Io(_)));
    fs::remove_file(&source_path)?;
    fs::remove_dir(&dir)?;
    Ok(())
}

#[test]
#[cfg_attr(
    miri,
    ignore = "filesystem integration runs natively and under cargo careful; in-memory reader and writer tests are the manual Miri targets"
)]
fn csv_index_parser_at_path_rejects_nonexistent_source_file() -> Result<(), Box<dyn StdError>> {
    let source = b"x,1\ny,2\n";
    let index = CsvIndex::build(source, IndexOptions::default())?;
    let path = common::temp_file("index-parser-absent");
    let error = index.parser_at_path(path.path(), 0).expect_err("nonexistent source must fail");
    assert!(matches!(error.kind(), ErrorKind::Io(_)));
    Ok(())
}

#[test]
#[cfg_attr(
    miri,
    ignore = "filesystem integration runs natively and under cargo careful; in-memory reader and writer tests are the manual Miri targets"
)]
fn csv_index_reader_parser_at_path_rejects_nonexistent_source_file() -> Result<(), Box<dyn StdError>> {
    let source = b"p,1\nq,2\n";
    let dir = create_private_test_directory()?;
    let (path, mut reader) = build_and_open_reader(source, FormatOptions::CSV, &dir, "pap_ne")?;
    let missing = dir.join("missing.csv");
    let error = reader.parser_at_path(&missing, 0).expect_err("nonexistent source must fail");
    assert!(matches!(error.kind(), ErrorKind::Io(_)));
    fs::remove_file(&path)?;
    fs::remove_dir(&dir)?;
    Ok(())
}

#[test]
#[cfg_attr(
    miri,
    ignore = "filesystem integration runs natively and under cargo careful; in-memory reader and writer tests are the manual Miri targets"
)]
fn csv_index_save_rejects_bad_directory() -> Result<(), Box<dyn StdError>> {
    let source = b"a,b\n";
    let index = CsvIndex::build(source, IndexOptions::default())?;
    let directory = common::temp_dir("index-save-missing")?;
    let error = index
        .save(directory.path().join("missing").join("out.idx"))
        .expect_err("bad directory must fail");
    assert!(matches!(error.kind(), ErrorKind::Io(_)));
    Ok(())
}

#[test]
#[cfg_attr(
    miri,
    ignore = "filesystem integration runs natively and under cargo careful; in-memory reader and writer tests are the manual Miri targets"
)]
fn csv_index_load_rejects_nonexistent_file() {
    let path = common::temp_file("index-load-absent");
    let error = CsvIndex::load(path.path()).expect_err("nonexistent file must fail");
    assert!(matches!(error.kind(), ErrorKind::Io(_)));
}

#[test]
#[cfg_attr(
    miri,
    ignore = "filesystem integration runs natively and under cargo careful; in-memory reader and writer tests are the manual Miri targets"
)]
fn build_path_fails_when_index_path_is_unwritable() -> Result<(), Box<dyn StdError>> {
    // build_path() calls save(index_path); if the path is bad, save
    // propagates an I/O error back through build_path.
    let dir = create_private_test_directory()?;
    let source_path = dir.join("src.csv");
    fs::write(&source_path, b"a,b\nc,d\n")?;
    let index_path = dir.join("missing").join("index.idx");
    let err = CsvIndex::build_path(&source_path, &index_path, IndexOptions::default()).expect_err("bad index path must fail");
    assert!(matches!(err.kind(), ErrorKind::Io(_)));
    fs::remove_file(&source_path)?;
    fs::remove_dir(&dir)?;
    Ok(())
}

#[test]
fn save_to_reports_write_and_flush_failures() -> Result<(), Box<dyn StdError>> {
    let index = CsvIndex::build(b"a,b\nc,d\n", IndexOptions::default())?;
    let mut complete = Vec::new();
    index.save_to(&mut complete)?;

    for written in [0, FIXED_HEADER_BYTES, complete.len() - 1] {
        let mut sink = FailingSink::new().fail_after_bytes(written, io::ErrorKind::StorageFull);
        let err = index.save_to(&mut sink).expect_err("a short write must fail");
        assert_eq!(err.kind(), ErrorKind::Io(io::ErrorKind::StorageFull));
        assert_eq!(FailingSink::bytes(&sink), &complete[..written]);
    }

    let mut sink = FailingSink::new().fail_flush(io::ErrorKind::BrokenPipe);
    let err = index.save_to(&mut sink).expect_err("a failed flush must fail");
    assert_eq!(err.kind(), ErrorKind::Io(io::ErrorKind::BrokenPipe));
    Ok(())
}

#[test]
#[cfg_attr(
    miri,
    ignore = "filesystem integration runs natively and under cargo careful; in-memory reader and writer tests are the manual Miri targets"
)]
fn save_and_build_path_leave_nothing_behind_when_the_index_cannot_be_replaced() -> Result<(), Box<dyn StdError>> {
    let dir = create_private_test_directory()?;
    let source_path = dir.join("src.csv");
    fs::write(&source_path, b"a,b\n")?;
    let index_path = dir.join("index.idx");
    fs::create_dir(&index_path)?;

    let err = CsvIndex::build_path(&source_path, &index_path, IndexOptions::default())
        .expect_err("a directory cannot be replaced by an index file");
    assert!(matches!(err.kind(), ErrorKind::Io(_)));
    let index = CsvIndex::build(b"a,b\n", IndexOptions::default())?;
    let err = index
        .save(&index_path)
        .expect_err("a directory cannot be replaced by an index file");
    assert!(matches!(err.kind(), ErrorKind::Io(_)));

    let mut names = fs::read_dir(&*dir)?
        .map(|entry| entry.map(|entry| entry.file_name()))
        .collect::<Result<Vec<_>, _>>()?;
    names.sort();
    assert_eq!(names, ["index.idx", "src.csv"]);
    assert!(fs::metadata(&index_path)?.is_dir());
    Ok(())
}

#[cfg(unix)]
#[test]
#[cfg_attr(
    miri,
    ignore = "filesystem integration runs natively and under cargo careful; in-memory reader and writer tests are the manual Miri targets"
)]
fn index_writers_replace_a_link_at_the_index_path_with_a_private_file() -> Result<(), Box<dyn StdError>> {
    use std::os::unix::fs::{PermissionsExt, symlink};

    let dir = create_private_test_directory()?;
    let source = b"a,b\nc,d\n";
    let source_path = dir.join("source.csv");
    let sentinel = dir.join("sentinel");
    let index_path = dir.join("source.idx");
    fs::write(&source_path, source)?;
    fs::write(&sentinel, b"must not change")?;

    let writers: [&dyn Fn() -> coseva::Result<()>; 3] = [
        &|| CsvIndex::build_path(&source_path, &index_path, IndexOptions::default()).map(drop),
        &|| coseva::index::create_path(&source_path, &index_path, IndexOptions::default()).map(drop),
        &|| CsvIndex::build(source, IndexOptions::default())?.save(&index_path),
    ];
    for write in writers {
        symlink(&sentinel, &index_path)?;
        write()?;
        assert_eq!(fs::read(&sentinel)?, b"must not change");
        let metadata = fs::symlink_metadata(&index_path)?;
        assert!(metadata.file_type().is_file());
        assert_eq!(metadata.permissions().mode() & 0o077, 0);
        assert_eq!(CsvIndex::load(&index_path)?.len(), 2);
        let mut names = fs::read_dir(&*dir)?
            .map(|entry| entry.map(|entry| entry.file_name()))
            .collect::<Result<Vec<_>, _>>()?;
        names.sort();
        assert_eq!(names, ["sentinel", "source.csv", "source.idx"]);
        fs::remove_file(&index_path)?;
    }
    Ok(())
}

#[test]
#[cfg_attr(
    miri,
    ignore = "filesystem integration runs natively and under cargo careful; in-memory reader and writer tests are the manual Miri targets"
)]
fn save_to_writes_what_save_writes_and_load_from_reads_it_back() -> Result<(), Box<dyn StdError>> {
    let dir = create_private_test_directory()?;
    let path = dir.join("index.idx");
    let index = CsvIndex::build(GOLDEN_SOURCE, IndexOptions::default())?;
    index.save(&path)?;
    let mut written = Vec::new();
    index.save_to(&mut written)?;
    assert_eq!(written, fs::read(&path)?);

    let mut stored = Cursor::new(written);
    stored.seek(io::SeekFrom::End(0))?;
    assert_eq!(CsvIndex::load_from(&mut stored)?, index);
    Ok(())
}

#[test]
fn load_from_reports_read_and_seek_failures() -> Result<(), Box<dyn StdError>> {
    let bytes = index_bytes_in_memory(b"a,b\nc,d\n")?;
    let failing = [
        FailingReader::new(bytes.clone()).fail_on_read(1, io::ErrorKind::PermissionDenied),
        FailingReader::new(bytes.clone()).fail_after_bytes(bytes.len() - CHECKSUM_BYTES, io::ErrorKind::PermissionDenied),
        FailingReader::new(bytes.clone()).fail_on_seek(1, io::ErrorKind::PermissionDenied),
        FailingReader::new(bytes).fail_on_seek(2, io::ErrorKind::PermissionDenied),
    ];
    for reader in failing {
        let error = CsvIndex::load_from(reader).expect_err("an I/O failure must propagate");
        assert_eq!(error.kind(), ErrorKind::Io(io::ErrorKind::PermissionDenied));
    }
    Ok(())
}

#[test]
fn csv_index_reader_new_fails_on_seek_error() {
    // FailingSeekRW: seek #1 (SeekFrom::Start(0)) fails immediately.
    let error = CsvIndexReader::new(FailingSink::new().fail_all_seeks(io::ErrorKind::Other)).expect_err("seek failure must fail");
    assert!(matches!(error.kind(), ErrorKind::Io(_)));
}

#[test]
fn csv_index_reader_new_fails_on_second_seek_error() -> Result<(), Box<dyn StdError>> {
    // NthSeekRW(fail_at=2): seek #1 succeeds (header read follows), seek #2
    // (SeekFrom::End(0) to measure file length) fails.
    let bytes = valid_index_bytes(b"a,b\n")?;
    let rw = FailingSink::with_bytes(bytes).fail_on_seek(2, io::ErrorKind::Other);
    let error = CsvIndexReader::new(rw).expect_err("second seek must fail");
    assert!(matches!(error.kind(), ErrorKind::Io(_)));
    Ok(())
}

#[test]
fn csv_index_reader_new_fails_on_non_eof_read_error() -> Result<(), Box<dyn StdError>> {
    // FailingReadRS: seek succeeds, then read_index_exact gets Other (not
    // UnexpectedEof) → the non-EOF branch of read_index_exact fires.
    let bytes = valid_index_bytes(b"a,b\n")?;
    let rs = FailingReader::new(bytes).fail_all_reads(io::ErrorKind::Other);
    let error = CsvIndexReader::new(rs).expect_err("read failure must fail");
    assert!(matches!(error.kind(), ErrorKind::Io(_)));
    Ok(())
}

#[test]
fn csv_index_reader_entry_seek_error() -> Result<(), Box<dyn StdError>> {
    // entry() seeks to its block's directory slot before reading anything.
    // new() uses exactly 4 seeks (Start(0), End(0), then the last block's
    // directory slot and header), so fail_at=5 makes new() succeed and the
    // very first entry seek fail.
    let bytes = index_bytes_in_memory(b"a,b\nc,d\n")?;
    let rw = FailingSink::with_bytes(bytes).fail_on_seek(5, io::ErrorKind::Other);
    let mut reader = CsvIndexReader::new(rw).expect("new must succeed");
    let err = reader.record_offset(0).expect_err("entry seek failure must propagate");
    assert!(matches!(err.kind(), ErrorKind::Io(_)));
    Ok(())
}

#[test]
fn csv_index_reader_entry_read_error() -> Result<(), Box<dyn StdError>> {
    // entry() calls read_index_exact to load its block's directory slot.
    // new() makes exactly 3 read calls (the 93-byte header, then the last
    // block's directory slot and header), so fail_at=4 lets new() succeed and
    // makes entry()'s read fail.
    let bytes = index_bytes_in_memory(b"a,b\nc,d\n")?;
    let rs = FailingReader::new(bytes).fail_on_read(4, io::ErrorKind::Other);
    let mut reader = CsvIndexReader::new(rs).expect("new must succeed");
    let err = reader.record_offset(0).expect_err("entry read failure must propagate");
    assert!(matches!(err.kind(), ErrorKind::Io(_)));
    Ok(())
}

#[test]
fn csv_index_reader_location_via_entry_seek_error() -> Result<(), Box<dyn StdError>> {
    // location() calls entry(), which seeks first, so a failing seek surfaces
    // as an error from location() itself. new() uses 4 seeks.
    let bytes = index_bytes_in_memory(b"a,b\nc,d\n")?;
    let rw = FailingSink::with_bytes(bytes).fail_on_seek(5, io::ErrorKind::Other);
    let mut reader = CsvIndexReader::new(rw).expect("new must succeed");
    let err = reader.location(0).expect_err("seek failure in entry must propagate");
    assert!(matches!(err.kind(), ErrorKind::Io(_)));
    Ok(())
}

#[test]
fn csv_index_reader_record_line_propagates_entry_error() -> Result<(), Box<dyn StdError>> {
    // record_line() propagates the error from entry(). new() uses 4 seeks;
    // fail_at=5 makes the entry seek fail.
    let bytes = index_bytes_in_memory(b"a,b\nc,d\n")?;
    let rw = FailingSink::with_bytes(bytes).fail_on_seek(5, io::ErrorKind::Other);
    let mut reader = CsvIndexReader::new(rw).expect("new must succeed");
    let err = reader
        .record_line(0)
        .expect_err("entry seek failure must propagate through record_line");
    assert!(matches!(err.kind(), ErrorKind::Io(_)));
    Ok(())
}

#[test]
fn csv_index_reader_verify_seek_error() -> Result<(), Box<dyn StdError>> {
    // verify() calls index_seek(Start(0)) as its first I/O operation.
    // new() uses exactly 4 seeks, so fail_at=5 lets new() succeed and makes
    // verify()'s seek fail.
    let bytes = index_bytes_in_memory(b"a,b\n")?;
    let rw = FailingSink::with_bytes(bytes).fail_on_seek(5, io::ErrorKind::Other);
    let mut reader = CsvIndexReader::new(rw).expect("new must succeed");
    let err = reader.verify().expect_err("verify seek failure must propagate");
    assert!(matches!(err.kind(), ErrorKind::Io(_)));
    Ok(())
}

#[test]
fn csv_index_reader_verify_checksum_read_error() -> Result<(), Box<dyn StdError>> {
    // For a 1-record source, new() reads the 93-byte header, the 8-byte last
    // directory slot and the 17-byte last block header. verify() then reads
    // the header, the block and the directory again, and the read budget
    // runs out where the trailer checksums begin.
    let bytes = index_bytes_in_memory(b"a,b\n")?;
    let before_trailer = bytes.len() - TRAILER_BYTES;
    let rs = FailingReader::new(bytes).fail_after_bytes(FIXED_HEADER_BYTES + 8 + 17 + before_trailer, io::ErrorKind::Other);
    let mut reader = CsvIndexReader::new(rs).expect("new must succeed");
    let err = reader.verify().expect_err("checksum read failure must propagate");
    assert!(matches!(err.kind(), ErrorKind::Io(_)));
    Ok(())
}

#[test]
fn verify_retries_on_interrupted_read() -> Result<(), Box<dyn StdError>> {
    // InterruptOnNthReadRS(interrupt_at=4): new() read calls #1-3 succeed;
    // verify()'s header-reread call #4 returns Interrupted → `read_exact`
    // retries internally → subsequent reads succeed → verify() returns Ok.
    let bytes = valid_index_bytes(b"a,b\n")?;
    let rs = FailingReader::new(bytes).interrupt_on_read(4);
    let mut reader = CsvIndexReader::new(rs).expect("new must succeed");
    reader.verify().expect("verify must succeed after Interrupted retry");
    Ok(())
}

#[test]
fn verify_fails_on_non_interrupted_read_error() -> Result<(), Box<dyn StdError>> {
    // FailOnNthReadRS(fail_at=4): new() read calls #1-3 succeed; verify()'s
    // header-reread call #4 returns Other → propagates as an I/O error.
    let bytes = valid_index_bytes(b"a,b\n")?;
    let rs = FailingReader::new(bytes).fail_on_read(4, io::ErrorKind::Other);
    let mut reader = CsvIndexReader::new(rs).expect("new must succeed");
    let error = reader.verify().expect_err("read failure must propagate");
    assert!(matches!(error.kind(), ErrorKind::Io(_)));
    Ok(())
}

#[test]
fn verify_fails_on_early_eof() -> Result<(), Box<dyn StdError>> {
    // new() makes read calls 1 to 3; verify()'s first read, call 4, returns
    // Ok(0), which reading the header reports as "index is truncated".
    let bytes = valid_index_bytes(b"a,b\n")?;
    let rs = FailingReader::new(bytes).early_eof_on_read(4);
    let mut reader = CsvIndexReader::new(rs).expect("new must succeed");
    let error = reader.verify().expect_err("early EOF must fail");
    assert_eq!(error.kind(), ErrorKind::InvalidIndex);
    Ok(())
}

#[test]
fn csv_index_create_rejects_a_non_empty_index_before_reading_the_source() {
    let mut index = Cursor::new(vec![0xAA; 4096]);
    let error = coseva::index::create(
        FailingReader::new(Vec::new()).fail_all_reads(io::ErrorKind::Other),
        &mut index,
        IndexOptions::default(),
    )
    .expect_err("stale index bytes must be rejected");
    assert_eq!(error.kind(), ErrorKind::Configuration);
    assert!(error.to_string().contains("index destination must be empty"), "{error}");
    assert_eq!(index.into_inner(), vec![0xAA; 4096]);
}

#[test]
fn csv_index_create_fails_on_initial_seek() {
    // FailingSeekRW: the very first index_seek in create() fails.
    let source = b"a,b\nc,d\n";
    let error = coseva::index::create(
        source.as_slice(),
        FailingSink::new().fail_all_seeks(io::ErrorKind::Other),
        IndexOptions::default(),
    )
    .expect_err("initial seek failure must fail");
    assert!(matches!(error.kind(), ErrorKind::Io(_)));
}

#[test]
fn csv_index_create_fails_on_second_seek() {
    // NthSeekRW(fail_at=2): seek #1 (the emptiness check) succeeds; the index
    // exceeds the write buffer and flushes; seek #2 (back to rewrite the
    // header) fails.
    let source = b"a,b\n".repeat(6_000);
    let error = coseva::index::create(
        source.as_slice(),
        FailingSink::new().fail_on_seek(2, io::ErrorKind::Other),
        IndexOptions::default(),
    )
    .expect_err("second seek must fail");
    assert!(matches!(error.kind(), ErrorKind::Io(_)));
}

#[test]
fn csv_index_create_fails_on_third_seek() {
    // NthSeekRW(fail_at=3): seeks #1-2 succeed; seek #3 (to the end of the
    // directory, to write the two trailer checksums) fails.
    let source = b"a,b\n".repeat(6_000);
    let error = coseva::index::create(
        source.as_slice(),
        FailingSink::new().fail_on_seek(3, io::ErrorKind::Other),
        IndexOptions::default(),
    )
    .expect_err("third seek must fail");
    assert!(matches!(error.kind(), ErrorKind::Io(_)));
}

#[test]
fn csv_index_create_fails_on_the_header_and_trailer_seeks() {
    // On a flushed index, seek #2 rewrites the header and seek #3 positions
    // the writer at the end of the directory to write the trailer checksums.
    let source = b"a,b\n".repeat(6_000);
    for fail_at in [2, 3] {
        let error = coseva::index::create(
            source.as_slice(),
            FailingSink::new().fail_on_seek(fail_at, io::ErrorKind::Other),
            IndexOptions::default(),
        )
        .expect_err("the seek must fail");
        assert!(matches!(error.kind(), ErrorKind::Io(_)), "seek {fail_at}");
    }
}

#[test]
fn csv_index_create_fails_when_buffered_write_refuses_byte_zero() {
    // Small fixture (151 bytes total) fits in a single buffered write during
    // finalization; byte cutoff 0 rejects the very first sink write.
    let source = b"a,b\nc,d\n";
    let error = coseva::index::create(
        source.as_slice(),
        FailingSink::new().fail_after_bytes(0, io::ErrorKind::Other),
        IndexOptions::default(),
    )
    .expect_err("byte cutoff 0 must fail");
    assert!(matches!(error.kind(), ErrorKind::Io(_)));
}

#[test]
fn csv_index_create_fails_at_buffered_byte_cutoff_119() {
    // Small fixture fits in one buffered write; byte cutoff 119 fails after
    // 119 bytes (93 header + 18 block + 8 directory) before the 32-byte trailer.
    let source = b"a,b\nc,d\n";
    let error = coseva::index::create(
        source.as_slice(),
        FailingSink::new().fail_after_bytes(119, io::ErrorKind::Other),
        IndexOptions::default(),
    )
    .expect_err("byte cutoff 119 must fail");
    assert!(matches!(error.kind(), ErrorKind::Io(_)));
}

#[test]
fn csv_index_create_fails_at_buffered_byte_cutoff_135() {
    // Small fixture fits in one buffered write; byte cutoff 135 fails 16 bytes
    // into the 32-byte trailer. Separate per-stage finalization write failures
    // are exercised by `late_index_finalization_preserves_each_io_error`.
    let source = b"a,b\nc,d\n";
    let error = coseva::index::create(
        source.as_slice(),
        FailingSink::new().fail_after_bytes(135, io::ErrorKind::Other),
        IndexOptions::default(),
    )
    .expect_err("byte cutoff 135 must fail");
    assert!(matches!(error.kind(), ErrorKind::Io(_)));
}

#[test]
fn csv_index_create_fails_on_flush() {
    // fail_flush=true: every write succeeds but the final flush() call fails.
    let source = b"a,b\nc,d\n";
    let error = coseva::index::create(
        source.as_slice(),
        FailingSink::new().fail_flush(io::ErrorKind::Other),
        IndexOptions::default(),
    )
    .expect_err("fail_flush must fail");
    assert!(matches!(error.kind(), ErrorKind::Io(_)));
}

#[test]
fn create_fails_midloop_when_bufwriter_flushes_to_failed_writer() {
    // Enough records to overflow the index writer's internal buffer before
    // reaching EOF on the source, so the sink failure interrupts generation
    // while unread input rows remain.
    let mut source = Cursor::new(b"x\n".repeat(20_000));
    let total_bytes = source.get_ref().len() as u64;
    let writer = FailingSink::new().fail_after_bytes(0, io::ErrorKind::Other);
    let err = coseva::index::create(&mut source, writer, IndexOptions::default()).expect_err("exhausted budget must fail");
    assert!(matches!(err.kind(), ErrorKind::Io(_)));
    assert!(
        source.position() < total_bytes,
        "expected unread input rows to remain when sink failed mid-loop (read {} of {} bytes)",
        source.position(),
        total_bytes
    );
}

#[test]
fn parser_at_reader_fails_when_first_source_seek_fails() -> Result<(), Box<dyn StdError>> {
    let source = b"a,1\nb,2\n";
    let index = CsvIndex::build(source, IndexOptions::default())?;
    // NthSeekRW(fail_at=1) as source: the SeekFrom::End(0) call in
    // streaming_parser_at fails immediately.
    let bad_source = FailingSink::with_bytes(source.to_vec()).fail_on_seek(1, io::ErrorKind::Other);
    let error = index
        .parser_at_reader(bad_source, 0)
        .expect_err("first source seek failure must fail");
    assert!(matches!(error.kind(), ErrorKind::Io(_)));
    Ok(())
}

#[test]
fn parser_at_reader_fails_when_second_source_seek_fails() -> Result<(), Box<dyn StdError>> {
    let source = b"a,1\nb,2\n";
    let index = CsvIndex::build(source, IndexOptions::default())?;
    // NthSeekRW(fail_at=2, data=source): seek #1 (End) succeeds and returns
    // the correct length so the SourceMismatch check passes; seek #2 (Start)
    // then fails.
    let bad_source = FailingSink::with_bytes(source.to_vec()).fail_on_seek(2, io::ErrorKind::Other);
    let error = index
        .parser_at_reader(bad_source, 0)
        .expect_err("second source seek failure must fail");
    assert!(matches!(error.kind(), ErrorKind::Io(_)));
    Ok(())
}

#[test]
fn validate_reader_propagates_io_error() -> Result<(), Box<dyn StdError>> {
    let source = b"col,row\n1,2\n";
    let index = CsvIndex::build(source, IndexOptions::default())?;
    // FailingReader::new(Vec::new()).fail_all_reads(io::ErrorKind::Other): io::copy inside validate_identity fails → map_err fires.
    // HashingReader::read propagates the error.
    let error = index
        .validate_reader(FailingReader::new(Vec::new()).fail_all_reads(io::ErrorKind::Other))
        .expect_err("io error in source must fail");
    assert!(matches!(error.kind(), ErrorKind::Io(_)));
    Ok(())
}

#[test]
fn validate_reader_with_liar_read_fails() -> Result<(), Box<dyn StdError>> {
    // FailingReader::new(Vec::new()).overrun()::read returns Ok(buf.len()+1), triggering the sanity check in
    // HashingReader that detects a Read impl violating the contract.
    let source = b"a,b\n";
    let index = CsvIndex::build(source, IndexOptions::default())?;
    let error = index
        .validate_reader(FailingReader::new(Vec::new()).overrun())
        .expect_err("liar reader must fail");
    assert!(matches!(error.kind(), ErrorKind::Io(_)));
    Ok(())
}

#[test]
fn build_fails_when_record_exceeds_limit() {
    // next_line()? or record()? propagates a limit error back through build().
    let options = IndexOptions::new().format(FormatOptions::CSV).limits(Limits::new(4, 8, 8));
    let err = CsvIndex::build(b"ab,cd\n", options).expect_err("limit violation must fail");
    assert_eq!(err.kind(), ErrorKind::RecordTooLarge { limit: 4 });
}

#[test]
#[cfg_attr(
    miri,
    ignore = "filesystem integration runs natively and under cargo careful; in-memory reader and writer tests are the manual Miri targets"
)]
fn build_path_fails_when_record_exceeds_limit() -> Result<(), Box<dyn StdError>> {
    // A limit violation in the streaming parsing loop aborts build_path().
    let dir = create_private_test_directory()?;
    let source_path = dir.join("src.csv");
    let index_path = dir.join("idx.idx");
    fs::write(&source_path, b"ab,cd\n")?;
    let options = IndexOptions::new().format(FormatOptions::CSV).limits(Limits::new(4, 8, 8));
    let err = CsvIndex::build_path(&source_path, &index_path, options).expect_err("limit violation must fail");
    assert_eq!(err.kind(), ErrorKind::RecordTooLarge { limit: 4 });
    let _ = fs::remove_file(&source_path);
    let _ = fs::remove_file(&index_path);
    fs::remove_dir(&dir)?;
    Ok(())
}

#[test]
fn create_fails_when_record_exceeds_limit() {
    // record()? propagates a limit error out of create().
    let options = IndexOptions::new().format(FormatOptions::CSV).limits(Limits::new(4, 8, 8));
    let err = coseva::index::create(Cursor::new(b"ab,cd\n".to_vec()), Cursor::new(Vec::<u8>::new()), options)
        .expect_err("limit violation must fail");
    assert_eq!(err.kind(), ErrorKind::RecordTooLarge { limit: 4 });
}

#[test]
fn build_rejects_a_dialect_with_equal_delimiter_and_quote() {
    // `CsvIndex::build` hands the format straight to `SliceReader::with_options`,
    // which validates the dialect before parsing a single byte.
    let options = IndexOptions::new()
        .format(FormatOptions::CSV.delimiter(b'"'))
        .limits(Limits::DEFAULT);
    let error = CsvIndex::build(b"a,b\n", options).expect_err("an equal delimiter and quote must be rejected");
    assert_eq!(error.kind(), ErrorKind::Configuration);
}

#[test]
#[cfg_attr(
    miri,
    ignore = "filesystem integration runs natively and under cargo careful; in-memory reader and writer tests are the manual Miri targets"
)]
fn build_path_rejects_a_dialect_with_equal_delimiter_and_quote() -> Result<(), Box<dyn StdError>> {
    // Same validation, reached through the streaming file-backed constructor.
    let dir = create_private_test_directory()?;
    let source_path = dir.join("source.csv");
    fs::write(&source_path, b"a,b\n")?;
    let options = IndexOptions::new()
        .format(FormatOptions::CSV.delimiter(b'"'))
        .limits(Limits::DEFAULT);
    let error =
        CsvIndex::build_path(&source_path, dir.join("index.idx"), options).expect_err("an equal delimiter and quote must be rejected");
    assert_eq!(error.kind(), ErrorKind::Configuration);
    fs::remove_dir_all(&dir)?;
    Ok(())
}

#[test]
fn create_rejects_a_dialect_with_equal_delimiter_and_quote() {
    // Same validation again, reached through the constant-memory constructor.
    let options = IndexOptions::new()
        .format(FormatOptions::CSV.delimiter(b'"'))
        .limits(Limits::DEFAULT);
    let error = coseva::index::create(Cursor::new(b"a,b\n".to_vec()), Cursor::new(Vec::<u8>::new()), options)
        .expect_err("an equal delimiter and quote must be rejected");
    assert_eq!(error.kind(), ErrorKind::Configuration);
}

/// For every record in the indexed source, compare the field values returned
/// by a seeked parser against those returned by a plain linear scan.
fn differential_index_vs_linear(source: &[u8], format: FormatOptions) -> Result<(), Box<dyn StdError>> {
    use coseva::config::{Headers, ParseOptions};
    use coseva::stream::adapters::SliceReader;

    let options = IndexOptions::new().format(format).limits(Limits::DEFAULT);
    let index = CsvIndex::build(source, options)?;

    // Collect all records via linear scan
    let mut linear = SliceReader::with_options(source, format, ParseOptions::new().headers(Headers::None))?;
    let mut expected: Vec<Vec<Vec<u8>>> = Vec::new();
    while let Some(mut line) = linear.next_line()? {
        let record = line.record()?;
        expected.push(record.iter().map(<[u8]>::to_vec).collect());
    }

    // Verify each record individually via index
    for (n, expected_fields) in expected.iter().enumerate() {
        let mut parser = index.parser_at(source, n)?;
        let mut line = parser.next_line()?.expect("indexed record must exist");
        let record = line.record()?;
        let got: Vec<Vec<u8>> = record.iter().map(<[u8]>::to_vec).collect();
        assert_eq!(got, *expected_fields, "record {n} via index differs from linear scan");
        assert_eq!(record.index(), n as u64, "record {n} has wrong index counter");
    }
    Ok(())
}

#[test]
fn differential_plain_csv() -> Result<(), Box<dyn StdError>> {
    differential_index_vs_linear(b"a,b,c\n1,2,3\n4,5,6\n7,8,9\n", FormatOptions::CSV)
}

#[test]
fn differential_quoted_fields_with_embedded_newlines() -> Result<(), Box<dyn StdError>> {
    differential_index_vs_linear(b"\"line\none\",b\n\"line\ntwo\",d\nplain,row\n", FormatOptions::CSV)
}

#[test]
fn differential_rfc4180_crlf() -> Result<(), Box<dyn StdError>> {
    differential_index_vs_linear(b"col1,col2\r\nval1,val2\r\nval3,val4\r\n", FormatOptions::RFC4180)
}

#[test]
fn differential_backslash_escape() -> Result<(), Box<dyn StdError>> {
    differential_index_vs_linear(b"a\\,b,c\nnext,row\n", FormatOptions::BACKSLASH_CSV)
}

#[test]
fn differential_mysql_dialect() -> Result<(), Box<dyn StdError>> {
    differential_index_vs_linear(b"hello\tworld\nfoo\tbar\n", FormatOptions::MYSQL)
}

#[test]
fn differential_byte_record_ending() -> Result<(), Box<dyn StdError>> {
    let format = FormatOptions::new().delimiter(b',').record_ending(RecordEnding::Byte(b'|'));
    differential_index_vs_linear(b"a,1|b,2|c,3|", format)
}

#[test]
fn differential_single_record_no_terminator() -> Result<(), Box<dyn StdError>> {
    differential_index_vs_linear(b"solo,field", FormatOptions::CSV)
}

#[test]
fn differential_many_records() -> Result<(), Box<dyn StdError>> {
    let mut source = Vec::new();
    for i in 0..200u32 {
        writeln!(&mut source, "row{i},{i}")?;
    }
    differential_index_vs_linear(&source, FormatOptions::CSV)
}

#[test]
#[cfg_attr(
    miri,
    ignore = "filesystem integration runs natively and under cargo careful; in-memory reader and writer tests are the manual Miri targets"
)]
fn lazy_index_readers_seek_deep_into_a_large_source() -> Result<(), Box<dyn StdError>> {
    // Small sources fit one read, so buffer refills after a seek only show up
    // on an input that is many windows long.
    let mut source = Vec::new();
    let mut expected = Vec::new();
    for record in 0..50_000u32 {
        expected.push(source.len() as u64);
        if record % 7 == 0 {
            writeln!(&mut source, "\"row\n{record}\",{record}")?;
        } else {
            writeln!(&mut source, "row{record},{record}")?;
        }
    }

    let directory = create_private_test_directory()?;
    let source_path = directory.join("large.csv");
    let index_path = directory.join("large.idx");
    fs::write(&source_path, &source)?;
    drop(coseva::index::create_path(&source_path, &index_path, IndexOptions::default())?);

    let mut reader = CsvIndexReader::open(&index_path)?;
    assert_eq!(reader.len(), 50_000);
    let loaded = CsvIndex::load(&index_path)?;
    for record in [0usize, 1, 6, 7, 12_345, 33_333, 49_998, 49_999] {
        assert_eq!(reader.record_offset(record)?, Some(expected[record]));
        assert_eq!(loaded.record_offset(record), Some(expected[record]));

        let mut parser = reader.parser_at_path(&source_path, record)?;
        assert_eq!(parser.location().byte as u64, expected[record]);
        let (first, second, index) = {
            let mut line = parser.next_line()?.expect("missing indexed record");
            let row = line.record()?;
            (row.get(0).map(<[u8]>::to_vec), row.get(1).map(<[u8]>::to_vec), row.index())
        };
        let name = if record % 7 == 0 {
            format!("row\n{record}")
        } else {
            format!("row{record}")
        };
        assert_eq!(first.as_deref(), Some(name.as_bytes()));
        assert_eq!(second.as_deref(), Some(record.to_string().as_bytes()));
        assert_eq!(index, record as u64);
    }

    // The lazily built index is byte-for-byte what an in-memory build saves.
    let materialized = directory.join("materialized.idx");
    CsvIndex::build(&source, IndexOptions::default())?.save(&materialized)?;
    assert_eq!(fs::read(&materialized)?, fs::read(&index_path)?);

    fs::remove_file(materialized)?;
    fs::remove_file(source_path)?;
    fs::remove_file(index_path)?;
    fs::remove_dir(directory)?;
    Ok(())
}

#[test]
#[cfg_attr(
    miri,
    ignore = "filesystem integration runs natively and under cargo careful; in-memory reader and writer tests are the manual Miri targets"
)]
fn indexed_lines_match_a_naive_count_for_every_builder() -> Result<(), Box<dyn StdError>> {
    // Line numbers are counted incrementally from the previously indexed
    // record, so irregular newlines have to agree with a naive prefix count.
    let mut source = Vec::new();
    for record in 0..5_000u32 {
        match record % 5 {
            0 => write!(&mut source, "\"a\nb\nc{record}\",{record}\r\n")?,
            1 => writeln!(&mut source, "plain{record},{record}")?,
            2 => write!(&mut source, "\"quoted,{record}\",{record}\r\n")?,
            3 => writeln!(&mut source, "\"\nlead{record}\",{record}")?,
            _ => writeln!(&mut source, "tail{record},{record}")?,
        }
    }

    let directory = create_private_test_directory()?;
    let source_path = directory.join("lines.csv");
    let index_path = directory.join("lines.idx");
    let streamed_path = directory.join("streamed.idx");
    fs::write(&source_path, &source)?;

    let built = CsvIndex::build(&source, IndexOptions::default())?;
    let streamed = CsvIndex::build_path(&source_path, &streamed_path, IndexOptions::default())?;
    let mut created = CsvIndexReader::open({
        drop(coseva::index::create_path(&source_path, &index_path, IndexOptions::default())?);
        &index_path
    })?;

    assert_eq!(built.len(), 5_000);
    assert_eq!(built, streamed);
    assert_eq!(created.len(), 5_000);

    for record in 0..built.len() {
        let offset = usize::try_from(built.record_offset(record).expect("indexed offset"))?;
        #[expect(
            clippy::naive_bytecount,
            reason = "counting naively is the independent reference the incremental line origin must match"
        )]
        let newlines = source[..offset].iter().filter(|&&byte| byte == b'\n').count();
        let expected = 1 + newlines as u64;
        let offset = offset as u64;
        assert_eq!(built.record_line(record), Some(expected), "record {record}");
        assert_eq!(created.record_offset(record)?, Some(offset));
        assert_eq!(created.record_line(record)?, Some(expected));
    }

    fs::remove_file(source_path)?;
    fs::remove_file(index_path)?;
    fs::remove_file(streamed_path)?;
    fs::remove_dir(directory)?;
    Ok(())
}

/// Drive every reader entry point over `bytes`, reporting whether any panicked.
///
/// The reader parses a binary format that may come from anywhere, so a
/// malformed input must produce an error, never a panic and never a read past
/// the end of the buffer.
fn exercise_reader(bytes: &[u8]) -> Result<(), Box<dyn StdError>> {
    let outcome = std::panic::catch_unwind(|| {
        if let Ok(mut reader) = CsvIndexReader::new(Cursor::new(bytes.to_vec())) {
            for record in [0_usize, 1, 2, 7, usize::MAX] {
                let _ = reader.record_offset(record);
                let _ = reader.location(record);
            }
            let _ = reader.verify();
        }
    });
    if outcome.is_err() {
        return Err("reader panicked on malformed index bytes".into());
    }
    Ok(())
}

#[test]
fn a_truncated_index_never_panics_and_rejects_every_prefix() -> Result<(), Box<dyn StdError>> {
    // Every multi-byte field read must check the remaining length first. A
    // missing check shows up as a panic at exactly the length that cuts that
    // field in half, and every strict prefix must fail validation or opening.
    let bytes = valid_index_bytes(b"a,b\n1,2\n3,4\n5,6\n")?;
    let mut failure = None;
    for length in 0..bytes.len() {
        let prefix = &bytes[..length];
        if let Err(error) = exercise_reader(prefix) {
            failure = Some(format!("length {length}: {error}"));
            break;
        }
        let open_and_verify = CsvIndexReader::new(Cursor::new(prefix.to_vec())).and_then(|mut reader| reader.verify());
        let error = open_and_verify.expect_err("truncated index prefix unexpectedly passed open and verify");
        assert_eq!(
            error.kind(),
            ErrorKind::InvalidIndex,
            "truncated index prefix of length {length} returned unexpected error kind"
        );
    }
    assert!(failure.is_none(), "{}", failure.unwrap_or_default());
    Ok(())
}

#[test]
fn a_corrupted_index_byte_never_panics() -> Result<(), Box<dyn StdError>> {
    // Flipping bits anywhere -- header, payload, or checksum -- must be caught
    // and reported, not trusted into an out-of-bounds read.
    let bytes = valid_index_bytes(b"a,b\n1,2\n3,4\n5,6\n")?;
    let mut failure = None;
    'outer: for position in 0..bytes.len() {
        for mask in [0x01_u8, 0x55, 0x80, 0xFF] {
            let mut corrupted = bytes.clone();
            corrupted[position] ^= mask;
            if let Err(error) = exercise_reader(&corrupted) {
                failure = Some(format!("position {position} mask {mask:#x}: {error}"));
                break 'outer;
            }
        }
    }
    assert!(failure.is_none(), "{}", failure.unwrap_or_default());
    Ok(())
}

#[test]
fn an_index_declaring_a_huge_record_count_never_panics() -> Result<(), Box<dyn StdError>> {
    // Overwriting every 8-byte window with `u64::MAX` exercises attacker-controlled
    // counts and lengths across the reader probes without panicking.
    let bytes = valid_index_bytes(b"a,b\n1,2\n")?;
    let mut results = Vec::new();
    for offset in 0..bytes.len().saturating_sub(8) {
        let mut corrupted = bytes.clone();
        corrupted[offset..offset + 8].copy_from_slice(&u64::MAX.to_le_bytes());
        results.push(exercise_reader(&corrupted).is_ok());
    }
    assert!(results.iter().all(|ok| *ok), "a u64::MAX field caused a panic during reader probes");
    Ok(())
}

/// Assert that `error` points at no position in a CSV source, so its message
/// carries no "CSV error at" prefix.
fn assert_unlocated(error: &coseva::Error) {
    assert!(!error.location().is_known(), "{error:?} claims a CSV position");
    assert!(!error.to_string().starts_with("CSV error at"), "{error}");
}

#[test]
#[cfg_attr(
    miri,
    ignore = "filesystem integration runs natively and under cargo careful; in-memory reader and writer tests are the manual Miri targets"
)]
fn opening_a_missing_index_reports_no_csv_position() -> Result<(), Box<dyn StdError>> {
    let directory = create_private_test_directory()?;
    let missing = directory.path().join("missing.idx");
    assert_unlocated(&CsvIndex::load(&missing).expect_err("no index file"));
    assert_unlocated(&CsvIndexReader::open(&missing).expect_err("no index file"));
    Ok(())
}

#[test]
fn seeking_past_the_last_indexed_record_reports_no_csv_position() -> Result<(), Box<dyn StdError>> {
    let source = b"a,1\nb,2\n";
    let index = CsvIndex::build(source, IndexOptions::default())?;
    let error = index.parser_at(source, 2).expect_err("record 2 does not exist");
    assert_eq!(error.kind(), ErrorKind::RecordOutOfRange { record: 2 });
    assert_unlocated(&error);
    Ok(())
}

#[test]
fn validating_a_changed_source_reports_no_csv_position() -> Result<(), Box<dyn StdError>> {
    let index = CsvIndex::build(b"a,1\nb,2\n", IndexOptions::default())?;
    let error = index.validate_source(b"a,1\nb,3\n").expect_err("one byte changed");
    assert_eq!(error.kind(), ErrorKind::SourceMismatch);
    assert_unlocated(&error);
    Ok(())
}

fn index_bytes(source: &[u8]) -> Vec<u8> {
    coseva::index::create(Cursor::new(source), Cursor::new(Vec::new()), IndexOptions::default())
        .expect("index creation")
        .into_inner()
        .into_inner()
}

#[test]
fn reader_location_accepts_the_last_source_byte() {
    let mut reader = CsvIndexReader::new(Cursor::new(index_bytes(b"\nx"))).expect("valid index");
    assert_eq!(
        reader.location(1).expect("second record starts at final byte"),
        Location {
            byte: 1,
            line: 2,
            record: 1,
            field: 0,
        }
    );
    assert_eq!(reader.record_offset(usize::MAX).expect("out of range"), None);
}

#[test]
fn an_index_reader_reports_its_metadata_and_rejects_each_corrupt_checksum() {
    let data = b"col1,col2\nval1,val2\n";
    let index_buf = Cursor::new(Vec::new());
    let mut reader = coseva::index::create(Cursor::new(data), index_buf, IndexOptions::default()).unwrap();
    assert_eq!(reader.len(), 2);
    assert!(!reader.is_empty());
    assert_eq!(reader.format(), FormatOptions::CSV);
    assert_eq!(reader.limits(), Limits::DEFAULT);
    assert_eq!(reader.source_len(), data.len() as u64);

    assert_eq!(reader.record_offset(0).unwrap(), Some(0));
    assert_eq!(reader.record_line(0).unwrap(), Some(1));
    assert_eq!(reader.record_offset(10).unwrap(), None);
    assert_eq!(reader.record_line(10).unwrap(), None);
    assert_eq!(reader.location(10).unwrap_err().kind(), ErrorKind::RecordOutOfRange { record: 10 });
    reader.validate_reader(Cursor::new(data)).unwrap();
    reader.verify().unwrap();

    // Test parser_at_reader
    let mut p = reader.parser_at_reader(Cursor::new(data), 0).unwrap();
    assert_eq!(p.next_line().unwrap().unwrap().record().unwrap().get_str(0).unwrap(), Some("col1"));

    // Corrupt the entries checksum
    let bytes = reader.into_inner().into_inner();
    let mut bad_entries = bytes.clone();
    let ent_chk_pos = bad_entries.len() - 32;
    bad_entries[ent_chk_pos] ^= 0xFF;
    let mut bad_entries_reader = CsvIndexReader::new(Cursor::new(bad_entries)).unwrap();
    let error = bad_entries_reader.verify().unwrap_err();
    assert_eq!(error.kind(), ErrorKind::InvalidIndex);
    assert!(error.to_string().contains("index entries checksum does not match"), "{error}");

    // Corrupt the header checksum
    let mut bad_header = bytes;
    let hdr_chk_pos = bad_header.len() - 1;
    bad_header[hdr_chk_pos] ^= 0xFF;
    let mut bad_header_reader = CsvIndexReader::new(Cursor::new(bad_header)).unwrap();
    let error = bad_header_reader.verify().unwrap_err();
    assert_eq!(error.kind(), ErrorKind::InvalidIndex);
    assert!(error.to_string().contains("index header checksum does not match"), "{error}");
}

#[derive(Clone, Copy)]
struct SimpleRow {
    a: &'static str,
    b: u32,
}

impl CsvEncode for SimpleRow {
    fn csv_encode<V: coseva::encoding::EncodeVisitor + ?Sized>(&self, visitor: &mut V) -> Result<(), Error> {
        visitor.visit_field(0, "a", self.a.as_bytes())?;
        visitor.visit_field(1, "b", self.b.to_string().as_bytes())?;
        Ok(())
    }
    fn field_names() -> &'static [&'static str] {
        &["a", "b"]
    }
}

#[test]
#[cfg_attr(
    miri,
    ignore = "filesystem integration runs natively and under cargo careful; in-memory reader and writer tests are the manual Miri targets"
)]
fn streamed_indexes_reopen_or_reject_append_mode_header_rewrites() {
    let directory = tempfile::tempdir().unwrap();
    for records in [2, 12_000] {
        let source = b"row,1\n".repeat(records);
        for generate in [false, true] {
            for append in [false, true] {
                let path = directory.path().join(format!("{records}-{generate}-{append}.idx"));
                let file = fs::OpenOptions::new()
                    .create_new(true)
                    .read(true)
                    .write(!append)
                    .append(append)
                    .open(&path)
                    .unwrap();
                let result = if generate {
                    let mut output = Vec::new();
                    let result = coseva::index::generate(
                        &mut output,
                        file,
                        std::iter::repeat_n(SimpleRow { a: "row", b: 1 }, records),
                        IndexOptions::default(),
                        EmitOptions::new().headers(coseva::config::WriteHeaders::None),
                    );
                    assert_eq!(output, source);
                    result
                } else {
                    coseva::index::create(source.as_slice(), file, IndexOptions::default())
                };
                if append && records == 12_000 {
                    assert_eq!(result.unwrap_err().kind(), ErrorKind::Configuration);
                } else {
                    drop(result.unwrap());
                    let mut reopened = CsvIndexReader::open(&path).unwrap();
                    assert_eq!(reopened.len(), records as u64);
                    reopened.verify().unwrap();
                    reopened.validate_reader(source.as_slice()).unwrap();
                }
            }
        }
    }
}

#[test]
fn generation_flushes_at_both_sides_of_the_exact_capacity_boundary() {
    #[derive(Default)]
    struct WriteTrace {
        writes: Vec<usize>,
        bytes: Vec<u8>,
    }

    impl Write for WriteTrace {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            self.writes.push(buf.len());
            self.bytes.extend_from_slice(buf);
            Ok(buf.len())
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    fn generate_at(capacity: usize) -> (Vec<usize>, Vec<u8>, CsvIndexReader<Cursor<Vec<u8>>>) {
        let mut trace = WriteTrace::default();
        let reader = coseva::index::generate(
            &mut trace,
            Cursor::new(Vec::new()),
            [SimpleRow { a: "test", b: 1 }, SimpleRow { a: "test", b: 2 }],
            IndexOptions::default(),
            EmitOptions::new()
                .headers(coseva::config::WriteHeaders::None)
                .output_chunk_size(std::num::NonZeroUsize::new(capacity).expect("non-zero")),
        )
        .expect("generation");
        (trace.writes, trace.bytes, reader)
    }

    for (capacity, expected_writes) in [(7, vec![7, 7]), (8, vec![14])] {
        let (writes, csv, mut reader) = generate_at(capacity);
        assert_eq!(writes, expected_writes, "write boundaries for capacity {capacity}");
        assert_eq!(csv, b"test,1\ntest,2\n", "generated CSV for capacity {capacity}");
        reader.verify().expect("generated index verifies");
        assert_eq!(reader.len(), 2);
        assert_eq!(reader.record_offset(0).unwrap(), Some(0));
        assert_eq!(reader.record_offset(1).unwrap(), Some(7));
        assert_eq!(reader.record_line(0).unwrap(), Some(1));
        assert_eq!(reader.record_line(1).unwrap(), Some(2));
    }
}

#[test]
#[cfg_attr(
    miri,
    ignore = "filesystem integration runs natively and under cargo careful; in-memory reader and writer tests are the manual Miri targets"
)]
fn test_generate_path() {
    let directory = tempfile::tempdir().expect("temporary directory");
    let source_path = directory.path().join("generated.csv");
    let index_path = directory.path().join("generated.idx");

    let rows = [
        SimpleRow { a: "boston", b: 10 },
        SimpleRow { a: "austin", b: 20 },
        SimpleRow { a: "denver", b: 30 },
    ];
    let reader = coseva::index::generate_path(
        &source_path,
        &index_path,
        rows,
        IndexOptions::new()
            .format(FormatOptions::CSV.write_bom(WriteBom::Emit))
            .limits(Limits::DEFAULT),
        EmitOptions::new()
            .output_chunk_size(std::num::NonZeroUsize::new(16).expect("non-zero"))
            .headers(coseva::config::WriteHeaders::Auto),
    )
    .expect("generate_path succeeds");

    assert_eq!(reader.len(), 4);
}

#[test]
fn late_index_finalization_preserves_each_io_error() {
    #[derive(Clone, Copy, Debug)]
    enum FinalizationFailure {
        EntriesChecksum(io::ErrorKind),
        HeaderChecksum(io::ErrorKind),
        Flush(io::ErrorKind),
    }

    struct StageFailIndex {
        inner: Cursor<Vec<u8>>,
        failure: FinalizationFailure,
        checksum_writes: Option<usize>,
    }

    impl std::fmt::Debug for StageFailIndex {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.debug_struct("StageFailIndex")
                .field("failure", &self.failure)
                .field("checksum_writes", &self.checksum_writes)
                .field("buffer_len", &self.inner.get_ref().len())
                .finish()
        }
    }

    impl StageFailIndex {
        fn new(failure: FinalizationFailure) -> Self {
            Self {
                inner: Cursor::new(Vec::new()),
                failure,
                checksum_writes: None,
            }
        }
    }

    impl Read for StageFailIndex {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            self.inner.read(buf)
        }
    }

    impl Write for StageFailIndex {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            if let Some(writes) = &mut self.checksum_writes {
                *writes += 1;
                match (self.failure, *writes) {
                    (FinalizationFailure::EntriesChecksum(kind), 1) | (FinalizationFailure::HeaderChecksum(kind), 2) => {
                        return Err(io::Error::from(kind));
                    }
                    _ => {}
                }
            }
            self.inner.write(buf)
        }

        fn flush(&mut self) -> io::Result<()> {
            match (self.failure, self.checksum_writes.is_some()) {
                (FinalizationFailure::Flush(kind), true) => Err(io::Error::from(kind)),
                _ => Ok(()),
            }
        }
    }

    impl Seek for StageFailIndex {
        fn seek(&mut self, pos: SeekFrom) -> io::Result<u64> {
            let offset = self.inner.seek(pos)?;
            if offset > 0 && offset == self.inner.get_ref().len() as u64 {
                self.checksum_writes.get_or_insert(0);
            }
            Ok(offset)
        }
    }

    let rows = || (0..4_000).map(|i| SimpleRow { a: "row", b: i });
    for failure in [
        FinalizationFailure::EntriesChecksum(io::ErrorKind::BrokenPipe),
        FinalizationFailure::HeaderChecksum(io::ErrorKind::PermissionDenied),
    ] {
        let kind = match failure {
            FinalizationFailure::EntriesChecksum(kind) | FinalizationFailure::HeaderChecksum(kind) | FinalizationFailure::Flush(kind) => {
                kind
            }
        };
        let error = coseva::index::generate(
            Vec::new(),
            StageFailIndex::new(failure),
            rows(),
            IndexOptions::default(),
            EmitOptions::new(),
        )
        .expect_err("the selected checksum write must fail");
        assert_eq!(error.kind(), ErrorKind::Io(kind));
    }

    let kind = io::ErrorKind::Interrupted;
    let error = coseva::index::generate(
        Vec::new(),
        StageFailIndex::new(FinalizationFailure::Flush(kind)),
        rows(),
        IndexOptions::default(),
        EmitOptions::new(),
    )
    .expect_err("the final index flush must fail");
    assert_eq!(error.kind(), ErrorKind::Io(kind));
}

#[cfg(unix)]
#[test]
#[cfg_attr(
    miri,
    ignore = "filesystem integration runs natively and under cargo careful; in-memory reader and writer tests are the manual Miri targets"
)]
fn directory_only_destinations_never_replace_or_create_the_shortened_file() {
    let index = CsvIndex::build(b"city\nBoston\n", IndexOptions::default()).unwrap();
    let directory = tempfile::tempdir().unwrap();
    let target = directory.path().join("file");
    let other = directory.path().join("other");
    for existing in [false, true] {
        if existing {
            fs::write(&target, b"original").unwrap();
        }
        for suffix in ["/", "/."] {
            let invalid = directory.path().join(format!("file{suffix}"));
            assert_eq!(index.save(&invalid).unwrap_err().kind(), ErrorKind::Io(io::ErrorKind::InvalidInput));
            for (source, destination) in [(&invalid, &other), (&other, &invalid)] {
                let error = coseva::index::generate_path(
                    source,
                    destination,
                    [SimpleRow { a: "row", b: 1 }],
                    IndexOptions::default(),
                    EmitOptions::new(),
                )
                .unwrap_err();
                assert_eq!(error.kind(), ErrorKind::Io(io::ErrorKind::InvalidInput));
            }
            assert!(!other.exists());
            if existing {
                assert_eq!(fs::read(&target).unwrap(), b"original");
            } else {
                assert!(!target.exists());
            }
        }
    }
    index.save(&target).unwrap();
    assert_eq!(CsvIndex::load(&target).unwrap(), index);
}

#[test]
fn binding_verifies_an_index_and_can_return_the_unchanged_source() {
    let source = b"first\nsecond\n";
    for corrupt in [false, true] {
        let mut bytes = coseva::index::create(Cursor::new(source), Cursor::new(Vec::new()), IndexOptions::default())
            .expect("index creation")
            .into_inner()
            .into_inner();
        if corrupt {
            let last = bytes.len() - 1;
            bytes[last] ^= 0x80;
        }
        let mut reader = CsvIndexReader::new(Cursor::new(bytes)).expect("index header");
        let result = reader.bind_reader(Cursor::new(source.to_vec()));
        if corrupt {
            let error = result.expect_err("binding must verify checksums");
            assert_eq!(error.kind(), ErrorKind::InvalidIndex);
            assert!(error.to_string().contains("index header checksum does not match"));
        } else {
            let mut bound = result.expect("valid binding");
            let parser = bound.parser_at(1).expect("seek second record");
            let mut line = parser.next_line().expect("parse").expect("second record");
            assert_eq!(line.record().expect("fields").get(0), Some(b"second".as_slice()));
            assert_eq!(bound.into_inner().into_inner(), source);
        }
    }
}

#[test]
#[cfg_attr(
    miri,
    ignore = "filesystem integration runs natively and under cargo careful; in-memory reader and writer tests are the manual Miri targets"
)]
fn failed_path_rebuilds_preserve_the_old_index_and_remove_partial_replacements() {
    let directory = tempfile::tempdir().unwrap();
    let source_path = directory.path().join("source.csv");
    let target = directory.path().join("index.idx");
    let mut source = b"a,b\n".repeat(900);
    source.extend_from_slice(b"\"unterminated");
    fs::write(&source_path, source).unwrap();
    for streaming in [false, true] {
        fs::write(&target, b"previous usable index").unwrap();
        let error = if streaming {
            coseva::index::create_path(&source_path, &target, IndexOptions::default())
                .err()
                .unwrap()
        } else {
            CsvIndex::build_path(&source_path, &target, IndexOptions::default()).unwrap_err()
        };
        assert_eq!(error.kind(), ErrorKind::UnterminatedQuotedField);
        assert_eq!(fs::read(&target).unwrap(), b"previous usable index");
        assert_eq!(fs::read_dir(directory.path()).unwrap().count(), 2);
    }
}

#[test]
#[cfg_attr(
    miri,
    ignore = "filesystem integration runs natively and under cargo careful; in-memory reader and writer tests are the manual Miri targets"
)]
fn generate_path_truncates_preexisting_long_index() {
    #[derive(Clone, Copy)]
    struct SimpleRow {
        a: &'static str,
        b: u32,
    }

    impl CsvEncode for SimpleRow {
        fn csv_encode<V: coseva::encoding::EncodeVisitor + ?Sized>(&self, visitor: &mut V) -> Result<(), Error> {
            visitor.visit_field(0, "a", self.a.as_bytes())?;
            visitor.visit_field(1, "b", self.b.to_string().as_bytes())
        }

        fn field_names() -> &'static [&'static str] {
            &["a", "b"]
        }
    }

    let directory = tempfile::tempdir().expect("temporary directory");
    let source_path = directory.path().join("generated.csv");
    let index_path = directory.path().join("generated.idx");
    fs::write(&index_path, vec![0xAA; 4096]).expect("preexisting long index");
    let mut reader = coseva::index::generate_path(
        &source_path,
        &index_path,
        [SimpleRow { a: "x", b: 1 }],
        IndexOptions::default(),
        EmitOptions::new(),
    )
    .expect("generation truncates the previous index");
    assert_eq!(reader.len(), 2);
    reader.verify().expect("truncated index is valid");

    let mut expected_csv = Vec::new();
    let expected_index = coseva::index::generate(
        &mut expected_csv,
        Cursor::new(Vec::new()),
        [SimpleRow { a: "x", b: 1 }],
        IndexOptions::default(),
        EmitOptions::new(),
    )
    .expect("in-memory generation")
    .into_inner()
    .into_inner();
    assert_eq!(fs::read(&source_path).expect("read generated csv"), expected_csv);
    assert_eq!(fs::read(&index_path).expect("read generated index"), expected_index);
}

#[test]
#[cfg_attr(
    miri,
    ignore = "filesystem integration runs natively and under cargo careful; in-memory reader and writer tests are the manual Miri targets"
)]
fn path_generation_preserves_source_creation_generation_and_commit_failures() {
    struct Row(&'static str);

    impl CsvEncode for Row {
        fn csv_encode<V: coseva::encoding::EncodeVisitor + ?Sized>(&self, visitor: &mut V) -> Result<(), Error> {
            visitor.visit_field(0, "value", self.0.as_bytes())
        }

        fn field_names() -> &'static [&'static str] {
            &["value"]
        }
    }

    let directory = tempfile::tempdir().unwrap();
    let source = directory.path().join("source.csv");
    let index = directory.path().join("index.idx");
    fs::write(&index, b"existing index").unwrap();
    let error = coseva::index::generate_path(directory.path(), &index, [Row("x")], IndexOptions::default(), EmitOptions::new())
        .err()
        .unwrap();
    assert_eq!(error.kind(), ErrorKind::Io(io::ErrorKind::IsADirectory));
    assert_eq!(fs::read(&index).unwrap(), b"existing index");
    let error = coseva::index::generate_path(
        &source,
        &index,
        [Row("x")],
        IndexOptions::default(),
        EmitOptions::new().field_count(coseva::config::FieldCount::Exact(0)),
    )
    .err()
    .unwrap();
    assert_eq!(error.kind(), ErrorKind::FieldCountMismatch { expected: 0, actual: 1 });
    assert_eq!(fs::read(&index).unwrap(), b"existing index");
    assert!(!source.exists());
    fs::remove_file(&index).unwrap();
    fs::create_dir(&index).unwrap();
    fs::write(&source, b"existing source").unwrap();
    let error = coseva::index::generate_path(&source, &index, [Row("x")], IndexOptions::default(), EmitOptions::new())
        .err()
        .unwrap();
    assert_eq!(error.kind(), ErrorKind::Io(io::ErrorKind::IsADirectory));
    assert_eq!(fs::read(&source).unwrap(), b"existing source");
    assert!(index.is_dir());
    assert_eq!(fs::read_dir(directory.path()).unwrap().count(), 2);
}

#[test]
#[cfg_attr(
    miri,
    ignore = "filesystem integration runs natively and under cargo careful; in-memory reader and writer tests are the manual Miri targets"
)]
fn file_builds_preserve_nonplain_headerless_records_and_their_physical_lines() {
    let directory = tempfile::tempdir().unwrap();
    let source = directory.path().join("input.csv");
    let target = directory.path().join("input.idx");
    fs::write(&source, b"#ignored\nfirst\n\"multi\nline\"\nlast\n").unwrap();
    let options = IndexOptions::new().format(FormatOptions::CSV.comment(Some(b'#')));
    let index = CsvIndex::build_path(&source, &target, options).unwrap();
    let positions: Vec<_> = (0..index.len())
        .map(|record| {
            (
                index.record_offset(record).expect("offset"),
                index.record_line(record).expect("line"),
            )
        })
        .collect();
    assert_eq!(positions, [(9, 2), (15, 3), (28, 5)]);
    assert_eq!(CsvIndex::load(&target).unwrap(), index);
}

#[test]
#[cfg_attr(
    miri,
    ignore = "filesystem integration runs natively and under cargo careful; in-memory reader and writer tests are the manual Miri targets"
)]
fn atomic_creation_reports_commit_errors_and_removes_its_temporary_file() {
    let directory = tempfile::tempdir().unwrap();
    let source = directory.path().join("source.csv");
    fs::write(&source, b"row\n").unwrap();
    let target = directory.path().join("occupied-directory");
    fs::create_dir(&target).unwrap();
    let error = coseva::index::create_path(&source, &target, IndexOptions::default()).err().unwrap();
    assert!(matches!(error.kind(), ErrorKind::Io(_)));
    assert!(error.into_io_error().is_some());
    assert!(target.is_dir());
    assert_eq!(fs::read_dir(directory.path()).unwrap().count(), 2);
}

#[test]
#[cfg_attr(
    miri,
    ignore = "filesystem integration runs natively and under cargo careful; in-memory reader and writer tests are the manual Miri targets"
)]
fn create_path_and_build_path_reject_aliased_source_and_index_paths() {
    let directory = tempfile::tempdir().unwrap();
    let source = directory.path().join("source.csv");
    let hardlink = directory.path().join("source-hardlink.idx");
    let original = b"city,population\nBoston,650706\nDenver,715522\n";
    fs::write(&source, original).unwrap();
    fs::hard_link(&source, &hardlink).unwrap();

    let (pairs, expected_entries) = {
        let mut pairs = vec![
            (source.clone(), source.clone()),
            (directory.path().join("./source.csv"), source.clone()),
            (source.clone(), directory.path().join("./source.csv")),
            (source.clone(), hardlink),
        ];
        #[cfg(unix)]
        let expected_entries = {
            use std::os::unix::fs::symlink;

            let link_to_source = directory.path().join("link.idx");
            symlink(&source, &link_to_source).unwrap();
            pairs.push((source.clone(), link_to_source.clone()));
            pairs.push((link_to_source, source.clone()));
            3
        };
        #[cfg(not(unix))]
        let expected_entries = {
            let _ = &mut pairs;
            2
        };
        (pairs, expected_entries)
    };

    for (src, idx) in &pairs {
        let build_err = CsvIndex::build_path(src, idx, IndexOptions::default()).unwrap_err();
        assert_eq!(build_err.kind(), ErrorKind::Configuration);
        assert_eq!(build_err.to_string(), "source and index paths must name distinct files");

        let create_err = coseva::index::create_path(src, idx, IndexOptions::default()).err().unwrap();
        assert_eq!(create_err.kind(), ErrorKind::Configuration);
        assert_eq!(create_err.to_string(), "source and index paths must name distinct files");

        assert_eq!(fs::read(&source).unwrap(), original);
        assert_eq!(fs::read_dir(directory.path()).unwrap().count(), expected_entries);
    }
}

#[test]
#[cfg_attr(
    miri,
    ignore = "filesystem integration runs natively and under cargo careful; in-memory reader and writer tests are the manual Miri targets"
)]
fn generate_path_binds_destinations_once_and_rejects_aliased_paths() {
    struct Row(&'static str);

    impl CsvEncode for Row {
        fn csv_encode<V: coseva::encoding::EncodeVisitor + ?Sized>(&self, visitor: &mut V) -> Result<(), Error> {
            visitor.visit_field(0, "value", self.0.as_bytes())
        }

        fn field_names() -> &'static [&'static str] {
            &["value"]
        }
    }

    let directory = tempfile::tempdir().unwrap();
    let source = directory.path().join("data.csv");
    fs::write(&source, b"preserved\n").unwrap();

    for (src, idx) in [
        (source.clone(), source.clone()),
        (directory.path().join("./data.csv"), source.clone()),
    ] {
        let error = coseva::index::generate_path(&src, &idx, [Row("x")], IndexOptions::default(), EmitOptions::new())
            .err()
            .unwrap();
        assert_eq!(error.kind(), ErrorKind::Configuration);
        assert_eq!(error.to_string(), "source and index paths must name distinct files");
        assert_eq!(fs::read(&source).unwrap(), b"preserved\n");
        assert_eq!(fs::read_dir(directory.path()).unwrap().count(), 1);
    }

    #[cfg(unix)]
    {
        use std::os::unix::fs::symlink;

        let link_to_source = directory.path().join("alias.idx");
        symlink(&source, &link_to_source).unwrap();
        let error = coseva::index::generate_path(&source, &link_to_source, [Row("x")], IndexOptions::default(), EmitOptions::new())
            .err()
            .unwrap();
        assert_eq!(error.kind(), ErrorKind::Configuration);
        assert_eq!(fs::read(&source).unwrap(), b"preserved\n");

        let dir_a = directory.path().join("a");
        let dir_b = directory.path().join("b");
        let active = directory.path().join("active");
        fs::create_dir(&dir_a).unwrap();
        fs::create_dir(&dir_b).unwrap();
        symlink(&dir_a, &active).unwrap();

        let mut moved = false;
        let rows = ["first", "second"].into_iter().map(|value| {
            if !moved {
                moved = true;
                fs::remove_file(&active).unwrap();
                symlink(&dir_b, &active).unwrap();
            }
            Row(value)
        });
        let mut reader = coseva::index::generate_path(
            active.join("generated.csv"),
            active.join("generated.idx"),
            rows,
            IndexOptions::default(),
            EmitOptions::new(),
        )
        .unwrap();
        reader.verify().unwrap();
        assert_eq!(fs::read(dir_a.join("generated.csv")).unwrap(), b"value\nfirst\nsecond\n");
        assert_eq!(reader.len(), 3);
        assert_eq!(fs::read_dir(&dir_b).unwrap().count(), 0);
    }
}

#[test]
fn bound_source_seek_parser_reuses_slice_reader_across_seeks() {
    let source = b"city,note\nBoston,\"line1\nline2\"\nDenver,plain\nAustin,\"multi\nline\"\n";
    let index = CsvIndex::build(source, IndexOptions::default()).unwrap();
    let bound = index.bind(source).unwrap();
    let mut parser = bound.parser_at(0).unwrap();

    for record in [3, 1, 2, 0, 3] {
        bound.seek_parser(&mut parser, record).unwrap();
        let reused = parser.byte_records().next().unwrap().unwrap();
        let fresh = bound.parser_at(record).unwrap().byte_records().next().unwrap().unwrap();
        assert_eq!(reused, fresh);
    }
    let error = bound.seek_parser(&mut parser, index.len()).unwrap_err();
    assert_eq!(error.kind(), ErrorKind::RecordOutOfRange { record: index.len() });
}
