// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use core::{array, iter};
use std::fs;

use super::*;
use crate::index::block::take_pending_position_copies;
use crate::index::positions::take_builder_reservation;

/// Matches `CHUNK_BYTES` in `visit_stream_positions_with_offset`.
const STREAM_CHUNK_BYTES: usize = 1536;
/// Byte width of the `b"x\n"` probe row used by stream-refill tests.
const SHORT_ROW_BYTES: usize = 2;
/// `b"x\n"` records that fill one initial stream chunk before rebasing begins.
const SHORT_ROWS_PER_CHUNK: usize = STREAM_CHUNK_BYTES / SHORT_ROW_BYTES;

/// 1024 records whose sampled width sits on the 2-byte/4-byte delta boundary.
///
/// The first 1023 records are 1041 bytes each and the final record omits one
/// byte so `source.len() / 1024 == 1040` (`63 * 1040 <= u16::MAX`, selecting
/// 2-byte deltas) while one additional byte would average 1041 (`63 * 1041 >
/// u16::MAX`, crossing into 4-byte deltas).
fn reservation_boundary_source() -> Vec<u8> {
    let mut source = vec![b'x'; 1024 * 1041 - 1];
    for record in 0..1023 {
        source[(record + 1) * 1041 - 1] = b'\n';
    }
    *source.last_mut().unwrap() = b'\n';
    source
}

// Only full blocks in chunks after the initial `STREAM_CHUNK_BYTES` buffer have
// a nonzero `base_offset` and therefore perform offset rebases.
#[test]
fn full_stream_batches_rebase_only_positions_after_the_initial_buffer() {
    for records in [
        SHORT_ROWS_PER_CHUNK,
        SHORT_ROWS_PER_CHUNK + 32,
        2 * SHORT_ROWS_PER_CHUNK,
        2 * SHORT_ROWS_PER_CHUNK + 64,
    ] {
        let source = b"x\n".repeat(records);
        let expected = (0..records).map(|i| (widen(i * SHORT_ROW_BYTES), widen(i + 1))).collect::<Vec<_>>();
        let mut sink = CheckedPositions {
            expected: &expected,
            accepted: 0,
            positions: PositionsBuilder::with_capacity(0, 0),
        };
        INDEX_OFFSET_ADDITIONS.with(|count| count.set(0));
        let (length, hash) = visit_stream_positions_fast(source.as_slice(), IndexOptions::default(), b'"', &mut sink).unwrap();
        assert_eq!(length, widen(source.len()));
        assert_eq!(hash, hash_bytes(&source));
        assert_eq!(sink.accepted, records);
        assert_eq!(
            INDEX_OFFSET_ADDITIONS.with(Cell::get),
            records.saturating_sub(SHORT_ROWS_PER_CHUNK) / BLOCK_RECORDS * BLOCK_RECORDS
        );
        assert_eq!(sink.positions.finish().iter().collect::<Vec<_>>(), expected);
    }
}

#[test]
fn aligned_stream_blocks_bypass_pending_position_copies() {
    for partial in [false, true] {
        EntryWriter::with_stack(Vec::<u8>::new(), |mut writer| {
            if partial {
                StreamPositionSink::push_row(&mut writer, 0, 1).unwrap();
            }
            _ = take_pending_position_copies();
            let first = u64::from(partial);
            let offsets = array::from_fn(|i| (first + widen(i)) * 4);
            StreamPositionSink::push_plain_block(&mut writer, &offsets, first + 1).unwrap();
            assert_eq!(writer.count(), BLOCK_RECORDS as u64 + first);
            assert_eq!(writer.is_block_aligned(), !partial);
            assert_eq!(take_pending_position_copies(), if partial { BLOCK_RECORDS } else { 0 });
        });
    }
}

#[test]
fn a_single_newline_prefix_stays_fast_before_an_oversized_streamed_row() {
    let mut source = b"\n".to_vec();
    source.extend_from_slice(&[b'x'; 2000]);
    source.push(b'\n');
    let expected = [(0, 1), (1, 2)];
    let mut sink = CheckedPositions {
        expected: &expected,
        accepted: 0,
        positions: PositionsBuilder::with_capacity(0, 0),
    };
    INDEX_PARSED_ROWS.with(|count| count.set(0));
    let (length, hash) = visit_stream_positions_fast(source.as_slice(), IndexOptions::default(), b'"', &mut sink).unwrap();
    assert_eq!(length, widen(source.len()));
    assert_eq!(hash, hash_bytes(&source));
    assert_eq!(sink.accepted, 2);
    assert_eq!(INDEX_PARSED_ROWS.with(Cell::get), 1);
    assert_eq!(sink.positions.finish().iter().collect::<Vec<_>>(), expected);
}

#[cfg(all(any(test, feature = "parallel"), any(test, feature = "benchmarking")))]
#[test]
fn all_edge_stitches_reserve_the_declared_width_for_each_real_record() {
    let mut row = vec![b'x'; 511];
    row.push(b'\n');
    let source = row.repeat(65);
    let input = benchmark_stitch_input(&source, 7).unwrap();
    assert!(input.entry_bytes > 1);
    assert!(input.workers.iter().all(|worker| worker.blocks.whole_blocks().entry_bytes() == 0));
    assert_eq!(input.workers.iter().map(|worker| worker.edges.len()).sum::<usize>(), 65);
    _ = take_builder_reservation();
    let positions = stitch_positions(&input.workers, input.entry_bytes);
    assert_eq!(take_builder_reservation(), Some((2, 65 * input.entry_bytes)));
    let expected = (0..65).map(|i| (widen(i * 512), widen(i + 1))).collect::<Vec<_>>();
    assert_eq!(positions.iter().collect::<Vec<_>>(), expected);
}

#[test]
fn serial_plain_frame_boundary_materializes_only_oversized_records() {
    for length in [4095, 4096, 4097] {
        let mut source = vec![b'x'; length - 1];
        source.push(b'\n');
        INDEX_PARSED_ROWS.with(|count| count.set(0));
        INDEX_PARSER_WORK.with(|work| work.set((0, 0)));
        let positions = build_positions_serial_fast(&source, IndexOptions::default(), b'"').unwrap();
        assert_eq!(positions.iter().collect::<Vec<_>>(), [(0, 1)]);
        let expected = usize::from(length > 4096);
        assert_eq!(INDEX_PARSED_ROWS.with(Cell::get), expected);
        assert_eq!(INDEX_PARSER_WORK.with(Cell::get), (expected, expected));
    }
}

#[test]
fn serial_index_reuses_one_parser_and_seeks_only_for_nonplain_rows() {
    for between in [0, 64, 65, 129] {
        let mut source = Vec::new();
        let mut expected = Vec::new();
        append_record(&mut source, &mut expected, b"a,b\n");
        append_record(&mut source, &mut expected, b"\"first\",value\n");
        for _ in 0..between {
            append_record(&mut source, &mut expected, b"plain,row\n");
        }
        append_record(&mut source, &mut expected, b"\"second\",value\n");
        append_record(&mut source, &mut expected, b"tail,end\n");
        INDEX_PARSED_ROWS.with(|count| count.set(0));
        INDEX_PARSER_WORK.with(|work| work.set((0, 0)));
        let positions = build_positions_serial_fast(&source, IndexOptions::default(), b'"').unwrap();
        assert_eq!(positions.iter().collect::<Vec<_>>(), expected);
        assert_eq!(INDEX_PARSED_ROWS.with(Cell::get), 2);
        assert_eq!(INDEX_PARSER_WORK.with(Cell::get), (1, 2));
    }
}

#[test]
fn streamed_index_materializes_only_rows_after_the_first_quoted_handoff() {
    for preceding in [1, 63, 64, 65, 803] {
        let mut source = Vec::new();
        let mut expected = Vec::new();
        for _ in 0..preceding {
            append_record(&mut source, &mut expected, b"a,b\n");
        }
        append_record(&mut source, &mut expected, b"\"quoted\",value\n");
        append_record(&mut source, &mut expected, b"tail,end");
        let mut sink = CheckedPositions {
            expected: &expected,
            accepted: 0,
            positions: PositionsBuilder::with_capacity(0, 0),
        };
        INDEX_PARSED_ROWS.with(|count| count.set(0));
        let (length, hash) = visit_stream_positions_fast(source.as_slice(), IndexOptions::default(), b'"', &mut sink).unwrap();
        assert_eq!(INDEX_PARSED_ROWS.with(Cell::get), 2);
        assert_eq!(length, source.len() as u64);
        assert_eq!(hash, hash_bytes(&source));
        assert_eq!(sink.accepted, expected.len());
        assert_eq!(sink.positions.finish().iter().collect::<Vec<_>>(), expected);
    }
}

#[test]
fn bom_streams_propagate_syntax_errors_after_small_and_chunked_plain_prefixes() {
    for preceding in [0, 1, 800] {
        let mut source = b"\xef\xbb\xbf".to_vec();
        source.extend_from_slice(&b"x\n".repeat(preceding));
        source.extend_from_slice(b"\"unterminated");
        let mut sink = PositionsBuilder::with_capacity(0, 0);
        let error = visit_stream_positions_fast(source.as_slice(), IndexOptions::default(), b'"', &mut sink).unwrap_err();
        assert_eq!(error.kind(), ErrorKind::UnterminatedQuotedField);
        assert_eq!(error.location().record, preceding as u64);
        assert_eq!(error.location().line, preceding as u64 + 1);
        assert_eq!(sink.finish().len(), preceding);
    }
}

#[test]
fn index_reservation_uses_encoded_deltas_without_charging_whole_block_heads_twice() {
    for (records, source_bytes, blocks, entries) in [
        (0, 0, 0, 0),
        (1, 4, 1, 0),
        (64, 256, 1, 63),
        (64, 320, 1, 126),
        (65, 325, 2, 126),
        (128, 1280, 2, 252),
    ] {
        _ = take_builder_reservation();
        let builder = positions_for(records, source_bytes);
        assert_eq!(take_builder_reservation(), Some((blocks, entries)));
        assert_eq!(builder.finish().len(), 0);
    }
}

#[test]
#[cfg_attr(
    miri,
    ignore = "safe reservation sizing over a 1 MiB sample runs natively and under cargo careful; direct index block and parser tests are the manual Miri targets"
)]
fn serial_index_reserves_the_real_sampled_width_at_a_delta_encoding_boundary() {
    let source = reservation_boundary_source();
    _ = take_builder_reservation();
    let positions = build_positions_serial_fast(&source, IndexOptions::default(), b'"').unwrap();
    assert_eq!(take_builder_reservation(), Some((16, 2016)));
    assert_eq!(positions.len(), 1024);
    assert_eq!(positions.get(1023), Some((1023 * 1041, 1024)));
}

#[cfg(all(any(test, feature = "parallel"), any(test, feature = "benchmarking")))]
#[test]
fn stitch_benchmark_prepares_every_requested_chunk_with_completed_scan_reservations() {
    let mut source = b"aa,bb\n".repeat(241);
    source.extend_from_slice(b"longer,value\n");
    for chunks in [1, 7] {
        _ = take_builder_reservation();
        let input = benchmark_stitch_input(&source, chunks).unwrap();
        assert!(!format!("{input:?}").is_empty());
        assert_eq!(input.workers.len(), 1);
        assert_eq!(input.workers[0].parsed, chunks);
        assert_eq!(input.workers[0].pieces.len(), chunks);
        assert_eq!(take_builder_reservation(), Some((5, 544)));
        let positions = stitch_positions(&input.workers, input.entry_bytes);
        assert_eq!(positions.len(), 242);
        assert_eq!(positions.get(0), Some((0, 1)));
        assert_eq!(positions.get(241), Some((1446, 242)));
        assert_eq!(benchmark_stitch(&input), positions.entry_bytes());
    }
    assert_eq!(
        benchmark_stitch_input(b"\"unfinished", 7).unwrap_err().kind(),
        ErrorKind::UnterminatedQuotedField
    );
}

#[test]
fn plain_index_shortcut_requires_every_format_and_limit_precondition() {
    use crate::config::{BlankRecords, Escape, Nulls, RecordEnding, Recovery, Syntax, Whitespace};

    for format in [
        FormatOptions::CSV,
        FormatOptions::TSV,
        FormatOptions::SEMICOLON,
        FormatOptions::PIPE,
    ] {
        assert_eq!(
            fast_plain_index_quote(IndexOptions {
                format,
                ..IndexOptions::default()
            }),
            Some(b'"')
        );
    }
    for case in 0..10 {
        let mut options = IndexOptions::default();
        match case {
            0 => options.limits = Limits::new(1, 1, 1),
            1 => options.format.trim = Whitespace::ALL,
            2 => options.format.blank_records = BlankRecords::Skip,
            3 => options.format.syntax = Syntax::Compatible(Recovery::NONE),
            4 => options.format.skip_initial_space = true,
            5 => options.format.nulls = Nulls::Mysql,
            6 => options.format.dialect.comment = Some(b'#'),
            7 => options.format.dialect.escape = Escape::Backslash(b'\\'),
            8 => options.format.dialect.record_ending = RecordEnding::CrLf,
            _ => options.format.dialect.delimiter = b'^',
        }
        assert_eq!(fast_plain_index_quote(options), None, "case={case}");
    }
}

#[test]
fn errors_after_plain_batches_keep_the_absolute_record_number() {
    for preceding in [0, 1, 63, 64, 65, 129] {
        let mut source = b"x\n".repeat(preceding);
        source.extend_from_slice(b"\"unterminated");
        let error = build_positions_serial_fast(&source, IndexOptions::default(), b'"').unwrap_err();
        assert_eq!(error.kind(), ErrorKind::UnterminatedQuotedField);
        assert_eq!(error.location().record, preceding as u64);
        assert_eq!(error.location().line, preceding as u64 + 1);
    }
}

#[test]
fn full_plain_batches_after_a_quoted_record_do_not_discard_a_partial_block() {
    let mut source = b"\"multi\nline\"\n".to_vec();
    source.extend_from_slice(&b"x\n".repeat(130));
    let positions = build_positions_serial_fast(&source, IndexOptions::default(), b'"').unwrap();
    let expected = iter::once((0, 1)).chain((0..130).map(|i| (13 + i * 2, 3 + i))).collect::<Vec<_>>();
    assert_eq!(positions.iter().collect::<Vec<_>>(), expected);
}

fn append_record(source: &mut Vec<u8>, expected: &mut Vec<(u64, u64)>, row: &[u8]) {
    let line = source.iter().fold(1_u64, |line, &byte| line + u64::from(byte == b'\n'));
    expected.push((source.len() as u64, line));
    source.extend_from_slice(row);
}

struct CheckedPositions<'a> {
    expected: &'a [(u64, u64)],
    accepted: usize,
    positions: PositionsBuilder,
}

impl StreamPositionSink for CheckedPositions<'_> {
    fn push_plain_block(&mut self, offsets: &[u64; BLOCK_RECORDS], first_line: u64) -> Result<(), Error> {
        for (index, &offset) in offsets.iter().enumerate() {
            assert_eq!(
                self.expected.get(self.accepted),
                Some(&(offset, first_line + index as u64)),
                "streamed positions must arrive exactly once in source order"
            );
            self.accepted += 1;
        }
        StreamPositionSink::push_plain_block(&mut self.positions, offsets, first_line)
    }

    fn push_row(&mut self, offset: u64, line: u64) -> Result<(), Error> {
        assert_eq!(
            self.expected.get(self.accepted),
            Some(&(offset, line)),
            "streamed positions must arrive exactly once in source order"
        );
        self.accepted += 1;
        StreamPositionSink::push_row(&mut self.positions, offset, line)
    }
}

fn assert_streamed_positions(source: &[u8], expected: &[(u64, u64)], options: IndexOptions) {
    let mut positions = CheckedPositions {
        expected,
        accepted: 0,
        positions: PositionsBuilder::with_capacity(0, 0),
    };
    let (length, hash) = visit_stream_positions_fast(source, options, b'"', &mut positions).unwrap();
    assert_eq!(length, source.len() as u64);
    assert_eq!(hash, hash_bytes(source));
    assert_eq!(positions.accepted, expected.len());
    assert_eq!(positions.positions.finish().iter().collect::<Vec<_>>(), expected);

    let mut reader = create(source, io::Cursor::new(Vec::new()), options).unwrap();
    reader.verify().unwrap();
    reader.validate_reader(source).unwrap();
    for (record, &(offset, line)) in expected.iter().enumerate().rev() {
        assert_eq!(reader.record_offset(record).unwrap(), Some(offset));
        assert_eq!(reader.record_line(record).unwrap(), Some(line));
    }
    let index = CsvIndex::load_from(reader.into_inner()).unwrap();
    assert_eq!(index.positions.iter().collect::<Vec<_>>(), expected);
}

#[test]
fn small_streams_preserve_partial_and_full_batches_before_multiline_handoffs() {
    for preceding in [0, 1, 63, 64, 65, 129] {
        let mut source = Vec::new();
        let mut expected = Vec::new();
        for _ in 0..preceding {
            append_record(&mut source, &mut expected, b"a,b\n");
        }
        append_record(&mut source, &mut expected, b"\"first\nsecond\",z\n");
        append_record(&mut source, &mut expected, b"tail,end");
        assert_streamed_positions(&source, &expected, IndexOptions::default());
    }
    assert_streamed_positions(b"", &[], IndexOptions::default());
}

#[test]
fn chunk_refills_preserve_unterminated_suffixes_and_absolute_batch_offsets() {
    for row in [b"abc,def\n".as_slice(), b"variable,width\n", b"x\r\n"] {
        let mut source = Vec::new();
        let mut expected = Vec::new();
        for _ in 0..430 {
            append_record(&mut source, &mut expected, row);
        }
        append_record(&mut source, &mut expected, b"last");
        assert_streamed_positions(&source, &expected, IndexOptions::default());
    }
}

#[test]
fn bom_streams_keep_real_offsets_in_both_small_and_chunked_inputs() {
    for count in [1, 800] {
        let mut source = b"\xEF\xBB\xBF".to_vec();
        let mut expected = Vec::new();
        for _ in 0..count {
            append_record(&mut source, &mut expected, b"x\n");
        }
        assert_streamed_positions(&source, &expected, IndexOptions::default());
        expected[0].0 = 0;
        assert_streamed_positions(
            &source,
            &expected,
            IndexOptions {
                format: FormatOptions::CSV.read_bom(ReadBom::Preserve),
                ..IndexOptions::default()
            },
        );
    }
}

#[test]
fn bom_handling_does_not_restart_at_a_refilled_chunk_or_parser_handoff() {
    for tail in [b"\xef\xbb\xbfalpha,beta\n".as_slice(), b"\xef\xbb\xbfalpha,\"beta\"\n"] {
        let mut source = b"x\n".repeat(SHORT_ROWS_PER_CHUNK);
        source.extend_from_slice(tail);
        let expected = (0..=SHORT_ROWS_PER_CHUNK)
            .map(|row| (widen(row * SHORT_ROW_BYTES), widen(row + 1)))
            .collect::<Vec<_>>();
        for bom in [ReadBom::Detect, ReadBom::Preserve, ReadBom::Reject] {
            assert_streamed_positions(
                &source,
                &expected,
                IndexOptions {
                    format: FormatOptions::CSV.read_bom(bom),
                    ..IndexOptions::default()
                },
            );
        }
    }
}

#[test]
fn rejected_initial_boms_propagate_before_any_position_reaches_the_sink() {
    for records in [1, 800] {
        let mut source = b"\xef\xbb\xbf".to_vec();
        source.extend_from_slice(&b"x\n".repeat(records));
        let mut sink = PositionsBuilder::with_capacity(0, 0);
        let error = visit_stream_positions_fast(
            source.as_slice(),
            IndexOptions {
                format: FormatOptions::CSV.read_bom(ReadBom::Reject),
                ..IndexOptions::default()
            },
            b'"',
            &mut sink,
        )
        .unwrap_err();
        assert_eq!(error.kind(), ErrorKind::RejectedBom);
        assert_eq!(error.location(), Location::START);
        assert_eq!(sink.finish().len(), 0);
    }
}

struct StopAtEof<'a> {
    bytes: &'a [u8],
    eof: bool,
}

#[test]
fn invalid_stream_formats_fail_before_reading_or_publishing_positions() {
    let mut options = IndexOptions::default();
    options.format.dialect.delimiter = b'\n';
    let mut sink = CheckedPositions {
        expected: &[],
        accepted: 0,
        positions: PositionsBuilder::with_capacity(0, 0),
    };
    let error = visit_stream_positions_fast(StopAtEof { bytes: &[], eof: true }, options, b'"', &mut sink).unwrap_err();
    assert_eq!(error.kind(), ErrorKind::Configuration);
    assert_eq!(sink.accepted, 0);
}

impl Read for StopAtEof<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        assert!(!self.eof, "the indexer read past an already observed EOF");
        let count = self.bytes.len().min(buf.len());
        buf[..count].copy_from_slice(&self.bytes[..count]);
        self.bytes = &self.bytes[count..];
        self.eof = count == 0;
        Ok(count)
    }
}

#[test]
fn completed_streams_are_not_read_again_after_the_first_eof() {
    for row in [b"x\n".as_slice(), b"\"a\"\n"] {
        for records in [0, 1, 63, 64, 65, 800] {
            let source = row.repeat(records);
            let mut sink = PositionsBuilder::with_capacity(0, 0);
            let (length, hash) = visit_stream_positions_fast(
                StopAtEof {
                    bytes: &source,
                    eof: false,
                },
                IndexOptions::default(),
                b'"',
                &mut sink,
            )
            .unwrap();
            assert_eq!(length, source.len() as u64);
            assert_eq!(hash, hash_bytes(&source));
            let expected = (0..records).map(|i| ((i * row.len()) as u64, i as u64 + 1)).collect::<Vec<_>>();
            assert_eq!(sink.finish().iter().collect::<Vec<_>>(), expected);
        }
    }
}

#[test]
fn long_records_and_late_quoted_records_handoff_without_losing_buffered_bytes() {
    for preceding in [0, 803] {
        let mut source = b"a,b\n".repeat(preceding);
        let mut expected = (0..preceding)
            .map(|record| (record as u64 * 4, record as u64 + 1))
            .collect::<Vec<_>>();
        let long = [vec![b'x'; 2000], b",end\n".to_vec()].concat();
        append_record(&mut source, &mut expected, &long);
        append_record(&mut source, &mut expected, b"\"multi\nline\",z\n");
        append_record(&mut source, &mut expected, b"\xEF\xBB\xBFdata,tail\n");
        assert_streamed_positions(&source, &expected, IndexOptions::default());
    }
}

#[test]
fn streamed_parse_errors_keep_record_and_line_origins_after_refills() {
    for preceding in [1, 63, 64, 65, 803] {
        let mut source = b"x\n".repeat(preceding);
        source.extend_from_slice(b"\"unterminated");
        let mut sink = PositionsBuilder::with_capacity(0, 0);
        let error = visit_stream_positions_fast(source.as_slice(), IndexOptions::default(), b'"', &mut sink).unwrap_err();
        assert_eq!(error.kind(), ErrorKind::UnterminatedQuotedField);
        assert_eq!(error.location().record, preceding as u64);
        assert_eq!(error.location().line, preceding as u64 + 1);
    }
}

struct RejectPosition {
    batches: bool,
    accepted: usize,
}

impl StreamPositionSink for RejectPosition {
    fn push_plain_block(&mut self, _: &[u64; BLOCK_RECORDS], _: u64) -> Result<(), Error> {
        if self.batches {
            return Err(Error::detailed(ErrorKind::Encode, "position sink failed"));
        }
        self.accepted += BLOCK_RECORDS;
        Ok(())
    }

    fn push_row(&mut self, _: u64, _: u64) -> Result<(), Error> {
        if !self.batches {
            return Err(Error::detailed(ErrorKind::Encode, "position sink failed"));
        }
        self.accepted += 1;
        Ok(())
    }
}

#[test]
fn streaming_stops_at_sink_failures_in_plain_bom_and_parser_paths() {
    for (source, accepted_before_row_error) in [
        (b"x\n".repeat(65), 64),
        (b"x\n".repeat(SHORT_ROWS_PER_CHUNK + 33), SHORT_ROWS_PER_CHUNK),
        (b"\xEF\xBB\xBFx\n".to_vec(), 0),
        ([b"x\n".repeat(64), b"\"a\nb\"\n".to_vec()].concat(), 64),
        (
            [b"x\n".repeat(SHORT_ROWS_PER_CHUNK + 33), b"\"a\nb\"\n".to_vec()].concat(),
            SHORT_ROWS_PER_CHUNK,
        ),
    ] {
        for batches in [false, true] {
            if batches && source.starts_with(b"\xEF\xBB\xBF") {
                continue;
            }
            let mut sink = RejectPosition { batches, accepted: 0 };
            let error = visit_stream_positions_fast(source.as_slice(), IndexOptions::default(), b'"', &mut sink).unwrap_err();
            assert_eq!(error.kind(), ErrorKind::Encode);
            assert_eq!(error.to_string(), "position sink failed");
            assert_eq!(sink.accepted, if batches { 0 } else { accepted_before_row_error });
        }
    }
}

struct ShortReads<'a> {
    bytes: &'a [u8],
    interrupt: bool,
}

impl Read for ShortReads<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.interrupt = !self.interrupt;
        if self.interrupt {
            return Err(io::ErrorKind::Interrupted.into());
        }
        let count = buf.len().min(7).min(self.bytes.len());
        buf[..count].copy_from_slice(&self.bytes[..count]);
        self.bytes = &self.bytes[count..];
        Ok(count)
    }
}

#[test]
fn interrupted_short_reads_do_not_duplicate_hashing_or_drop_records() {
    let source = [b"a,b\n".repeat(900), b"\"c\nd\",e\n".to_vec()].concat();
    let mut sink = PositionsBuilder::with_capacity(0, 0);
    let (length, hash) = visit_stream_positions_fast(
        ShortReads {
            bytes: &source,
            interrupt: false,
        },
        IndexOptions::default(),
        b'"',
        &mut sink,
    )
    .unwrap();
    assert_eq!(length, source.len() as u64);
    assert_eq!(hash, hash_bytes(&source));
    let expected = (0..=900).map(|record| (record * 4, record + 1)).collect::<Vec<_>>();
    assert_eq!(sink.finish().iter().collect::<Vec<_>>(), expected);
}

#[test]
fn nondefault_limits_and_blank_skipping_are_not_bypassed_by_plain_scanning() {
    let options = IndexOptions {
        limits: Limits::new(100, 2, 2),
        ..IndexOptions::default()
    };
    for streamed in [false, true] {
        let error = if streamed {
            create(b"abc,z\n".as_slice(), io::Cursor::new(Vec::new()), options).err().unwrap()
        } else {
            CsvIndex::build(b"abc,z\n", options).unwrap_err()
        };
        assert_eq!(error.kind(), ErrorKind::FieldTooLarge { limit: 2 });
    }
    let options = IndexOptions {
        format: FormatOptions::CSV.blank_records(crate::config::BlankRecords::Skip),
        ..IndexOptions::default()
    };
    let source = b"\na\n\n\"b\nc\"\n\nlast";
    let expected = [(1, 2), (4, 4), (11, 7)];
    let index = CsvIndex::build(source, options).unwrap();
    assert_eq!(index.positions.iter().collect::<Vec<_>>(), expected);
    let reader = create(source.as_slice(), io::Cursor::new(Vec::new()), options).unwrap();
    let loaded = CsvIndex::load_from(reader.into_inner()).unwrap();
    assert_eq!(loaded.positions.iter().collect::<Vec<_>>(), expected);
}

struct InvalidRead {
    error: Option<io::ErrorKind>,
    finished: bool,
}

impl Read for InvalidRead {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.finished {
            return Ok(0);
        }
        self.finished = true;
        match self.error {
            Some(kind) => Err(io::Error::new(kind, "source read failed")),
            None => Ok(buf.len() + 1),
        }
    }
}

#[test]
fn chunk_refills_reject_overruns_and_preserve_noninterruption_errors() {
    for valid_prefix in [0, 3] {
        for error in [None, Some(io::ErrorKind::PermissionDenied)] {
            let mut reader = InvalidRead { error, finished: false };
            let mut buf = [0xAA; 8];
            let mut valid = valid_prefix;
            let failure = fill_stream_chunk(&mut reader, &mut buf, &mut valid).unwrap_err();
            let cause = failure.into_io_error().unwrap();
            assert_eq!(cause.kind(), error.unwrap_or(io::ErrorKind::InvalidData));
            assert_eq!(
                cause.to_string(),
                if error.is_some() {
                    "source read failed"
                } else {
                    READ_OVERRAN_BUFFER
                }
            );
            assert_eq!(valid, valid_prefix);
            assert_eq!(buf, [0xAA; 8]);
        }
    }
}

#[test]
fn chunk_refills_distinguish_eof_from_an_exactly_full_buffer() {
    for bytes in [b"abc".as_slice(), b"abcdef"] {
        let mut reader = bytes;
        let mut buf = [0; 8];
        buf[..2].copy_from_slice(b"xy");
        let mut valid = 2;
        let eof = fill_stream_chunk(&mut reader, &mut buf, &mut valid).unwrap();
        assert_eq!(eof, bytes.len() < 6);
        assert_eq!(&buf[..valid], [b"xy".as_slice(), bytes].concat());
    }
}

#[test]
fn io_position_visiting_stops_on_parser_or_callback_errors() {
    for reject_position in [false, true] {
        let mut reader = IoReader::with_options(
            io::Cursor::new(b"first\n\"unfinished"),
            FormatOptions::CSV,
            ParseOptions::new().headers(Headers::None),
        )
        .unwrap();
        let mut visited = Vec::new();
        let error = visit_io_positions(&mut reader, |offset, line| {
            visited.push((offset, line));
            if reject_position {
                Err(Error::detailed(ErrorKind::Encode, "position rejected"))
            } else {
                Ok(())
            }
        })
        .unwrap_err();
        assert_eq!(visited, [(0, 1)]);
        assert_eq!(
            error.kind(),
            if reject_position {
                ErrorKind::Encode
            } else {
                ErrorKind::UnterminatedQuotedField
            }
        );
    }
}

#[cfg(any(test, feature = "parallel"))]
#[test]
fn worker_reservations_distinguish_partial_samples_from_completed_record_counts() {
    let mut source = b"aa,bb\n".repeat(241);
    source.extend_from_slice(b"longer,value\n");
    let start = Boundary {
        byte: 12,
        line: 91,
        record: 37,
    };
    let splits = Splits::new(&source, FormatOptions::CSV.dialect, start, 7);
    for (threads, chunks) in [(0, 8), (1, 8), (2, 5), (7, 2), (64, 2)] {
        let share = worker_share(source.len(), &splits, threads);
        assert_eq!((share.records, share.entry_bytes, share.chunks), (0, 1, chunks));
    }

    assert!(splits.chunk(0).is_some());
    assert!(splits.reached().0 > start.byte && splits.reached().0 < source.len());
    for (threads, records, chunks) in [(0, 271, 8), (1, 271, 8), (2, 136, 5), (7, 39, 2), (64, 39, 2)] {
        let share = worker_share(source.len(), &splits, threads);
        assert_eq!((share.records, share.entry_bytes, share.chunks), (records, 2, chunks));
    }

    splits.scan();
    assert_eq!(splits.reached(), (source.len(), 277));
    for (threads, records, chunks) in [(0, 270, 8), (1, 270, 8), (2, 135, 5), (7, 39, 2), (64, 39, 2)] {
        let share = worker_share(source.len(), &splits, threads);
        assert_eq!((share.records, share.entry_bytes, share.chunks), (records, 2, chunks));
    }
}

#[cfg(any(test, feature = "parallel"))]
#[test]
fn worker_edge_reservations_cover_both_partial_blocks_without_unbounded_slack() {
    for (chunks, edges) in [(0, 0), (1, 126), (3, 378)] {
        let worker = WorkerPositions::new(WorkerShare {
            records: 0,
            entry_bytes: 0,
            chunks,
        });
        assert_eq!(worker.edges.capacity(), edges);
        assert_eq!(worker.pieces.capacity(), chunks);
        assert_eq!(worker.blocks.finish().len(), 0);
    }
}

#[cfg(any(test, feature = "parallel"))]
#[test]
fn worker_rollback_discards_both_later_whole_blocks_and_pending_edges() {
    let mut worker = WorkerPositions::new(WorkerShare::default());
    worker.edges.extend([(1, 1), (3, 2), (5, 3)]);
    for record in 0..(BLOCK_RECORDS * 3 + 7) {
        worker.blocks.push(100 + record as u64 * 2, 10 + record as u64);
    }
    worker.truncate(1, 1);
    assert_eq!(worker.edges, [(1, 1)]);
    let positions = worker.blocks.finish();
    assert_eq!(
        positions.iter().collect::<Vec<_>>(),
        (0..BLOCK_RECORDS)
            .map(|record| (100 + record as u64 * 2, 10 + record as u64))
            .collect::<Vec<_>>()
    );
}

struct FailSourceAt<'a> {
    bytes: &'a [u8],
    position: usize,
    fail_at: usize,
    failed: bool,
}

impl Read for FailSourceAt<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.position == self.fail_at && !self.failed {
            self.failed = true;
            return Err(io::Error::new(io::ErrorKind::PermissionDenied, "source read failed"));
        }
        let mut len = buf.len().min(self.bytes.len() - self.position);
        if !self.failed && self.position < self.fail_at {
            len = len.min(self.fail_at - self.position);
        }
        buf[..len].copy_from_slice(&self.bytes[self.position..self.position + len]);
        self.position += len;
        Ok(len)
    }
}

#[test]
fn streamed_source_failures_propagate_during_initial_fill_and_later_refills() {
    let bytes = b"x\n".repeat(2000);
    for fail_at in [0, STREAM_CHUNK_BYTES, 2 * STREAM_CHUNK_BYTES] {
        let source = FailSourceAt {
            bytes: &bytes,
            position: 0,
            fail_at,
            failed: false,
        };
        let mut positions = PositionsBuilder::with_capacity(0, 0);
        let error = visit_stream_positions_fast(source, IndexOptions::default(), b'"', &mut positions).unwrap_err();
        assert_eq!(error.kind(), ErrorKind::Io(io::ErrorKind::PermissionDenied));
        assert_eq!(error.into_io_error().unwrap().to_string(), "source read failed");
    }
}

#[test]
fn source_validation_checks_length_independently_of_the_stored_digest() {
    let mut index = CsvIndex::build(b"data\n", IndexOptions::default()).unwrap();
    index.source_len += 1;
    let error = index.validate_source(b"data\n").unwrap_err();
    assert_eq!(error.kind(), ErrorKind::SourceMismatch);
    assert_eq!(error.location(), Location::UNKNOWN);
}

#[test]
#[cfg_attr(
    miri,
    ignore = "filesystem integration runs natively and under cargo careful; in-memory reader and writer tests are the manual Miri targets"
)]
fn atomic_save_preserves_the_old_index_and_cleans_up_after_a_write_error() {
    struct RejectWrites;
    impl Write for RejectWrites {
        fn write(&mut self, _: &[u8]) -> io::Result<usize> {
            Err(io::Error::new(io::ErrorKind::StorageFull, "index storage full"))
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }
    let directory = tempfile::tempdir().unwrap();
    let target = directory.path().join("index");
    fs::write(&target, b"previous index").unwrap();
    let index = CsvIndex::build(b"row\n", IndexOptions::default()).unwrap();
    let error = CsvIndex::save_with(&target, |_| index.save_to(RejectWrites)).unwrap_err();
    assert_eq!(error.kind(), ErrorKind::Io(io::ErrorKind::StorageFull));
    assert_eq!(error.into_io_error().unwrap().to_string(), "index storage full");
    assert_eq!(fs::read(&target).unwrap(), b"previous index");
    assert_eq!(fs::read_dir(directory.path()).unwrap().count(), 1);
}

#[test]
fn serial_dispatch_respects_the_real_kernel_addressability_boundary() {
    for (bound, parsed) in [(1, 1), (2, 0), (3, 0)] {
        INDEX_PARSED_ROWS.set(0);
        let positions = build_positions_serial_with_bound(b"a\n", IndexOptions::default(), bound).unwrap();
        assert_eq!(positions.iter().collect::<Vec<_>>(), [(0, 1)]);
        assert_eq!(INDEX_PARSED_ROWS.get(), parsed);
    }
}

#[test]
#[cfg_attr(
    miri,
    ignore = "safe reservation sizing over a 1 MiB sample runs natively and under cargo careful; direct index block and parser tests are the manual Miri targets"
)]
fn fallback_serial_allocation_uses_the_actual_estimate_and_delta_width() {
    let source = reservation_boundary_source();
    let options = IndexOptions {
        format: FormatOptions::CSV.comment(Some(b'#')),
        ..IndexOptions::default()
    };
    _ = take_builder_reservation();
    let positions = build_positions_serial(&source, options).unwrap();
    assert_eq!(take_builder_reservation(), Some((16, 2016)));
    assert_eq!(positions.len(), 1024);
    assert_eq!(positions.get(1023), Some((1023 * 1041, 1024)));
}

#[test]
fn complete_plain_blocks_never_build_a_fallback_parser_or_copy_pending_positions() {
    INDEX_PARSER_WORK.set((0, 0));
    _ = take_pending_position_copies();
    let source = b"x\n".repeat(BLOCK_RECORDS * 2);
    let positions = build_positions_serial_fast(&source, IndexOptions::default(), b'"').unwrap();
    assert_eq!(INDEX_PARSER_WORK.get(), (0, 0));
    assert_eq!(take_pending_position_copies(), 0);
    assert_eq!(positions.len(), BLOCK_RECORDS * 2);

    let mut builder = PositionsBuilder::with_capacity(0, 0);
    let offsets = array::from_fn(|i| (i * 2) as u64);
    _ = take_pending_position_copies();
    StreamPositionSink::push_plain_block(&mut builder, &offsets, 1).unwrap();
    assert_eq!(take_pending_position_copies(), 0);
    assert_eq!(builder.finish().len(), BLOCK_RECORDS);
}

#[test]
fn unaligned_stream_blocks_preserve_real_write_failures_and_their_cause() {
    struct LimitedWriter {
        remaining: usize,
    }
    impl Write for LimitedWriter {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            if self.remaining == 0 {
                return Err(io::Error::new(io::ErrorKind::StorageFull, "block storage full"));
            }
            let count = self.remaining.min(buf.len());
            self.remaining -= count;
            Ok(count)
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }
    EntryWriter::with_stack(LimitedWriter { remaining: 0 }, |mut writer| {
        writer.push(0, 1).unwrap();
        let error = (0..256)
            .find_map(|block| {
                let first = 1 + block * BLOCK_RECORDS;
                let offsets = array::from_fn(|i| ((first + i) * 2) as u64);
                StreamPositionSink::push_plain_block(&mut writer, &offsets, first as u64 + 1).err()
            })
            .expect("bounded blocks must exhaust the actual write buffer");
        assert_eq!(error.kind(), ErrorKind::Io(io::ErrorKind::StorageFull));
        assert_eq!(error.into_io_error().unwrap().to_string(), "block storage full");
    });
}

#[cfg(any(test, feature = "parallel"))]
#[test]
fn worker_claims_reserve_for_the_actual_number_of_participating_workers() {
    let source = b"longer,row\n".repeat(240);
    let options = IndexOptions::default();
    let splits = Splits::new(
        &source,
        options.format.dialect,
        Boundary {
            byte: 0,
            line: 1,
            record: 0,
        },
        7,
    );
    splits.scan();
    let share = worker_share(source.len(), &splits, 2);
    let worker = index_chunks(&source, options, &splits, &AtomicUsize::new(0), &failure_barrier(), 2);
    assert_eq!(worker.parsed, splits.chunk_count());
    assert_eq!(worker.edges.capacity(), share.chunks * 2 * (BLOCK_RECORDS - 1));
    assert!(worker.pieces.capacity() >= share.chunks);
    assert_eq!(worker.pieces.len(), splits.chunk_count());
}

#[test]
fn decoding_propagates_a_record_count_that_exceeds_the_target_integer_width() {
    let index = CsvIndex::build(b"x\n".repeat(256), IndexOptions::default()).unwrap();
    let mut bytes = Vec::new();
    index.save_to(&mut bytes).unwrap();
    let error = CsvIndex::decode_buffered::<u8>(&mut bytes.as_slice(), bytes.len() as u64, Trust::DEFAULT).unwrap_err();
    assert_eq!(error.kind(), ErrorKind::InvalidIndex);
    assert_eq!(error.to_string(), RECORD_COUNT_NOT_USIZE);
}

#[test]
fn actual_plain_scan_calls_stop_at_eof_and_do_not_rescan_partial_batches() {
    for (source, scans) in [(b"x\n".repeat(128), 2), (b"x\n\"quoted\"\n".to_vec(), 1)] {
        INDEX_PLAIN_SCANS.set(0);
        build_positions_serial_fast(&source, IndexOptions::default(), b'"').unwrap();
        assert_eq!(INDEX_PLAIN_SCANS.get(), scans);
    }
    for records in [65, 128] {
        let source = b"x\n".repeat(records);
        INDEX_PLAIN_SCANS.set(0);
        INDEX_PARSER_WORK.set((0, 0));
        let mut sink = PositionsBuilder::with_capacity(0, 0);
        visit_stream_positions_fast(source.as_slice(), IndexOptions::default(), b'"', &mut sink).unwrap();
        assert_eq!(INDEX_PLAIN_SCANS.get(), 2);
        assert_eq!(INDEX_PARSER_WORK.get(), (0, 0));
    }
}

#[test]
fn streamed_plain_refills_do_not_construct_unnecessary_fallback_parsers() {
    for source in [b"variable,width\n".repeat(430), b"x\n".repeat(SHORT_ROWS_PER_CHUNK)] {
        INDEX_PARSER_WORK.set((0, 0));
        let mut sink = PositionsBuilder::with_capacity(0, 0);
        visit_stream_positions_fast(
            StopAtEof {
                bytes: &source,
                eof: false,
            },
            IndexOptions::default(),
            b'"',
            &mut sink,
        )
        .unwrap();
        assert_eq!(INDEX_PARSER_WORK.get(), (0, 0));
    }
    let source = vec![b'x'; 2000];
    INDEX_PLAIN_SCANS.set(0);
    let mut sink = PositionsBuilder::with_capacity(0, 0);
    visit_stream_positions_fast(source.as_slice(), IndexOptions::default(), b'"', &mut sink).unwrap();
    assert_eq!(INDEX_PLAIN_SCANS.get(), 0, "a chunk without endings hands off directly");
    assert_eq!(sink.finish().iter().collect::<Vec<_>>(), [(0, 1)]);
}

#[test]
fn streaming_offset_narrowing_propagates_before_publishing_the_handed_off_record() {
    let source = [b"x\n".repeat(SHORT_ROWS_PER_CHUNK), b"\"quoted\"\n".to_vec()].concat();
    let mut sink = PositionsBuilder::with_capacity(0, 0);
    let error = visit_stream_positions_with_offset::<u8, _, _>(source.as_slice(), IndexOptions::default(), b'"', &mut sink).unwrap_err();
    assert_eq!(error.kind(), ErrorKind::InvalidIndex);
    assert_eq!(error.to_string(), RECORD_OFFSET_NOT_USIZE);
    assert_eq!(sink.finish().len(), SHORT_ROWS_PER_CHUNK);
}

#[test]
fn eager_decoding_allocates_only_stored_entry_bytes_below_the_eager_cap() {
    let index = CsvIndex::build(b"x\nx\nx\n", IndexOptions::default()).unwrap();
    let mut bytes = Vec::new();
    index.save_to(&mut bytes).unwrap();
    _ = take_builder_reservation();
    assert_eq!(CsvIndex::load_from(io::Cursor::new(bytes)).unwrap(), index);
    assert_eq!(take_builder_reservation(), Some((1, 2)));
}

#[cfg(all(any(test, feature = "parallel"), any(test, feature = "benchmarking")))]
#[test]
fn stitching_reserves_actual_whole_blocks_even_when_no_edge_records_exist() {
    let source = b"x\n".repeat(128);
    let input = benchmark_stitch_input(&source, 2).unwrap();
    assert_eq!(input.workers[0].blocks.len(), 128);
    assert_eq!(input.workers[0].edges, []);
    _ = take_builder_reservation();
    let positions = stitch_positions(&input.workers, input.entry_bytes);
    assert_eq!(positions.len(), 128);
    assert_eq!(LAST_PARALLEL_DECODED.get(), 0);
    assert_eq!(take_builder_reservation(), Some((2, 126)));
}

#[cfg(any(test, feature = "parallel"))]
#[test]
fn abandoning_an_index_build_releases_chunks_and_stops_actual_summary_work() {
    let source = b"x\n".repeat(256);
    let splits = Splits::new(
        &source,
        FormatOptions::CSV.dialect,
        Boundary {
            byte: 0,
            line: 1,
            record: 0,
        },
        16,
    );
    let before = splits.reached();
    abandon_index_scan(&splits);
    assert!(splits.chunk(0).is_none());
    splits.scan();
    assert_eq!(splits.reached(), before);
}

#[cfg(any(test, feature = "parallel"))]
#[test]
fn parallel_index_construction_propagates_invalid_formats_and_rejected_boms() {
    for (source, format, kind) in [
        (b"x\n".as_slice(), FormatOptions::CSV.delimiter(b'\n'), ErrorKind::Configuration),
        (
            b"\xef\xbb\xbfx\n",
            FormatOptions::CSV.read_bom(ReadBom::Reject),
            ErrorKind::RejectedBom,
        ),
    ] {
        let error = build_positions_parallel(
            source,
            IndexOptions {
                format,
                ..IndexOptions::default()
            },
            2,
        )
        .unwrap_err();
        assert_eq!(error.kind(), kind);
    }
}

#[cfg(any(test, feature = "parallel"))]
#[test]
fn a_single_index_worker_uses_one_spawn_and_its_own_reservation() {
    let source = b"x\n".repeat(256);
    let (positions, _) = build_positions_parallel(&source, IndexOptions::default(), 1).unwrap();
    assert_eq!(positions.len(), 256);
    assert_eq!(LAST_PARALLEL_SPAWNED.get(), 1);
    assert_eq!(LAST_PARALLEL_EDGE_CAPACITY.get(), 17 * 2 * (BLOCK_RECORDS - 1));
}

#[cfg(any(test, feature = "parallel"))]
#[test]
fn joining_the_index_scanner_preserves_its_original_panic_payload() {
    TEST_INDEX_SCANNER_PANIC.set(true);
    let payload = panic::catch_unwind(|| build_positions_parallel(b"row\n", IndexOptions::default(), 1)).unwrap_err();
    assert!(payload.downcast_ref::<InjectedIndexPanic>().is_some());
}

#[cfg(any(test, feature = "parallel"))]
#[test]
fn a_failed_index_chunk_discards_all_unpublished_blocks_and_pending_records() {
    let source = [b"x\n".repeat(100), b"\"x\"y\n".to_vec()].concat();
    let options = IndexOptions::default();
    let splits = Splits::new(
        &source,
        options.format.dialect,
        Boundary {
            byte: 0,
            line: 1,
            record: 0,
        },
        1,
    );
    splits.scan();
    let worker = index_chunks(&source, options, &splits, &AtomicUsize::new(0), &failure_barrier(), 1);
    assert_eq!(worker.failure.unwrap().1.kind(), ErrorKind::UnexpectedByteAfterQuote(b'y'));
    assert_eq!(worker.edges, []);
    assert_eq!(worker.blocks.len(), 0);
    assert!(worker.pieces.is_empty());
}

#[cfg(any(test, feature = "parallel"))]
#[test]
fn retrying_a_chunk_truncated_inside_post_quote_whitespace_discards_the_first_attempt() {
    use crate::config::{RecordEnding, Recovery, Syntax};
    let source = b"\"\"\t\t";
    let format = FormatOptions::CSV
        .record_ending(RecordEnding::Byte(b'\t'))
        .syntax(Syntax::Compatible(
            Recovery::QUOTING.union(Recovery::TRAILING_WHITESPACE_AFTER_QUOTE),
        ));
    format.validate().unwrap();
    assert!(parallel_index_supported(format));
    let options = IndexOptions {
        format,
        ..IndexOptions::default()
    };
    let splits = Splits::new(
        source,
        format.dialect,
        Boundary {
            byte: 0,
            line: 1,
            record: 0,
        },
        2,
    );
    splits.scan();
    assert_eq!(splits.chunk(0).unwrap().1, Some(3));
    let worker = index_chunks(source, options, &splits, &AtomicUsize::new(0), &failure_barrier(), 1);
    assert!(worker.failure.is_none());
    assert_eq!(worker.pieces.len(), 2);
    assert_eq!(worker.edges, [(0, 1), (3, 1)]);
    assert_eq!(worker.blocks.len(), 0);
    let positions = stitch_positions(&[worker], 1);
    assert_eq!(positions.iter().collect::<Vec<_>>(), [(0, 1), (3, 1)]);
}

#[cfg(any(test, feature = "parallel"))]
#[test]
fn aligned_chunk_records_use_whole_blocks_instead_of_two_spurious_edge_blocks() {
    let source = b"x\n".repeat(256);
    let options = IndexOptions::default();
    let splits = Splits::new(
        &source,
        options.format.dialect,
        Boundary {
            byte: 0,
            line: 1,
            record: 0,
        },
        1,
    );
    splits.scan();
    let worker = index_chunks(&source, options, &splits, &AtomicUsize::new(0), &failure_barrier(), 1);
    assert!(worker.failure.is_none());
    assert_eq!(worker.edges, []);
    assert_eq!(worker.blocks.len(), 256);
    assert_eq!(worker.pieces.len(), 1);
}

#[cfg(any(test, feature = "parallel"))]
#[test]
fn a_refused_index_worker_abandons_actual_split_state_before_joining() {
    let observed = Cell::new(false);
    crate::parallel::SPAWNS_BEFORE_REFUSAL.set(Some(1));
    let result = build_positions_parallel_checked(&b"x\n".repeat(256), IndexOptions::default(), 2, |splits| {
        observed.set(true);
        assert!(splits.chunk(0).is_none());
    });
    crate::parallel::SPAWNS_BEFORE_REFUSAL.set(None);
    assert_eq!(result.unwrap_err().kind(), ErrorKind::Io(io::ErrorKind::WouldBlock));
    assert!(observed.get());
}

#[cfg(any(test, feature = "parallel"))]
#[test]
fn dedicated_index_scanner_completes_summary_work() {
    let source = b"x\n".repeat(256);
    // Verify dedicated scanner completion directly without competing workers.
    let splits = Splits::new(
        &source,
        FormatOptions::CSV.dialect,
        Boundary {
            byte: 0,
            line: 1,
            record: 0,
        },
        INDEX_CHUNKS_PER_THREAD,
    );
    splits.scan();
    assert_eq!(splits.reached(), (source.len(), 256));

    // Also observe total scanner progress after joins under normal concurrent
    // scheduling without blocking worker creation.
    LAST_PARALLEL_SCANNER_REACHED.set(0);
    let (positions, _) = build_positions_parallel(&source, IndexOptions::default(), 1).unwrap();
    assert_eq!(positions.len(), 256);
    assert_eq!(LAST_PARALLEL_SCANNER_REACHED.get(), source.len());
}

#[test]
#[cfg_attr(
    miri,
    ignore = "filesystem integration runs natively and under cargo careful; in-memory reader and writer tests are the manual Miri targets"
)]
fn empty_file_builds_do_not_reserve_unused_position_tables() {
    let directory = tempfile::tempdir().unwrap();
    let source = directory.path().join("empty.csv");
    let target = directory.path().join("empty.idx");
    fs::write(&source, b"").unwrap();
    for format in [FormatOptions::CSV, FormatOptions::CSV.comment(Some(b'#'))] {
        _ = take_builder_reservation();
        let index = CsvIndex::build_path(
            &source,
            &target,
            IndexOptions {
                format,
                ..IndexOptions::default()
            },
        )
        .unwrap();
        assert!(index.is_empty());
        assert_eq!(take_builder_reservation(), Some((0, 0)));
    }
}

#[test]
fn decoding_uses_stack_or_exact_heap_buffer_capacity_at_the_file_size_boundary() {
    for length in [4095, 4096, 4097, 4098] {
        let bytes = vec![0; length];
        let error = CsvIndex::load_from(io::Cursor::new(bytes)).unwrap_err();
        assert_eq!(error.kind(), ErrorKind::InvalidIndex);
        assert_eq!(INDEX_HEAP_READ_CAPACITY.get(), (length > 4096).then_some(16 * 1024));
    }
}

#[test]
#[cfg_attr(
    miri,
    ignore = "filesystem integration runs natively and under cargo careful; in-memory reader and writer tests are the manual Miri targets"
)]
fn create_path_and_build_path_reject_identical_and_aliased_paths_without_modifying_source() {
    let directory = tempfile::tempdir().unwrap();
    let source = directory.path().join("source.csv");
    let hardlink = directory.path().join("hardlink.idx");
    let original = b"city\nBoston\nDenver\n";
    fs::write(&source, original).unwrap();
    fs::hard_link(&source, &hardlink).unwrap();

    #[cfg_attr(not(unix), expect(unused_mut, reason = "symlink aliases are only appended on Unix"))]
    let mut pairs = vec![
        (source.clone(), source.clone()),
        (directory.path().join("./source.csv"), source.clone()),
        (source.clone(), hardlink),
    ];

    #[cfg(unix)]
    {
        let symlink_path = directory.path().join("alias.idx");
        std::os::unix::fs::symlink(&source, &symlink_path).unwrap();
        pairs.push((source.clone(), symlink_path.clone()));
        pairs.push((symlink_path, source.clone()));
    }

    for (src, idx) in &pairs {
        let build_err = CsvIndex::build_path(src, idx, IndexOptions::default()).unwrap_err();
        assert_eq!(build_err.kind(), ErrorKind::Configuration);
        assert_eq!(build_err.to_string(), "source and index paths must name distinct files");

        let create_err = create_path(src, idx, IndexOptions::default()).err().unwrap();
        assert_eq!(create_err.kind(), ErrorKind::Configuration);
        assert_eq!(create_err.to_string(), "source and index paths must name distinct files");

        assert_eq!(fs::read(&source).unwrap(), original);
    }

    let valid_index = directory.path().join("source.idx");
    let mut reader = create_path(&source, &valid_index, IndexOptions::default()).unwrap();
    reader.verify().unwrap();
    assert_eq!(reader.len(), 3);
    assert_eq!(fs::read(&source).unwrap(), original);
}
