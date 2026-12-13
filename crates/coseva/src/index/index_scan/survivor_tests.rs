// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use std::io::BufReader;

use super::super::format::{INDEX_BLOCK_WIDTHS_INVALID, RECORD_LINES_INVALID, RECORD_OFFSET_EXCEEDS_SOURCE};
use super::super::{CsvIndex, IndexOptions};
use super::*;

#[test]
fn wide_ordinal_blocks_report_duplicate_zero_and_decreasing_offsets() {
    for span in [256, 65_536, 1u64 << 32] {
        let header = BlockHeader {
            offset: 3,
            line: 7,
            widths: Widths::new(span, None),
        };
        let width = header.widths.offset();
        for deltas in [[span, span], [span, span - 1], [0, span]] {
            let entries = deltas
                .into_iter()
                .flat_map(|delta| delta.to_le_bytes().into_iter().take(width))
                .collect::<Vec<_>>();
            let mut previous = None;
            let error = check_block(header, &entries, 3, span + 4, &mut previous).unwrap_err();
            assert_eq!(error.kind(), ErrorKind::InvalidIndex);
            assert_eq!(error.to_string(), RECORD_OFFSETS_NOT_INCREASING);
            assert_eq!(previous, None, "a rejected block does not advance validation");
        }
    }
}

#[test]
fn wide_ordinal_blocks_report_offset_overflow_instead_of_panicking() {
    for span in [256, 65_536, 1u64 << 32] {
        let header = BlockHeader {
            offset: u64::MAX - span + 1,
            line: 1,
            widths: Widths::new(span, None),
        };
        let entries = &span.to_le_bytes()[..header.widths.offset()];
        let mut previous = None;
        let error = check_block(header, entries, 2, u64::MAX, &mut previous).unwrap_err();
        assert_eq!(error.kind(), ErrorKind::InvalidIndex);
        assert_eq!(error.to_string(), "record position overflows");
        assert_eq!(previous, None);
    }
}

fn packed_pairs(widths: Widths, pairs: &[(u64, u64)]) -> Vec<u8> {
    let mut bytes = Vec::new();
    for &(offset, line) in pairs {
        bytes.extend_from_slice(&offset.to_le_bytes()[..widths.offset()]);
        bytes.extend_from_slice(&line.to_le_bytes()[..widths.line()]);
    }
    bytes
}

#[test]
fn multiline_blocks_validate_every_width_and_keep_the_final_absolute_position() {
    for offset_span in [0x79, 0x7856, 0x7856_3412, 0x0807_0605_0403_0201] {
        for line_span in [0x67, 0x6745, 0x6745_2301, 0x0706_0504_0302_0100] {
            let header = BlockHeader {
                offset: 19,
                line: 23,
                widths: Widths::new(offset_span, Some(line_span)),
            };
            let entries = packed_pairs(header.widths, &[(1, 1), (offset_span, line_span)]);
            let mut previous = Some((18, 22));
            let checked = check_block(header, &entries, 3, header.offset + offset_span + 1, &mut previous).unwrap();
            assert_eq!(checked.canonical(), header.widths);
            assert_eq!(previous, Some((header.offset + offset_span, header.line + line_span)));
        }
    }
}

#[test]
fn explicit_ordinal_lines_are_normalized_but_equal_lines_are_preserved() {
    for offset_span in [20, 500, 70_000, 1u64 << 33] {
        for deltas in [[1, 2], [0, 0], [1, 1], [0, 2], [3, 5]] {
            let header = BlockHeader {
                offset: 7,
                line: 11,
                widths: Widths::new(offset_span, Some(deltas[1])),
            };
            let entries = packed_pairs(header.widths, &[(1, deltas[0]), (offset_span, deltas[1])]);
            let mut previous = None;
            let checked = check_block(header, &entries, 3, offset_span + 8, &mut previous).unwrap();
            assert_eq!(
                checked.canonical(),
                Widths::new(offset_span, (deltas != [1, 2]).then_some(deltas[1]))
            );
            assert_eq!(previous, Some((offset_span + 7, deltas[1] + 11)));
        }
    }
}

#[test]
fn multiline_validation_rejects_independent_offset_and_line_corruption() {
    for span in [5, 500, 70_000, 1u64 << 33] {
        let header = BlockHeader {
            offset: 7,
            line: 11,
            widths: Widths::new(span, Some(span)),
        };
        for (pairs, message) in [
            ([(0, 1), (span, span)], RECORD_OFFSETS_NOT_INCREASING),
            ([(2, 1), (2, span)], RECORD_OFFSETS_NOT_INCREASING),
            ([(3, 1), (2, span)], RECORD_OFFSETS_NOT_INCREASING),
            ([(1, 3), (span, 2)], RECORD_LINES_INVALID),
        ] {
            let mut previous = Some((6, 10));
            let error = check_block(header, &packed_pairs(header.widths, &pairs), 3, span + 8, &mut previous).unwrap_err();
            assert_eq!(error.kind(), ErrorKind::InvalidIndex);
            assert_eq!(error.to_string(), message);
            assert_eq!(previous, Some((6, 10)));
        }
    }
}

#[test]
fn multiline_fallback_reports_line_overflow_and_out_of_source_offsets() {
    for (offset, line, source_len, message) in [
        (7, u64::MAX - 1, 100, "record position overflows"),
        (7, 11, 9, RECORD_OFFSET_EXCEEDS_SOURCE),
    ] {
        let header = BlockHeader {
            offset,
            line,
            widths: Widths::new(2, Some(1u64 << 33)),
        };
        let mut previous = None;
        let error = check_block(
            header,
            &packed_pairs(header.widths, &[(1, 1), (2, 2)]),
            3,
            source_len,
            &mut previous,
        )
        .unwrap_err();
        assert_eq!(error.kind(), ErrorKind::InvalidIndex);
        assert_eq!(error.to_string(), message);
        assert_eq!(previous, None);
    }
}

#[test]
fn large_directories_validate_all_batches_with_cached_and_keyed_hash_paths() {
    let source = b"x\n".repeat(65 * 64 + 3);
    let index = CsvIndex::build(&source, IndexOptions::default()).unwrap();
    let mut original = Vec::new();
    index.save_to(&mut original).unwrap();
    let layout = Layout::of(index.len() as u64, original.len() as u64).unwrap();
    let directory = FIXED_HEADER_BYTES + usize::try_from(layout.blocks_len).unwrap();
    for capacity in [1, 79, 16_384] {
        for cache_bytes in [0, 32 * DIRECTORY_ENTRY_BYTES, DIRECTORY_CACHE_BYTES] {
            for corrupt_block in [None, Some(0), Some(32), Some(65)] {
                let mut bytes = original.clone();
                if let Some(block) = corrupt_block {
                    bytes[directory + block * DIRECTORY_ENTRY_BYTES] ^= 1;
                }
                let length = bytes.len() as u64;
                let mut scan = IndexScan::begin(BufReader::with_capacity(capacity, bytes.as_slice()), length).unwrap();
                let mut records = 0;
                let result = scan.checked_blocks_with_cache(cache_bytes, |block| {
                    records += block.records();
                });
                assert_eq!(records, index.len());
                if corrupt_block.is_some() {
                    let error = result.unwrap_err();
                    assert_eq!(error.kind(), ErrorKind::InvalidIndex);
                    assert_eq!(error.to_string(), INDEX_DIRECTORY_MISMATCH);
                } else {
                    result.unwrap();
                    scan.finish().unwrap();
                }
            }
        }
    }
}

#[test]
fn multiline_offsets_at_the_source_end_are_not_valid_record_starts() {
    for (offset_span, line_span) in [(2, 2), (500, 300), (70_000, 65_536)] {
        let header = BlockHeader {
            offset: 7,
            line: 11,
            widths: Widths::new(offset_span, Some(line_span)),
        };
        for pairs in [vec![(offset_span, line_span)], vec![(1, 1), (offset_span, line_span)]] {
            let entries = packed_pairs(header.widths, &pairs);
            let mut previous = Some((6, 10));
            let error = check_block(header, &entries, pairs.len() + 1, 7 + offset_span, &mut previous).unwrap_err();
            assert_eq!(error.kind(), ErrorKind::InvalidIndex);
            assert_eq!(error.to_string(), RECORD_OFFSET_EXCEEDS_SOURCE);
            assert_eq!(previous, Some((6, 10)));
        }
    }
}

#[test]
fn prefetched_unconsumed_body_bytes_prevent_scan_finalization() {
    let source = b"a\nb\nc\n";
    let index = CsvIndex::build(source, IndexOptions::default()).unwrap();
    let mut bytes = Vec::new();
    index.save_to(&mut bytes).unwrap();
    let mut scan = IndexScan::begin(io::Cursor::new(&bytes), bytes.len() as u64).unwrap();
    assert_ne!(scan.reader.fill_buf().unwrap(), b"");
    assert_eq!(scan.reader.remaining, 0);
    let error = scan.finish().unwrap_err();
    assert_eq!(error.kind(), ErrorKind::InvalidIndex);
    assert_eq!(error.to_string(), LOCATION_TABLE_LENGTH_MISMATCH);
}

#[test]
fn digest_reader_hashes_each_body_byte_once_and_leaves_the_trailer_unconsumed() {
    for capacity in [1, 7, 128] {
        let body = b"body with distinct bytes";
        let trailer = b"trailer is not body";
        let bytes = [body.as_slice(), trailer.as_slice()].concat();
        let mut reader = DigestReader {
            inner: BufReader::with_capacity(capacity, io::Cursor::new(bytes)),
            hasher: None,
            oneshot: None,
            remaining: body.len() as u64,
            pending: 0,
        };
        assert_eq!(reader.read(&mut []).unwrap(), 0);
        let first = reader.fill_buf().unwrap().to_vec();
        assert_eq!(reader.fill_buf().unwrap(), first);
        let mut stored = Vec::new();
        reader.read_to_end(&mut stored).unwrap();
        assert_eq!(stored, body);
        assert_eq!(reader.digest(), hash_bytes(body));
        assert_eq!(reader.fill_buf().unwrap(), b"");
        assert_eq!(reader.digest(), hash_bytes(body));
        let mut rest = Vec::new();
        reader.inner.read_to_end(&mut rest).unwrap();
        assert_eq!(rest, trailer);
    }
}

struct FailOnceAt {
    inner: io::Cursor<Vec<u8>>,
    at: usize,
    error: io::ErrorKind,
    failed: bool,
}

impl Read for FailOnceAt {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let bytes = self.fill_buf()?;
        let len = bytes.len().min(buf.len());
        buf[..len].copy_from_slice(&bytes[..len]);
        self.consume(len);
        Ok(len)
    }
}

impl BufRead for FailOnceAt {
    fn fill_buf(&mut self) -> io::Result<&[u8]> {
        let pos = usize::try_from(self.inner.position()).unwrap();
        if !self.failed && pos == self.at {
            self.failed = true;
            return Err(io::Error::new(self.error, "scan read failed"));
        }
        let available = self.inner.fill_buf()?;
        let len = if !self.failed && pos < self.at {
            available.len().min(self.at - pos)
        } else {
            available.len()
        };
        Ok(&available[..len])
    }

    fn consume(&mut self, amount: usize) {
        self.inner.consume(amount);
    }
}

#[test]
fn scanning_retries_interruptions_but_propagates_block_and_directory_io_errors() {
    let source = b"x\n".repeat(65 * BLOCK_RECORDS + 3);
    let index = CsvIndex::build(&source, IndexOptions::default()).unwrap();
    let mut bytes = Vec::new();
    index.save_to(&mut bytes).unwrap();
    let layout = Layout::of(index.len() as u64, bytes.len() as u64).unwrap();
    let directory = FIXED_HEADER_BYTES + usize::try_from(layout.blocks_len).unwrap();
    for at in [
        FIXED_HEADER_BYTES,
        FIXED_HEADER_BYTES + 1,
        FIXED_HEADER_BYTES + BLOCK_HEADER_BYTES,
        directory,
        directory + 1,
        directory + 32 * DIRECTORY_ENTRY_BYTES,
    ] {
        for cache in [0, DIRECTORY_CACHE_BYTES] {
            for error in [io::ErrorKind::Interrupted, io::ErrorKind::PermissionDenied] {
                let reader = FailOnceAt {
                    inner: io::Cursor::new(bytes.clone()),
                    at,
                    error,
                    failed: false,
                };
                let mut scan = IndexScan::begin(reader, bytes.len() as u64).unwrap();
                let mut records = 0;
                let result = scan.checked_blocks_with_cache(cache, |block| {
                    records += block.records();
                });
                if error == io::ErrorKind::Interrupted {
                    result.unwrap();
                    scan.finish().unwrap();
                    assert_eq!(records, index.len());
                } else {
                    let error = result.unwrap_err();
                    assert_eq!(error.kind(), ErrorKind::Io(io::ErrorKind::PermissionDenied));
                    assert_eq!(error.into_io_error().unwrap().to_string(), "scan read failed");
                }
            }
        }
    }
}

#[test]
fn failed_stack_buffer_refills_do_not_replay_stale_bytes() {
    let mut reader = StackBufReader::new(FailOnceAt {
        inner: io::Cursor::new(b"firstsecond".to_vec()),
        at: 5,
        error: io::ErrorKind::PermissionDenied,
        failed: false,
    });
    let mut first = [0; 5];
    reader.read_exact(&mut first).unwrap();
    assert_eq!(&first, b"first");
    let error = reader.fill_buf().unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::PermissionDenied);
    let mut rest = Vec::new();
    reader.read_to_end(&mut rest).unwrap();
    assert_eq!(rest, b"second");
}

#[test]
fn empty_and_exhausted_digest_reads_do_not_touch_failing_input() {
    for at in [0, 3] {
        let mut reader = DigestReader {
            inner: FailOnceAt {
                inner: io::Cursor::new(b"body and trailer".to_vec()),
                at,
                error: io::ErrorKind::PermissionDenied,
                failed: false,
            },
            hasher: None,
            oneshot: None,
            remaining: 3,
            pending: 0,
        };
        assert_eq!(reader.read(&mut []).unwrap(), 0);
        assert!(!reader.inner.failed);
        if at == 0 {
            assert_eq!(reader.read(&mut [0; 1]).unwrap_err().kind(), io::ErrorKind::PermissionDenied);
        } else {
            let mut body = Vec::new();
            reader.read_to_end(&mut body).unwrap();
            assert_eq!(body, b"bod");
            assert_eq!(reader.digest(), hash_bytes(b"bod"));
            assert!(!reader.inner.failed);
        }
    }
}

#[test]
fn corrupt_block_headers_and_entries_fail_in_buffered_and_split_scans() {
    let index = CsvIndex::build(b"x\n".repeat(67), IndexOptions::default()).unwrap();
    let mut original = Vec::new();
    index.save_to(&mut original).unwrap();
    for (byte, value, message) in [
        (FIXED_HEADER_BYTES + 16, 0xFF, format!("{INDEX_BLOCK_WIDTHS_INVALID} (0xff)")),
        (FIXED_HEADER_BYTES + 8, 0, RECORD_LINES_INVALID.to_owned()),
        (FIXED_HEADER_BYTES + BLOCK_HEADER_BYTES, 0, RECORD_OFFSETS_NOT_INCREASING.to_owned()),
    ] {
        let mut bytes = original.clone();
        bytes[byte] = value;
        for capacity in [1, 79, 16_384] {
            let mut scan = IndexScan::begin(BufReader::with_capacity(capacity, bytes.as_slice()), bytes.len() as u64).unwrap();
            let error = scan.verify_positions().unwrap_err();
            assert_eq!(error.kind(), ErrorKind::InvalidIndex);
            assert_eq!(error.to_string(), format!("index block 0 at offset 0: {message}"));
        }
    }
}

#[test]
fn directory_hashes_use_both_domain_separated_halves_of_the_per_index_secret() {
    let state = RandomState::new();
    let mut expected = Vec::new();
    expected.extend_from_slice(&state.hash_one(0_u64).to_le_bytes());
    expected.extend_from_slice(&state.hash_one(1_u64).to_le_bytes());
    let mut hash = KeyedDirHash::with_state(&state);
    assert_eq!(hash.key.as_slice(), expected);
    let mut stored = hash.stored_hasher();
    for position in [0_u64, 17, 91] {
        hash.push(position);
        stored.update(&position.to_le_bytes());
    }
    assert_eq!(stored.digest128(), hash.finish_expected());
}

#[test]
fn fully_buffered_digest_bodies_hash_the_body_and_preserve_the_trailer() {
    let body = b"an entire index body";
    let trailer = b"trailer";
    let bytes = [body.as_slice(), trailer.as_slice()].concat();
    let mut reader = DigestReader {
        inner: io::Cursor::new(bytes),
        hasher: None,
        oneshot: None,
        remaining: body.len() as u64,
        pending: 0,
    };
    assert_eq!(reader.fill_buf().unwrap(), body);
    reader.consume(body.len());
    assert_eq!(reader.digest(), hash_bytes(body));
    let mut rest = Vec::new();
    reader.inner.read_to_end(&mut rest).unwrap();
    assert_eq!(rest, trailer);
}

#[test]
fn supported_multiline_widths_do_not_reparse_each_packed_entry() {
    for (offset, line) in [(7, 7), (300, 7), (300, 300), (70_000, 7), (70_000, 300), (70_000, 70_000)] {
        let header = BlockHeader {
            offset: 19,
            line: 23,
            widths: Widths::new(offset, Some(line)),
        };
        let entries = packed_pairs(header.widths, &[(1, 1), (offset, line)]);
        FALLBACK_ENTRIES.set(0);
        let mut previous = None;
        assert_eq!(
            check_block(header, &entries, 3, 20 + offset, &mut previous).unwrap().canonical(),
            header.widths
        );
        assert_eq!(previous, Some((19 + offset, 23 + line)));
        assert_eq!(
            FALLBACK_ENTRIES.get(),
            0,
            "supported packed widths should not run per-entry decoding"
        );
    }
    let header = BlockHeader {
        offset: 19,
        line: 23,
        widths: Widths::new(7, None),
    };
    FALLBACK_ENTRIES.set(0);
    let mut previous = None;
    check_block(header, &[1, 7], 3, 27, &mut previous).unwrap();
    assert_eq!(FALLBACK_ENTRIES.get(), 0);
}

#[test]
fn fallback_widths_use_deltas_at_every_encoding_boundary_not_absolute_positions() {
    for delta in [255_u64, 256, 65_535, 65_536, u64::from(u32::MAX), u64::from(u32::MAX) + 1] {
        let header = BlockHeader {
            offset: 19,
            line: 23,
            widths: Widths::new(delta, Some(delta)),
        };
        let entries = packed_pairs(header.widths, &[(1, 0), (delta, delta)]);
        let mut previous = None;
        assert_eq!(
            check_block(header, &entries, 3, delta + 20, &mut previous).unwrap().canonical(),
            header.widths
        );
        assert_eq!(previous, Some((delta + 19, delta + 23)));
    }
}

#[test]
fn packed_multiline_blocks_reject_offsets_beyond_not_only_at_the_source_end() {
    for span in [2, 500, 70_000] {
        let header = BlockHeader {
            offset: 7,
            line: 11,
            widths: Widths::new(span, Some(span)),
        };
        let mut previous = None;
        let error = check_block(header, &packed_pairs(header.widths, &[(span, span)]), 2, span + 6, &mut previous).unwrap_err();
        assert_eq!(error.kind(), ErrorKind::InvalidIndex);
        assert_eq!(error.to_string(), RECORD_OFFSET_EXCEEDS_SOURCE);
        assert_eq!(previous, None);
    }
}

fn stored_index_with_blocks(blocks: usize) -> Vec<u8> {
    let index = CsvIndex::build(b"x\n".repeat(blocks * BLOCK_RECORDS), IndexOptions::default()).unwrap();
    let mut bytes = Vec::new();
    index.save_to(&mut bytes).unwrap();
    bytes
}

#[test]
fn directory_storage_respects_the_inline_boundary_and_the_actual_heap_budget() {
    for blocks in [31, 32, 33] {
        let bytes = stored_index_with_blocks(blocks);
        for budget in [
            blocks * DIRECTORY_ENTRY_BYTES - 1,
            blocks * DIRECTORY_ENTRY_BYTES,
            blocks * DIRECTORY_ENTRY_BYTES + 1,
        ] {
            let mut scan = IndexScan::begin(io::Cursor::new(&bytes), bytes.len() as u64).unwrap();
            scan.checked_blocks_with_cache(budget, |_| {}).unwrap();
            scan.finish().unwrap();
            let expected = if budget < blocks * DIRECTORY_ENTRY_BYTES {
                (0, 0)
            } else if blocks <= INLINE_DIRECTORY_CACHE_ENTRIES {
                (0, blocks)
            } else {
                (blocks, blocks)
            };
            assert_eq!(DIRECTORY_STORAGE.get(), expected, "blocks={blocks}, budget={budget}");
        }
    }
}

#[test]
fn the_default_budget_caches_a_directory_that_fits_it_exactly() {
    let blocks = DIRECTORY_CACHE_BYTES / DIRECTORY_ENTRY_BYTES;
    let bytes = stored_index_with_blocks(blocks);
    let mut scan = IndexScan::begin(io::Cursor::new(&bytes), bytes.len() as u64).unwrap();
    scan.checked_blocks(|_| {}).unwrap();
    assert_eq!(DIRECTORY_STORAGE.get(), (blocks, blocks));
    scan.finish().unwrap();
}

#[test]
fn buffered_blocks_and_directories_recover_from_interruptions_without_scratch_reads() {
    for blocks in [1, 3] {
        let bytes = stored_index_with_blocks(blocks);
        let layout = Layout::of((blocks * BLOCK_RECORDS) as u64, bytes.len() as u64).unwrap();
        for at in [FIXED_HEADER_BYTES, FIXED_HEADER_BYTES + usize::try_from(layout.blocks_len).unwrap()] {
            let reader = FailOnceAt {
                inner: io::Cursor::new(bytes.clone()),
                at,
                error: io::ErrorKind::Interrupted,
                failed: false,
            };
            let mut scan = IndexScan::begin(reader, bytes.len() as u64).unwrap();
            DIGEST_READ_REQUESTS.set(0);
            scan.verify_positions().unwrap();
            assert_eq!(DIGEST_READ_REQUESTS.get(), 0);
            scan.finish().unwrap();
        }
    }
}

#[test]
fn narrow_count_scans_validate_large_directories_and_bound_split_read_batches() {
    let blocks = 257;
    let bytes = stored_index_with_blocks(blocks);
    for capacity in [1, bytes.len()] {
        let mut scan = IndexScan::begin(BufReader::with_capacity(capacity, bytes.as_slice()), bytes.len() as u64).unwrap();
        DIRECTORY_SCRATCH_READS.set((0, 0));
        scan.checked_blocks_with_cache_as::<u8>(DIRECTORY_CACHE_BYTES, |_| {}).unwrap();
        if capacity == 1 {
            let batch = (BLOCK_HEADER_BYTES + (BLOCK_RECORDS - 1) * MAX_ENTRY_BYTES) / DIRECTORY_ENTRY_BYTES;
            assert_eq!(
                DIRECTORY_SCRATCH_READS.get(),
                (blocks.div_ceil(batch), batch * DIRECTORY_ENTRY_BYTES)
            );
        } else {
            assert_eq!(DIRECTORY_SCRATCH_READS.get(), (0, 0));
        }
        scan.finish().unwrap();
    }
}

struct BoundedBuffer {
    inner: io::Cursor<Vec<u8>>,
    fills: usize,
}

impl Read for BoundedBuffer {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.inner.read(buf)
    }
}

impl BufRead for BoundedBuffer {
    fn fill_buf(&mut self) -> io::Result<&[u8]> {
        self.fills += 1;
        assert!(
            self.fills <= 8,
            "scanning must consume buffered bytes rather than revisit the same directory indefinitely"
        );
        self.inner.fill_buf()
    }

    fn consume(&mut self, amount: usize) {
        self.inner.consume(amount);
    }
}

#[test]
fn directory_scanning_makes_bounded_progress_through_prefetched_bytes() {
    let bytes = stored_index_with_blocks(3);
    let length = bytes.len() as u64;
    let mut scan = IndexScan::begin(
        BoundedBuffer {
            inner: io::Cursor::new(bytes),
            fills: 0,
        },
        length,
    )
    .unwrap();
    scan.verify_positions().unwrap();
    scan.finish().unwrap();
}
