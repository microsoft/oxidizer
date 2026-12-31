// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use core::array::from_fn;
use std::io;

use super::*;
use crate::config::{FormatOptions, Limits};
use crate::index::CsvIndexReader;
use crate::index::format::{HASH_BYTES, INDEX_BLOCK_WIDTHS_INVALID, encode_header};

/// Find `(blocks, width_sum)` for a sequence of full plain-line blocks whose
/// encoded size leaves exactly `remaining` bytes free in `WriteBuf`.
///
/// Each full plain-line block writes `BLOCK_HEADER_BYTES` plus `BLOCK_RECORDS - 1`
/// offset deltas of width 1, 2, or 4 bytes. Because width 3 does not exist, a
/// sum `w` across `k` blocks is realizable using `{1, 2, 4}` iff `k <= w <= 4*k`
/// and `w != 4*k - 1` (reaching `4*k - 1` would require replacing one `4` with a
/// `3`, whereas `4*k - 2` uses a `2`, `4*k - 3` uses a `1`, and every smaller
/// sum down to `k` can be formed greedily).
fn full_block_plan(remaining: usize) -> Option<(usize, usize)> {
    let target = WRITE_BUFFER_BYTES.checked_sub(FIXED_HEADER_BYTES + remaining)?;
    (1..=target / (BLOCK_HEADER_BYTES + BLOCK_RECORDS - 1)).find_map(|blocks| {
        let payload = target.checked_sub(blocks * BLOCK_HEADER_BYTES)?;
        (payload % (BLOCK_RECORDS - 1) == 0
            && (blocks..=4 * blocks).contains(&(payload / (BLOCK_RECORDS - 1)))
            && payload / (BLOCK_RECORDS - 1) != 4 * blocks - 1)
            .then_some((blocks, payload / (BLOCK_RECORDS - 1)))
    })
}

/// Choose per-block plain-offset delta widths from `{1, 2, 4}` whose encoded
/// full blocks leave exactly `remaining` bytes free in `WriteBuf`.
fn plan_plain_block_widths(remaining: usize) -> Vec<usize> {
    let (blocks, mut widths) = full_block_plan(remaining).expect("reachable complete-block encoding at the requested buffer boundary");
    let mut plan = Vec::with_capacity(blocks);
    for block in 0..blocks {
        let left = blocks - block - 1;
        let width = [4, 2, 1]
            .into_iter()
            .find(|&width| {
                widths
                    .checked_sub(width)
                    .is_some_and(|rem| (left..=4 * left).contains(&rem) && (left == 0 || rem != 4 * left - 1))
            })
            .expect("remaining sum satisfies the {1, 2, 4} reachability invariant");
        widths -= width;
        plan.push(width);
    }
    plan
}

fn fill_to_remaining(writer: &mut EntryWriter<'_, &mut FallibleIndex>, remaining: usize) -> u64 {
    let mut offset = 0;
    for (block, width) in plan_plain_block_widths(remaining).into_iter().enumerate() {
        let step = 1u64 << (8 * (width - 1));
        let offsets = from_fn(|i| offset + i as u64 * step);
        writer.push_plain_block(&offsets, (block * BLOCK_RECORDS + 1) as u64).unwrap();
        offset = offsets[BLOCK_RECORDS - 1] + step;
    }
    assert_eq!(writer.buf.remaining(), remaining);
    assert_eq!(writer.index.writes, 0);
    offset
}

#[test]
fn complete_block_writes_flush_only_below_the_worst_case_space_boundary() {
    for plain in [false, true] {
        for remaining in [MAX_BLOCK_BYTES - 1, MAX_BLOCK_BYTES, MAX_BLOCK_BYTES + 1] {
            let mut sink = FallibleIndex::default();
            EntryWriter::with_stack(&mut sink, |mut writer| {
                let offset = fill_to_remaining(&mut writer, remaining);
                let before = writer.count();
                if plain {
                    let offsets = from_fn(|i| offset + i as u64 * 2);
                    writer.push_plain_block(&offsets, before + 1).unwrap();
                } else {
                    for i in 0..BLOCK_RECORDS as u64 {
                        writer.push(offset + i * 2, before + i + 1).unwrap();
                    }
                }
                assert_eq!(writer.index.writes, usize::from(remaining < MAX_BLOCK_BYTES));
                assert_eq!(writer.count(), before + BLOCK_RECORDS as u64);
                assert!(writer.is_block_aligned());
            });
        }
    }
}

#[test]
fn block_flush_errors_preserve_the_original_io_cause_and_stop_writing() {
    for partial in [false, true] {
        let mut sink = FallibleIndex::default();
        let error = EntryWriter::with_stack(&mut sink, |mut writer| {
            let offset = fill_to_remaining(&mut writer, MAX_BLOCK_BYTES - 1);
            writer.index.fail_write = Some(1);
            let first_line = writer.count() + 1;
            if partial {
                writer.push(offset, first_line).unwrap();
                let count = usize::try_from(writer.count()).unwrap();
                writer.finish_with_meta(&header(count, 2)).err().expect("final flush fails")
            } else {
                let offsets = from_fn(|i| offset + i as u64 * 2);
                writer.push_plain_block(&offsets, first_line).unwrap_err()
            }
        });
        assert_io_failure(error, "index write failed");
        assert_eq!(sink.writes, 1);
        assert_eq!(sink.inner.get_ref().as_slice(), b"");
    }
}

#[test]
fn finalization_coalesces_only_indexes_whose_directory_and_trailer_fit() {
    for pending in [1u64, 63] {
        let mut sink = FallibleIndex::default();
        let (before, source_len) = EntryWriter::with_stack(&mut sink, |mut writer| {
            let offset = fill_to_remaining(&mut writer, MAX_BLOCK_BYTES);
            let before = writer.count();
            let step = 1u64 << 56;
            for i in 0..pending {
                writer.push(offset + i * step, before + 1 + i * step).unwrap();
            }
            assert_eq!(writer.index.writes, 0);
            let source_len = offset + (pending - 1) * step + 2;
            let header = encode_header(source_len, [0; HASH_BYTES], FormatOptions::CSV, Limits::DEFAULT, writer.count());
            writer.finish_with_meta(&header).unwrap();
            (before, source_len)
        });
        if pending == 1 {
            assert_eq!(sink.writes, 1);
        } else {
            assert!(sink.writes > 1, "oversized directory/trailer must fall back to streamed writes");
        }
        let step = 1u64 << 56;
        let mut reader = CsvIndexReader::new(sink.inner).unwrap();
        reader.verify().unwrap();
        assert_eq!(reader.len(), before + pending);
        let last = usize::try_from(before + pending - 1).unwrap();
        assert_eq!(reader.record_offset(last).unwrap(), Some(source_len - 2));
        assert_eq!(reader.record_line(last).unwrap(), Some(before + 1 + (pending - 1) * step));
    }
}

#[test]
fn directory_and_trailer_coalescing_observes_the_exact_remaining_byte_boundary() {
    for margin in [-1isize, 0, 1] {
        let (remaining, pending, width) = (MAX_BLOCK_BYTES..WRITE_BUFFER_BYTES)
            .find_map(|remaining| {
                let (blocks, _) = full_block_plan(remaining)?;
                let required = ((blocks + 1) * DIRECTORY_ENTRY_BYTES + TRAILER_BYTES).checked_add_signed(margin)?;
                let payload = remaining.checked_sub(required + BLOCK_HEADER_BYTES)?;
                (2..BLOCK_RECORDS).find_map(|pending| {
                    let width = payload / (pending - 1);
                    (payload % (pending - 1) == 0 && [1, 2, 3, 4, 5, 6, 8, 9, 10, 12, 16].contains(&width))
                        .then_some((remaining, pending, width))
                })
            })
            .expect("a real encoded index at this finalization boundary");
        let mut sink = FallibleIndex::default();
        let (count, last_offset, last_line) = EntryWriter::with_stack(&mut sink, |mut writer| {
            let offset = fill_to_remaining(&mut writer, remaining);
            let first_line = writer.count() + 1;
            let offset_width = [8, 4, 2, 1].into_iter().find(|&w| w <= width).unwrap();
            let line_width = width - offset_width;
            let offset_step = 1u64 << (8 * (offset_width - 1));
            let line_step = if line_width == 0 {
                1
            } else {
                (1u64 << (8 * (line_width - 1))).max(2)
            };
            for i in 0..pending as u64 {
                writer.push(offset + i * offset_step, first_line + i * line_step).unwrap();
            }
            let last_offset = offset + (pending as u64 - 1) * offset_step;
            let last_line = first_line + (pending as u64 - 1) * line_step;
            let source_len = last_offset + 2;
            let count = writer.count();
            let header = encode_header(source_len, [0; HASH_BYTES], FormatOptions::CSV, Limits::DEFAULT, count);
            writer.finish_with_meta(&header).unwrap();
            (count, last_offset, last_line)
        });
        if margin >= 0 {
            assert_eq!(sink.writes, 1, "margin {margin} should coalesce into one write");
        } else {
            assert!(sink.writes > 1, "margin {margin} should fall back to multi-write finalization");
        }
        let mut reader = CsvIndexReader::new(sink.inner).unwrap();
        reader.verify().unwrap();
        let total = usize::try_from(count).unwrap();
        assert_eq!(reader.len(), count);
        assert_eq!(reader.record_offset(0).unwrap(), Some(0));
        assert_eq!(reader.record_line(0).unwrap(), Some(1));
        assert_eq!(reader.record_offset(total - 1).unwrap(), Some(last_offset));
        assert_eq!(reader.record_line(total - 1).unwrap(), Some(last_line));
    }
}

#[derive(Default)]
struct FallibleIndex {
    inner: io::Cursor<Vec<u8>>,
    writes: usize,
    fail_write: Option<usize>,
    fail_flush: bool,
    write_sizes: Vec<usize>,
}

impl Read for FallibleIndex {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.inner.read(buf)
    }
}

impl Seek for FallibleIndex {
    fn seek(&mut self, pos: SeekFrom) -> io::Result<u64> {
        self.inner.seek(pos)
    }
}

impl Write for FallibleIndex {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.writes += 1;
        self.write_sizes.push(buf.len());
        if self.fail_write == Some(self.writes) {
            return Err(io::Error::new(io::ErrorKind::PermissionDenied, "index write failed"));
        }
        self.inner.write(buf)
    }

    fn flush(&mut self) -> io::Result<()> {
        if self.fail_flush {
            return Err(io::Error::new(io::ErrorKind::PermissionDenied, "index flush failed"));
        }
        Ok(())
    }
}

fn header(records: usize, step: u64) -> [u8; FIXED_HEADER_BYTES] {
    encode_header(
        records as u64 * step,
        [0; HASH_BYTES],
        FormatOptions::CSV,
        Limits::DEFAULT,
        records as u64,
    )
}

fn positions(records: usize, step: u64) -> Positions {
    (0..records).map(|record| (record as u64 * step, record as u64 + 1)).collect()
}

fn assert_io_failure(error: Error, message: &str) {
    assert_eq!(error.kind(), ErrorKind::Io(io::ErrorKind::PermissionDenied));
    assert_eq!(error.into_io_error().unwrap().to_string(), message);
}

#[test]
fn saving_propagates_each_buffered_write_and_flush_failure() {
    for (records, step) in [(3, 2), (5_860, 2), (6_400, 2), (20_000, 65_536)] {
        let positions = positions(records, step);
        let header = header(records, step);
        let mut complete = FallibleIndex::default();
        save_index_to(&mut complete, &header, &positions).unwrap();
        for fail_write in 1..=complete.writes {
            let mut failing = FallibleIndex {
                fail_write: Some(fail_write),
                ..FallibleIndex::default()
            };
            let error = save_index_to(&mut failing, &header, &positions).unwrap_err();
            assert_io_failure(error, "index write failed");
            assert_eq!(failing.writes, fail_write, "stop at the first failed write");
        }
        let mut failing = FallibleIndex {
            fail_flush: true,
            ..FallibleIndex::default()
        };
        assert_io_failure(save_index_to(&mut failing, &header, &positions).unwrap_err(), "index flush failed");
        assert_eq!(failing.inner.into_inner(), complete.inner.into_inner());
    }
}

fn stream(mut sink: FallibleIndex, records: usize) -> Result<FallibleIndex, Error> {
    EntryWriter::with_stack(&mut sink, |mut writer| {
        for record in 0..records {
            writer.push(record as u64 * 2, record as u64 + 1)?;
        }
        writer.finish_with_meta(&header(records, 2))?;
        Ok::<(), Error>(())
    })?;
    Ok(sink)
}

#[test]
fn streaming_propagates_failures_during_push_and_finalization() {
    for records in [3, 20_000] {
        let complete = stream(FallibleIndex::default(), records).unwrap();
        for fail_write in 1..=complete.writes {
            let error = stream(
                FallibleIndex {
                    fail_write: Some(fail_write),
                    ..FallibleIndex::default()
                },
                records,
            )
            .err()
            .unwrap();
            assert_io_failure(error, "index write failed");
        }
        let error = stream(
            FallibleIndex {
                fail_flush: true,
                ..FallibleIndex::default()
            },
            records,
        )
        .err()
        .unwrap();
        assert_io_failure(error, "index flush failed");
    }
}

#[test]
fn trailer_checksums_survive_exact_fit_and_split_buffer_boundaries() {
    for remaining in [TRAILER_BYTES, TRAILER_BYTES - 1] {
        let records = (1..WRITE_BUFFER_BYTES)
            .find(|&records: &usize| {
                let blocks = records.div_ceil(BLOCK_RECORDS);
                let body = blocks * BLOCK_HEADER_BYTES + records - blocks;
                FIXED_HEADER_BYTES + body + blocks * DIRECTORY_ENTRY_BYTES == WRITE_BUFFER_BYTES - remaining
            })
            .expect("a plain index at the requested buffer boundary");
        let stored = positions(records, 2);
        let mut whole = Vec::new();
        save_index_to(&mut whole, &header(records, 2), &stored).unwrap();
        let mut measured = FallibleIndex::default();
        save_index_to(&mut measured, &header(records, 2), &stored).unwrap();
        assert_eq!(measured.writes, if remaining == TRAILER_BYTES { 1 } else { 2 });
        assert_eq!(measured.inner.get_ref(), &whole);
        let streamed = stream(FallibleIndex::default(), records).unwrap().inner.into_inner();
        assert_eq!(whole, streamed, "{remaining} bytes before the trailer");
        let mut reader = CsvIndexReader::new(io::Cursor::new(whole)).unwrap();
        reader.verify().unwrap();
        assert_eq!(reader.record_line(records - 1).unwrap(), Some(records as u64));
    }
}

#[test]
fn saved_block_headers_preserve_exact_fit_buffers_and_propagate_flush_errors() {
    for remaining in [0, 1, BLOCK_HEADER_BYTES - 1] {
        let mut values = Vec::new();
        let mut offset = 0;
        for width in plan_plain_block_widths(remaining) {
            let step = 1u64 << (8 * (width - 1));
            for i in 0..BLOCK_RECORDS {
                values.push((offset + i as u64 * step, (values.len() + 1) as u64));
            }
            offset = values.last().unwrap().0 + step;
        }
        values.push((offset, (values.len() + 1) as u64));
        let stored: Positions = values.iter().copied().collect();
        let header = encode_header(
            offset + 2,
            [0; HASH_BYTES],
            FormatOptions::CSV,
            Limits::DEFAULT,
            values.len() as u64,
        );
        let mut complete = FallibleIndex::default();
        save_index_to(&mut complete, &header, &stored).unwrap();
        assert_eq!(complete.write_sizes[0], WRITE_BUFFER_BYTES - remaining);
        CsvIndexReader::new(complete.inner).unwrap().verify().unwrap();
        let mut failed = FallibleIndex {
            fail_write: Some(1),
            ..FallibleIndex::default()
        };
        assert_io_failure(save_index_to(&mut failed, &header, &stored).unwrap_err(), "index write failed");
        assert_eq!(failed.writes, 1);
        assert_eq!(failed.inner.get_ref().as_slice(), b"");
    }
}

#[test]
fn directory_cache_preserves_offsets_and_refuses_entries_past_its_bound() {
    let mut directory = DirectoryCache::new();
    let mut expected = Vec::new();
    for block in 0..DIRECTORY_BUFFER_BYTES / DIRECTORY_ENTRY_BYTES {
        let offset = 0x0807_0605_0403_0201u64 + block as u64 * 1031;
        expected.extend_from_slice(&offset.to_le_bytes());
        assert!(directory.push(offset));
        if block < INLINE_DIRECTORY_BYTES / DIRECTORY_ENTRY_BYTES {
            assert!(matches!(directory, DirectoryCache::Inline(_)));
        } else {
            assert!(matches!(directory, DirectoryCache::Heap(_)));
        }
        if [31, 32, 33].contains(&block) {
            assert_eq!(directory.as_slice(), expected);
        }
    }
    for offset in [0, u64::MAX] {
        assert!(!directory.push(offset));
        assert_eq!(directory.as_slice(), expected);
    }
}

#[test]
fn record_counter_overflows_are_errors_for_both_push_paths() {
    for plain in [false, true] {
        EntryWriter::with_stack(io::Cursor::new(Vec::new()), |mut writer| {
            writer.count = u64::MAX;
            let error = if plain {
                writer.push_plain_block(&from_fn(|i| i as u64), 1)
            } else {
                writer.push(0, 1)
            }
            .unwrap_err();
            assert_eq!(error.kind(), ErrorKind::InvalidIndex);
            assert_eq!(error.to_string(), TOO_MANY_RECORDS);
            assert_eq!(writer.count, u64::MAX);
            assert_eq!(writer.pending.len(), 0);
            assert_eq!(writer.index.get_ref().as_slice(), b"");
        });
    }
}

#[test]
fn directory_extent_overflows_propagate_in_flushed_finalization() {
    EntryWriter::with_stack(io::Cursor::new(Vec::new()), |mut writer| {
        writer.blocks_len = u64::MAX;
        writer.flushed = true;
        assert!(writer.directory.as_mut().unwrap().push(0));
        let error = writer.finish_with_meta(&header(0, 2)).expect_err("extent overflow");
        assert_eq!(error.kind(), ErrorKind::InvalidIndex);
        assert_eq!(error.to_string(), INDEX_LENGTH_OVERFLOW);
    });
}

#[test]
fn uncached_directories_match_saved_indexes_across_read_buffer_boundaries() {
    for (records, step) in [(1, 2), (65, 65_536), (64 * 1000 + 3, 65_536)] {
        let stored = positions(records, step);
        let header = header(records, step);
        let mut expected = Vec::new();
        save_index_to(&mut expected, &header, &stored).unwrap();
        let actual = EntryWriter::with_stack(io::Cursor::new(Vec::new()), |mut writer| {
            writer.directory = None;
            for (offset, line) in stored.iter() {
                writer.push(offset, line).unwrap();
            }
            writer.finish(&header).unwrap().into_inner()
        });
        assert_eq!(actual, expected);
        let mut reader = CsvIndexReader::new(io::Cursor::new(actual)).unwrap();
        reader.verify().unwrap();
        assert_eq!(reader.record_offset(records - 1).unwrap(), Some((records as u64 - 1) * step));
    }
}

struct FallibleDirectoryIo {
    inner: io::Cursor<Vec<u8>>,
    operations: usize,
    fail_at: Option<usize>,
    read_requests: Vec<usize>,
    read_end: Option<u64>,
}

impl FallibleDirectoryIo {
    fn operation(&mut self) -> io::Result<()> {
        self.operations += 1;
        if self.fail_at == Some(self.operations) {
            Err(io::Error::new(io::ErrorKind::PermissionDenied, "directory I/O failed"))
        } else {
            Ok(())
        }
    }
}

impl Read for FallibleDirectoryIo {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if let Some(end) = self.read_end {
            assert!(self.inner.position() + buf.len() as u64 <= end);
        }
        self.read_requests.push(buf.len());
        self.operation()?;
        self.inner.read(buf)
    }
}

impl Write for FallibleDirectoryIo {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.operation()?;
        self.inner.write(buf)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.operation()
    }
}

impl Seek for FallibleDirectoryIo {
    fn seek(&mut self, pos: SeekFrom) -> io::Result<u64> {
        self.operation()?;
        self.inner.seek(pos)
    }
}

#[test]
fn directory_rebuild_reads_bounded_windows_and_preserves_a_partial_final_block() {
    let records = 64 * 1000 + 1;
    let stored = positions(records, 2);
    let mut bytes = Vec::new();
    save_index_to(&mut bytes, &header(records, 2), &stored).unwrap();
    let layout = Layout::of(records as u64, bytes.len() as u64).unwrap();
    let blocks_end = FIXED_HEADER_BYTES + usize::try_from(layout.blocks_len).unwrap();
    let expected = bytes[blocks_end..bytes.len() - TRAILER_BYTES].to_vec();
    bytes.truncate(blocks_end);
    let mut index = FallibleDirectoryIo {
        inner: io::Cursor::new(bytes),
        operations: 0,
        fail_at: None,
        read_requests: Vec::new(),
        read_end: Some(blocks_end as u64),
    };
    let mut hasher = Xxh3::new();
    assert_eq!(
        append_directory(&mut index, layout.blocks_len, records as u64, &mut hasher, None).unwrap(),
        expected.len() as u64
    );
    assert_eq!(index.read_requests.len(), 2);
    assert_eq!(index.read_requests[0], 64 << 10);
    assert!(index.read_requests[1] < 64 << 10);
    assert_eq!(&index.inner.get_ref()[blocks_end..], expected);
    assert_eq!(hasher.digest128().to_le_bytes(), hash_bytes(&expected));
}

#[test]
fn rebuilding_directories_propagates_each_seek_read_and_write_failure() {
    let stored = positions(65, 65_536);
    let mut bytes = Vec::new();
    save_index_to(&mut bytes, &header(65, 65_536), &stored).unwrap();
    let layout = Layout::of(65, bytes.len() as u64).unwrap();
    bytes.truncate(FIXED_HEADER_BYTES + usize::try_from(layout.blocks_len).unwrap());
    let run = |fail_at| {
        let mut io = FallibleDirectoryIo {
            inner: io::Cursor::new(bytes.clone()),
            operations: 0,
            fail_at,
            read_requests: Vec::new(),
            read_end: None,
        };
        io.inner.set_position(bytes.len() as u64);
        let result = append_directory(&mut io, layout.blocks_len, 65, &mut Xxh3::new(), None);
        (io, result)
    };
    let (complete, result) = run(None);
    assert_eq!(result.unwrap(), 2 * DIRECTORY_ENTRY_BYTES as u64);
    let allocated = usize::try_from(layout.blocks_len).unwrap();
    assert_eq!(DIRECTORY_READ_ALLOCATION.with(Cell::get), (allocated, allocated));
    for at in 1..=complete.operations {
        let (failed, result) = run(Some(at));
        assert_io_failure(result.unwrap_err(), "directory I/O failed");
        assert_eq!(failed.operations, at);
    }

    bytes[FIXED_HEADER_BYTES + BLOCK_HEADER_BYTES - 1] = 0xFF;
    let mut io = io::Cursor::new(bytes);
    let error = append_directory(&mut io, layout.blocks_len, 65, &mut Xxh3::new(), None).unwrap_err();
    assert_eq!(error.kind(), ErrorKind::InvalidIndex);
    assert!(error.to_string().contains(INDEX_BLOCK_WIDTHS_INVALID), "{error}");
}
