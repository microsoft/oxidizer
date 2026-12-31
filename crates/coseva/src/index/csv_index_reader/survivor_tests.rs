// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use std::cell::Cell;
use std::io;
use std::rc::Rc;

use super::super::entry_writer::save_index_to;
use super::super::format::{INDEX_TRUNCATED, RECORD_OFFSET_NOT_USIZE, encode_header};
use super::super::positions::Positions;
use super::*;
use crate::index::CsvIndex;
use crate::index::test_support::SparseSource;

#[derive(Clone, Copy, Default)]
struct Faults {
    read_at: Option<u64>,
    seek_at: Option<u64>,
    all: bool,
}

struct FallibleReader {
    inner: io::Cursor<Vec<u8>>,
    faults: Rc<Cell<Faults>>,
    seeks: Vec<SeekFrom>,
}

impl FallibleReader {
    fn new(bytes: Vec<u8>) -> Self {
        Self {
            inner: io::Cursor::new(bytes),
            faults: Rc::new(Cell::new(Faults::default())),
            seeks: Vec::new(),
        }
    }
}

impl Read for FallibleReader {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let faults = self.faults.get();
        if faults.all || faults.read_at == Some(self.inner.position()) {
            return Err(io::Error::new(io::ErrorKind::PermissionDenied, "index read failed"));
        }
        self.inner.read(buf)
    }
}

impl Seek for FallibleReader {
    fn seek(&mut self, pos: SeekFrom) -> io::Result<u64> {
        self.seeks.push(pos);
        let faults = self.faults.get();
        if faults.all || matches!(pos, SeekFrom::Start(at) if faults.seek_at == Some(at)) {
            return Err(io::Error::new(io::ErrorKind::PermissionDenied, "seek failed"));
        }
        self.inner.seek(pos)
    }
}

fn reader() -> CsvIndexReader<FallibleReader> {
    let mut bytes = Vec::new();
    CsvIndex::build(b"a\nb\nc\n", IndexOptions::default())
        .unwrap()
        .save_to(&mut bytes)
        .unwrap();
    CsvIndexReader::new(FallibleReader::new(bytes)).unwrap()
}

fn assert_io_failure(error: Error, message: &str) {
    assert_eq!(error.kind(), ErrorKind::Io(io::ErrorKind::PermissionDenied));
    assert_eq!(error.into_io_error().unwrap().to_string(), message);
}

#[test]
fn random_lookups_propagate_directory_header_and_entry_io_failures() {
    for read in [false, true] {
        for stage in 0..3 {
            let mut reader = reader();
            let position = match stage {
                0 => FIXED_HEADER_BYTES as u64 + reader.layout.blocks_len,
                1 => FIXED_HEADER_BYTES as u64,
                _ => (FIXED_HEADER_BYTES + BLOCK_HEADER_BYTES + 1) as u64,
            };
            reader.index.faults.set(if read {
                Faults {
                    read_at: Some(position),
                    ..Faults::default()
                }
            } else {
                Faults {
                    seek_at: Some(position),
                    ..Faults::default()
                }
            });
            let error = reader.record_line(2).unwrap_err();
            assert_io_failure(error, if read { "index read failed" } else { "seek failed" });
        }
    }
}

#[test]
fn bound_lookups_propagate_block_reads_and_seeks_without_advancing_the_source() {
    for read in [false, true] {
        for stage in 0..if read { 3 } else { 2 } {
            let mut reader = reader();
            let mut bound = reader.bind_reader(io::Cursor::new(b"a\nb\nc\n")).unwrap();
            let position = match stage {
                0 => FIXED_HEADER_BYTES as u64 + bound.reader.layout.blocks_len,
                1 => FIXED_HEADER_BYTES as u64,
                _ => (FIXED_HEADER_BYTES + BLOCK_HEADER_BYTES) as u64,
            };
            bound.reader.index.faults.set(if read {
                Faults {
                    read_at: Some(position),
                    ..Faults::default()
                }
            } else {
                Faults {
                    seek_at: Some(position),
                    ..Faults::default()
                }
            });
            let before = bound.parser.location();
            let error = bound.parser_at(2).err().unwrap();
            assert_io_failure(error, if read { "index read failed" } else { "seek failed" });
            assert_eq!(bound.parser.location(), before);
        }
    }
}

#[test]
fn bound_lookups_reuse_a_cached_block_but_refresh_at_the_next_boundary() {
    let source = b"x\n".repeat(130);
    let mut bytes = Vec::new();
    CsvIndex::build(&source, IndexOptions::default())
        .unwrap()
        .save_to(&mut bytes)
        .unwrap();
    let mut reader = CsvIndexReader::new(FallibleReader::new(bytes)).unwrap();
    let mut bound = reader.bind_reader(io::Cursor::new(source)).unwrap();
    for (first, last) in [(0, 63), (64, 127), (128, 129)] {
        assert_eq!(bound.parser_at(first).unwrap().location().byte, first * 2);
        bound.reader.index.faults.set(Faults {
            all: true,
            ..Faults::default()
        });
        assert_eq!(bound.parser_at(last).unwrap().location().byte, last * 2);
        bound.reader.index.faults.set(Faults::default());
    }
}

#[test]
fn source_seek_failures_are_reported_by_bound_lookups() {
    let mut reader = reader();
    let source = FallibleReader::new(b"a\nb\nc\n".to_vec());
    let faults = Rc::clone(&source.faults);
    let mut bound = reader.bind_reader(source).unwrap();
    faults.set(Faults {
        seek_at: Some(4),
        ..Faults::default()
    });
    assert_io_failure(bound.parser_at(2).err().unwrap(), "seek failed");
}

#[test]
fn changed_blocks_report_overflow_truncation_and_invalid_first_lines() {
    let mut overflowing = reader();
    overflowing.index.inner.get_mut()[FIXED_HEADER_BYTES..FIXED_HEADER_BYTES + 8].copy_from_slice(&u64::MAX.to_le_bytes());
    let error = overflowing.record_line(2).unwrap_err();
    assert_eq!(error.kind(), ErrorKind::InvalidIndex);
    assert_eq!(error.to_string(), "record position overflows");

    let mut truncated = reader();
    truncated
        .index
        .inner
        .get_mut()
        .truncate(FIXED_HEADER_BYTES + BLOCK_HEADER_BYTES + 1);
    let error = truncated.record_line(2).unwrap_err();
    assert_eq!(error.kind(), ErrorKind::InvalidIndex);
    assert_eq!(error.to_string(), INDEX_TRUNCATED);

    let mut reader = reader();
    let mut bound = reader.bind_reader(io::Cursor::new(b"a\nb\nc\n")).unwrap();
    bound.reader.index.inner.get_mut()[FIXED_HEADER_BYTES + 8..FIXED_HEADER_BYTES + 16].copy_from_slice(&0u64.to_le_bytes());
    assert_eq!(bound.parser_at(0).err().unwrap().kind(), ErrorKind::InvalidIndex);
}

#[test]
fn bound_backward_and_forward_seeks_restore_multiline_locations_and_contents() {
    let rows = (0..131).map(|record| format!("{record},\"first\nsecond\"\n")).collect::<Vec<_>>();
    let source = rows.concat().into_bytes();
    let mut offsets = Vec::new();
    let mut offset = 0;
    for row in &rows {
        offsets.push(offset);
        offset += row.len();
    }
    let mut bytes = Vec::new();
    CsvIndex::build(&source, IndexOptions::default())
        .unwrap()
        .save_to(&mut bytes)
        .unwrap();
    let mut reader = CsvIndexReader::new(io::Cursor::new(bytes)).unwrap();
    let mut bound = reader.bind_reader(io::Cursor::new(source)).unwrap();
    for record in [130, 0, 63, 64, 65, 127, 128, 1, 64, 0] {
        let parser = bound.parser_at(record).unwrap();
        let location = parser.location();
        assert_eq!(location.byte, offsets[record]);
        assert_eq!(location.line, record as u64 * 2 + 1);
        assert_eq!(location.record, record as u64);
        let mut line = parser.next_line().unwrap().unwrap();
        let row = line.record().unwrap();
        assert_eq!(row.index(), record as u64);
        assert_eq!(row.get_str(0).unwrap().unwrap(), record.to_string());
        assert_eq!(row.get_str(1).unwrap(), Some("first\nsecond"));
    }
}

#[test]
fn rejected_bound_record_numbers_leave_the_parser_and_cached_block_usable() {
    let source = b"x\n".repeat(65);
    let mut bytes = Vec::new();
    CsvIndex::build(&source, IndexOptions::default())
        .unwrap()
        .save_to(&mut bytes)
        .unwrap();
    let mut reader = CsvIndexReader::new(io::Cursor::new(bytes)).unwrap();
    let mut bound = reader.bind_reader(io::Cursor::new(source)).unwrap();
    bound.parser_at(64).unwrap().next_line().unwrap().unwrap();
    let before = bound.parser.location();
    for record in [65, 66, usize::MAX] {
        let error = bound.parser_at(record).err().unwrap();
        assert_eq!(error.kind(), ErrorKind::RecordOutOfRange { record });
        assert_eq!(bound.parser.location(), before);
    }
    let parser = bound.parser_at(64).unwrap();
    let mut line = parser.next_line().unwrap().unwrap();
    let row = line.record().unwrap();
    assert_eq!(row.index(), 64);
    assert_eq!(row.get_str(0).unwrap(), Some("x"));
}

#[test]
fn verification_propagates_the_seek_back_to_the_header() {
    let mut reader = reader();
    reader.index.faults.set(Faults {
        seek_at: Some(0),
        ..Faults::default()
    });
    assert_io_failure(reader.verify().unwrap_err(), "seek failed");
    assert!(!reader.verified);
}

#[test]
fn verification_rejects_a_changed_layout_even_with_an_unchanged_header() {
    let mut reader = reader();
    let directory = FIXED_HEADER_BYTES + usize::try_from(reader.layout.blocks_len).unwrap();
    reader.index.inner.get_mut().insert(directory, 0);
    let error = reader.verify().unwrap_err();
    assert_eq!(error.kind(), ErrorKind::InvalidIndex);
    assert_eq!(error.to_string(), INDEX_CHANGED);
}

#[test]
fn binding_preserves_source_length_and_source_seek_errors() {
    let mut reader = reader();
    let error = reader.bind_reader(io::Cursor::new(b"short")).err().unwrap();
    assert_eq!(error.kind(), ErrorKind::SourceMismatch);
    let source = FallibleReader::new(b"a\nb\nc\n".to_vec());
    source.faults.set(Faults {
        all: true,
        ..Faults::default()
    });
    assert_io_failure(reader.bind_reader(source).err().unwrap(), "seek failed");
}

#[test]
fn narrow_bound_locations_propagate_before_moving_the_source_parser() {
    let source = b"x\n".repeat(130);
    let mut bytes = Vec::new();
    CsvIndex::build(&source, IndexOptions::default())
        .unwrap()
        .save_to(&mut bytes)
        .unwrap();
    let mut index = CsvIndexReader::new(io::Cursor::new(bytes)).unwrap();
    let mut bound = index.bind_reader(io::Cursor::new(source)).unwrap();
    let before = bound.parser.location();
    let error = bound.parser_at_as::<u8>(128).err().unwrap();
    assert_eq!(error.kind(), ErrorKind::InvalidIndex);
    assert_eq!(error.to_string(), RECORD_OFFSET_NOT_USIZE);
    assert_eq!(bound.parser.location(), before);
}

#[test]
fn initial_last_block_validation_propagates_directory_read_and_seek_errors() {
    let index = CsvIndex::build(b"a\nb\nc\n", IndexOptions::default()).unwrap();
    let mut bytes = Vec::new();
    index.save_to(&mut bytes).unwrap();
    let layout = Layout::of(index.len() as u64, bytes.len() as u64).unwrap();
    let directory = FIXED_HEADER_BYTES as u64 + layout.blocks_len;
    for read in [false, true] {
        let source = FallibleReader::new(bytes.clone());
        source.faults.set(if read {
            Faults {
                read_at: Some(directory),
                ..Faults::default()
            }
        } else {
            Faults {
                seek_at: Some(directory),
                ..Faults::default()
            }
        });
        assert_io_failure(
            CsvIndexReader::new(source).err().unwrap(),
            if read { "index read failed" } else { "seek failed" },
        );
    }
}

#[test]
fn the_first_delta_reuses_the_cursor_left_by_reading_its_block_header() {
    let mut reader = reader();
    let directory = FIXED_HEADER_BYTES as u64 + reader.layout.blocks_len;
    for record in [0, 1, 2] {
        reader.index.seeks.clear();
        assert_eq!(reader.record_line(record).unwrap(), Some(record as u64 + 1));
        let mut expected = vec![SeekFrom::Start(directory), SeekFrom::Start(FIXED_HEADER_BYTES as u64)];
        if record > 1 {
            expected.push(SeekFrom::Start((FIXED_HEADER_BYTES + BLOCK_HEADER_BYTES + record - 1) as u64));
        }
        assert_eq!(reader.index.seeks, expected);
    }
    assert!(!reader.verified);
}

#[test]
fn binding_an_already_verified_index_does_not_read_it_again() {
    let mut reader = reader();
    reader.verify().unwrap();
    reader.index.faults.set(Faults {
        all: true,
        ..Faults::default()
    });
    drop(reader.bind_reader(io::Cursor::new(b"a\nb\nc\n")).unwrap());
}

#[test]
fn changed_directories_are_rejected_before_bound_or_terminal_block_reads() {
    for terminal in [false, true] {
        let mut reader = reader();
        reader.verify().unwrap();
        let directory = FIXED_HEADER_BYTES + usize::try_from(reader.layout.blocks_len).unwrap();
        reader.index.inner.get_mut()[directory..directory + DIRECTORY_ENTRY_BYTES].copy_from_slice(&u64::MAX.to_le_bytes());
        let error = if terminal {
            reader.check_blocks_end().unwrap_err()
        } else {
            reader
                .bind_reader(io::Cursor::new(b"a\nb\nc\n"))
                .unwrap()
                .parser_at(0)
                .err()
                .unwrap()
        };
        assert_eq!(error.kind(), ErrorKind::InvalidIndex);
        assert_eq!(
            error.to_string(),
            if terminal {
                LOCATION_TABLE_LENGTH_MISMATCH
            } else {
                INDEX_DIRECTORY_MISMATCH
            }
        );
    }
}

fn wide_index(records: usize) -> (Vec<u8>, u64) {
    let step = 1u64 << 33;
    let positions = (0..records)
        .map(|record| (record as u64 * step, record as u64 * step + 1))
        .collect::<Positions>();
    let source_len = records as u64 * step + 1;
    let header = encode_header(source_len, [0; HASH_BYTES], FormatOptions::CSV, Limits::DEFAULT, records as u64);
    let mut bytes = Vec::new();
    save_index_to(&mut bytes, &header, &positions).unwrap();
    (bytes, source_len)
}

#[cfg(target_pointer_width = "64")]
#[test]
fn maximum_width_cached_and_random_entries_preserve_the_last_record_of_a_full_block() {
    for records in [64, 65] {
        let (bytes, source_len) = wide_index(records);
        let mut reader = CsvIndexReader::new(io::Cursor::new(bytes)).unwrap();
        reader.verify().unwrap();
        for record in [0, 1, 63, records - 1] {
            assert_eq!(reader.record_offset(record).unwrap(), Some((record as u64) << 33));
            assert_eq!(reader.record_line(record).unwrap(), Some(((record as u64) << 33) + 1));
        }
        let mut bound = reader.bind_reader(SparseSource::new(source_len)).unwrap();
        for record in [63, 1, records - 1, 0] {
            let location = bound.parser_at(record).unwrap().location();
            assert_eq!(location.byte, record << 33);
            assert_eq!(location.line, ((record as u64) << 33) + 1);
            assert_eq!(location.record, record as u64);
        }
    }
}

#[cfg(target_pointer_width = "32")]
#[test]
fn wide_offsets_remain_readable_but_cannot_be_narrowed_to_a_parser_location() {
    let (bytes, source_len) = wide_index(2);
    let mut reader = CsvIndexReader::new(io::Cursor::new(bytes)).unwrap();
    assert_eq!(reader.record_offset(1).unwrap(), Some(1u64 << 33));
    let mut bound = reader.bind_reader(SparseSource::new(source_len)).unwrap();
    let error = bound.parser_at(1).err().unwrap();
    assert_eq!(error.kind(), ErrorKind::InvalidIndex);
    assert_eq!(error.to_string(), RECORD_OFFSET_NOT_USIZE);
}
