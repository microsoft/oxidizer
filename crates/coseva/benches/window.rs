// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! What a record costs when it does not fit in the window.
//!
//! Every other suite here measures `io` and `push` with an 8 KiB buffer against
//! 51-byte records, so a record crosses a refill roughly once in 160 and the
//! paths that handle it — shifting the window, copying a partial record into
//! owned scratch, reclaiming that scratch afterwards — are effectively
//! unmeasured. This suite drives the buffer down through the record size until
//! every record straddles, so those paths are all that is left.
//!
//! # The two axes
//!
//! `io` sweeps `buffer_capacity`, which is what a caller actually sets. `push`
//! sweeps the size of the slices handed to `chunk`, which is the equivalent
//! knob for a caller who is not choosing it at all — it is whatever their
//! transport delivers. A push caller cannot set the window; they can only be
//! given small pieces, and this measures what that costs them.
//!
//! Both bottom out below the 51-byte record, where no record can ever be
//! completed from one window's worth of input.
//!
//! # Results
//!
//! Callgrind instruction counts for 1000 records into a `ByteRecord`. Per
//! record is the count divided by 1000, and `vs 8192` is the cost relative to
//! the default window.
//!
//! | Bytes | `io`      | per record | vs 8192 | `push`    | per record | vs 8192 |
//! |-------|-----------|------------|---------|-----------|------------|---------|
//! | 8192  | 1,039,508 |      1,040 |         |   984,448 |        984 |         |
//! | 1024  | 1,093,951 |      1,094 |   +5.2% | 1,127,216 |      1,127 |  +14.5% |
//! | 256   | 1,329,885 |      1,330 |  +27.9% | 1,613,418 |      1,613 |  +63.9% |
//! | 128   | 1,507,748 |      1,508 |  +45.0% | 2,259,666 |      2,260 | +129.5% |
//! | 64    | 2,402,637 |      2,403 | +131.1% | 2,814,152 |      2,814 | +185.9% |
//! | 32    | 2,404,125 |      2,404 | +131.3% | 3,219,957 |      3,220 | +227.1% |
//!
//! # What the numbers say
//!
//! `buffer_capacity` buys little above about 1 KiB. Dropping the window from
//! 8 KiB to 1 KiB costs `io` 5.2%, which is small against the eightfold memory
//! saving, and matters for workloads with many concurrent parsers. Below that
//! it starts to matter: 28% at 256 bytes, 45% at 128, and 131% at 64.
//!
//! Note the difference between `io` buffer capacity and fixed-offset chunk
//! alignment in `push`: `ROWS_1000` repeats a 51-byte row contiguously, and
//! `push` splits it at fixed offsets with `ROWS_1000.chunks(step)`. At 64
//! bytes, the first row (offsets 0..51) fits completely inside the first chunk,
//! so not every row straddles a chunk boundary. At 32 bytes, the second row
//! (offsets 51..102) crosses boundaries at offsets 64 and 96 and therefore
//! spans three chunks rather than two.
//!
//! For this 51-byte fixture, `io` measures nearly identical totals at 64 bytes
//! (2,402,637) and 32 bytes (2,404,125, 0.06% apart). These aggregate counts
//! show the observed cost for this fixture rather than isolating which internal
//! refill, checkpoint, or reparse paths account for the plateau.
//!
//! `push` keeps rising as the chunk shrinks: it is slightly cheaper than `io`
//! at 8 KiB (984 vs 1,040 instructions/record) because bytes are handed in
//! directly, and dearer at 32 bytes (3,220 vs 2,404). Because a push caller's
//! chunk size is set by the transport rather than by a buffer setting,
//! [`ByteReader`]'s documentation notes this overhead so callers can coalesce
//! tiny writes before pushing.
//!
//! # Resuming a record instead of reparsing it
//!
//! For the 51-byte fixture above, each row spans at most three chunks even at
//! 32 bytes, so the aggregate counts combine refill/chunk lifecycle overhead
//! with short-record handling.
//!
//! A record longer than the window is a different matter. No window below its
//! own length can hold it, so the parser grows owned scratch and absorbs the
//! record a chunk at a time. Parsing the
//! whole accumulated prefix from the record's start on each arriving chunk
//! would be quadratic in the
//! record length and ruinous at 32 bytes, where a four-kilobyte record is grown
//! in more than a hundred steps.
//!
//! The engine records an incomplete parse and allows one retry after a refill.
//! Most straddling records finish on that retry without a separate boundary
//! scan. After a second refusal, the engine scans boundaries with a checkpoint
//! that retains its offset and quote state across refills.
//! The scan skips further full parses until the record can finish.
//! Each byte receives bounded work, so absorption stays linear in record length.
//! A record that fits its first window never enters the resume scan.
//!
//! The scan reproduces the record-boundary rules of every dialect: quote
//! syntax on or off, doubled-quote and backslash and `MySQL` and unquoted
//! escapes, CRLF endings, skip-initial-space, and the Compatible recovery
//! permits. Comment and blank skipping has already positioned the checkpoint
//! at the data record. Multi-byte separator leads are confirmed against their
//! tails, and a tail split by a refill pauses at the lead byte. On the push
//! front end a second guard absorbs a terminator-free chunk without handing
//! the window to the engine at all.
//!
//! # A record longer than any window
//!
//! The sweep above holds the record at 51 bytes, where even a 32-byte chunk
//! spans at most three pieces. This corpus makes every record 4000 bytes of a
//! single unquoted field, so a window below the record size can never hold it
//! and the parser grows owned scratch across many chunks instead. Eight such
//! records are swept at three window sizes.
//!
//! Callgrind instruction counts for the eight-record corpus; per record is the
//! count divided by 8.
//!
//! | Bytes | `io_long` | per record | vs 8192 | `push_long` | per record | vs 8192 |
//! |-------|-----------|------------|---------|-------------|------------|---------|
//! | 8192  |    94,712 |     11,839 |         |      95,384 |     11,923 |         |
//! | 256   |   106,081 |     13,260 |  +12.0% |     145,824 |     18,228 |  +52.9% |
//! | 32    |   170,868 |     21,359 |  +80.4% |     429,285 |     53,661 | +350.1% |
//!
//! The shape is linear, which is the point: saving checkpoints avoids repeated
//! full-prefix parses as chunks arrive. `io_long` at 32 bytes is 1.80× its
//! 8 KiB cost and `push_long` is 4.50×. The clearest evidence is per byte: a
//! 32-byte `push_long` chunk absorbs its corpus at 13.4 instructions per byte
//! against the fixed 51-byte `push` sweep's 63 at the same chunk size. A record
//! eighty times longer is nearly five times *cheaper* per byte, which a
//! quadratic reparse could never be. Within 50% of the 8 KiB cost is reached
//! for `io` down to a few hundred bytes; `push` reaches it at 256 bytes and no
//! lower.
//!
//! # The irreducible per-chunk floor
//!
//! `push_long` at 32 bytes stays 4.50× its 8 KiB cost, well outside 50%, and no
//! change to the parser closes that gap, because it is not parsing. `push_floor`
//! measures why: it feeds the same total bytes as one field that never
//! completes a record, so every chunk is absorbed and refused and the engine
//! materializes exactly one record at the very end. What is left is the pure
//! per-chunk lifecycle — construct the loan, scan the chunk for a terminator,
//! settle, and `done` — and nothing else.
//!
//! | Bytes | `push_long` | `push_floor` |
//! |-------|-------------|--------------|
//! | 8192  |      95,384 |      124,341 |
//! | 256   |     145,824 |      152,223 |
//! | 32    |     429,285 |      435,656 |
//!
//! Read it as a slope, not a level: going from 256-byte to 32-byte chunks —
//! from 126 loans to 1001 for this corpus — costs `push_long` 283,461 more
//! instructions and `push_floor` 283,433, the same 324 instructions per chunk to
//! within a rounding error. The marginal cost of a smaller chunk is *entirely*
//! the per-chunk round trip; the resumable scan has driven the reparse component
//! of it to zero. An 8 KiB window pays that round trip 256 times less often for
//! the same bytes, so no parser can bring 32-byte push chunks within 50% of it —
//! the ~324 instructions each of a thousand loans costs is a floor a caller
//! escapes only by handing over larger pieces. `push_floor` sits a little above
//! `push_long` because its window grows monotonically instead of resetting per
//! record, which only makes it a conservative bound on that floor.
//!
//! # Comment/blank-skip and multi-byte formats
//!
//! The two option families whose boundary machinery complicates resume are
//! swept separately over
//! the same long corpus. `skipping` enables both a comment marker and skipped
//! blank records; `multibyte` uses `||` as its delimiter. The data does not
//! contain either marker, which isolates the option's boundary machinery from
//! the cost of discarding extra physical lines.
//!
//! | Case | 8192 | 256 | 32 |
//! |---|---:|---:|---:|
//! | `io_long_skipping` | 91,068 | 113,030 | 201,095 |
//! | `push_long_skipping` | 76,759 | 131,651 | 415,224 |
//! | `io_long_multibyte` | 68,350 | 84,471 | 171,119 |
//! | `push_long_multibyte` | 68,290 | 124,518 | 408,283 |
//!
//! Resume keeps both I/O rows off the quadratic curve at 32 bytes. Push does
//! not depend on it: its terminator-free absorption
//! avoids prefix reparsing on its own. From 8 KiB to 32 bytes the two push rows add
//! 338,465 and 339,993 instructions; the no-op loan floor adds about 311,316.
//! The parser-specific remainder is therefore 27,149 (35.4% of the skipping
//! 8-KiB cost) and 28,677 (42.0% of the multi-byte 8-KiB cost), both inside the
//! 50% target after subtracting the irreducible per-loan slope.
//!
//! Long quoted, CRLF, escaped, skip-initial-space, and recovery fields are
//! covered at one-byte boundaries by the test suite rather than repeated here.
//!
//! Numbers in this file are comparable only to each other; `fixture.rs`
//! records the measurement showing why.

#![expect(clippy::panic, reason = "a bad fixture must fail loudly")]

use std::hint::black_box;
use std::io::Cursor;
use std::num::NonZeroUsize;
use std::sync::OnceLock;

use coseva::ByteRecord;
use coseva::config::{BlankRecords, FormatOptions, Headers, ParseOptions};
use coseva::format::{Csv, CsvFormat, Dynamic};
use coseva::stream::adapters::IoReader;
use coseva::stream::{ByteReader, ReaderItems};
use macro_rules_attribute::apply;

#[macro_use]
mod support;

const WINDOW: &str = "window";

#[path = "fixture.rs"]
#[expect(
    dead_code,
    reason = "this suite sweeps window size rather than record count, so it uses one corpus"
)]
mod fixture;

use fixture::{FIELDS, ROW_LEN, ROWS_1000, check, drop_it};

const fn nz(value: usize) -> NonZeroUsize {
    NonZeroUsize::new(value).expect("nonzero chunk size")
}

/// The window sizes swept, from the default down past the 51-byte record.
const DEFAULT: usize = 8192;
const SMALL: usize = 1024;
const TIGHT: usize = 256;
const HALF: usize = 128;
const BELOW: usize = 64;
const SPLIT: usize = 32;

const DEFAULT_STEP: NonZeroUsize = nz(DEFAULT);
const SMALL_STEP: NonZeroUsize = nz(SMALL);
const TIGHT_STEP: NonZeroUsize = nz(TIGHT);
const HALF_STEP: NonZeroUsize = nz(HALF);
const BELOW_STEP: NonZeroUsize = nz(BELOW);
const SPLIT_STEP: NonZeroUsize = nz(SPLIT);

fn sum(record: &ByteRecord) -> u64 {
    let mut total = 0_u64;
    for index in 0..record.len() {
        total = total.wrapping_add(record.get(index).map_or(0, <[u8]>::len) as u64);
    }
    total
}

fn record() -> ByteRecord {
    ByteRecord::with_capacity(FIELDS, ROW_LEN)
}

/// State for the `io` sweep, where the caller configures `buffer_capacity`.
type IoState = (IoReader<Cursor<&'static [u8]>, Csv>, ByteRecord);

fn io_state(capacity: usize) -> IoState {
    let options = ParseOptions::new().headers(Headers::None).buffer_capacity(capacity);
    let parser =
        IoReader::<_, Csv>::new(Cursor::new(ROWS_1000), options).unwrap_or_else(|error| panic!("invalid benchmark config: {error}"));
    (parser, record())
}

#[apply(benchmark!)]
#[metabench::benchmark(IO, WINDOW, "io")]
#[bench::bytes_8192(args = (DEFAULT), setup = io_state, teardown = drop_it)]
#[bench::bytes_1024(args = (SMALL), setup = io_state, teardown = drop_it)]
#[bench::bytes_256(args = (TIGHT), setup = io_state, teardown = drop_it)]
#[bench::bytes_128(args = (HALF), setup = io_state, teardown = drop_it)]
#[bench::bytes_64(args = (BELOW), setup = io_state, teardown = drop_it)]
#[bench::bytes_32(args = (SPLIT), setup = io_state, teardown = drop_it)]
fn io(state: IoState) -> (u64, IoReader<Cursor<&'static [u8]>, Csv>, ByteRecord) {
    let (mut parser, mut record) = state;
    let mut total = 0_u64;
    while let Some(mut line) = parser.next_line().unwrap_or_else(|error| panic!("benchmark input failed: {error}")) {
        line.read_byte_record_into(&mut record)
            .unwrap_or_else(|error| panic!("benchmark input failed: {error}"));
        total = total.wrapping_add(sum(&record));
    }
    (black_box(check(total, ROWS_1000)), parser, record)
}

/// State for the `push` sweep, where the transport determines the chunk size.
type PushState = (ByteReader<Csv>, ByteRecord, NonZeroUsize);

fn push_state(step: NonZeroUsize) -> PushState {
    let options = ParseOptions::new().headers(Headers::None);
    let parser = ByteReader::<Csv>::new(options).unwrap_or_else(|error| panic!("invalid benchmark config: {error}"));
    (parser, record(), step)
}

#[apply(benchmark!)]
#[metabench::benchmark(PUSH, WINDOW, "push")]
#[bench::bytes_8192(args = (DEFAULT_STEP), setup = push_state, teardown = drop_it)]
#[bench::bytes_1024(args = (SMALL_STEP), setup = push_state, teardown = drop_it)]
#[bench::bytes_256(args = (TIGHT_STEP), setup = push_state, teardown = drop_it)]
#[bench::bytes_128(args = (HALF_STEP), setup = push_state, teardown = drop_it)]
#[bench::bytes_64(args = (BELOW_STEP), setup = push_state, teardown = drop_it)]
#[bench::bytes_32(args = (SPLIT_STEP), setup = push_state, teardown = drop_it)]
fn push(state: PushState) -> (u64, ReaderItems<'static, [u8; 0], Csv>, ByteRecord) {
    let (mut parser, mut record, step) = state;
    let mut total = 0_u64;
    for slice in ROWS_1000.chunks(step.get()) {
        let mut items = parser.push(slice).unwrap_or_else(|error| panic!("benchmark input failed: {error}"));
        total = total.wrapping_add(drain(&mut items, &mut record));
    }
    let mut tail = parser.finish().unwrap_or_else(|error| panic!("benchmark input failed: {error}"));
    total = total.wrapping_add(drain(&mut tail, &mut record));
    (black_box(check(total, ROWS_1000)), tail, record)
}

fn drain<B: AsRef<[u8]>, F: CsvFormat>(items: &mut ReaderItems<'_, B, F>, record: &mut ByteRecord) -> u64 {
    let mut total = 0_u64;
    while let Some(mut line) = items.next_line().unwrap_or_else(|error| panic!("benchmark input failed: {error}")) {
        line.read_byte_record_into(record)
            .unwrap_or_else(|error| panic!("benchmark input failed: {error}"));
        total = total.wrapping_add(sum(record));
    }
    total
}

// Long-record corpus for the resume-checkpoint sweep:
//
// The 51-byte fixture above spans at most three chunks even at 32 bytes.
// Making every record kilobytes long ensures a window below the record size
// can never hold it, so the parser grows owned scratch across many chunks
// while the resume checkpoint avoids repeated full-prefix reparsing and keeps
// absorption linear in record length.

/// The length of the single field in each long record.
const LONG_FIELD: usize = 4000;

/// The number of long records in the corpus.
const LONG_ROWS: usize = 8;

/// The width of one long record: its field plus a terminating newline.
const LONG_LEN: usize = LONG_FIELD + 1;

/// The lowercase alphabet, cycled to fill a corpus field with plain text that
/// carries no delimiter, quote, escape, or terminator.
const ALPHABET: [u8; 26] = *b"abcdefghijklmnopqrstuvwxyz";

/// Build a corpus of [`LONG_ROWS`] single-field records at compile time, each
/// [`LONG_FIELD`] bytes of plain text with no delimiter, quote, or newline
/// inside it, terminated by a newline.
const fn long_corpus<const N: usize>() -> [u8; N] {
    let mut out = [0_u8; N];
    let mut index = 0;
    while index < N {
        let column = index % LONG_LEN;
        out[index] = if column == LONG_FIELD { b'\n' } else { ALPHABET[column % 26] };
        index += 1;
    }
    out
}

static LONG_BUF: [u8; LONG_LEN * LONG_ROWS] = long_corpus();

/// The long-record corpus: [`LONG_ROWS`] records of [`LONG_FIELD`] bytes each.
static LONG: &[u8] = &LONG_BUF;

/// Assert the case walked every long record's single field exactly once.
fn long_check(total: u64) -> u64 {
    let expected = (LONG_ROWS * LONG_FIELD) as u64;
    assert_eq!(total, expected, "benchmark parsed the wrong fields");
    total
}

type IoLongState = (IoReader<Cursor<&'static [u8]>, Csv>, ByteRecord);

fn io_long_state(capacity: usize) -> IoLongState {
    let options = ParseOptions::new().headers(Headers::None).buffer_capacity(capacity);
    let parser = IoReader::<_, Csv>::new(Cursor::new(LONG), options).unwrap_or_else(|error| panic!("invalid benchmark config: {error}"));
    (parser, ByteRecord::with_capacity(1, LONG_LEN))
}

#[apply(benchmark!)]
#[metabench::benchmark(IO_LONG, WINDOW, "io_long")]
#[bench::bytes_8192(args = (DEFAULT), setup = io_long_state, teardown = drop_it)]
#[bench::bytes_256(args = (TIGHT), setup = io_long_state, teardown = drop_it)]
#[bench::bytes_32(args = (SPLIT), setup = io_long_state, teardown = drop_it)]
fn io_long(state: IoLongState) -> (u64, IoReader<Cursor<&'static [u8]>, Csv>, ByteRecord) {
    let (mut parser, mut record) = state;
    let mut total = 0_u64;
    while let Some(mut line) = parser.next_line().unwrap_or_else(|error| panic!("benchmark input failed: {error}")) {
        line.read_byte_record_into(&mut record)
            .unwrap_or_else(|error| panic!("benchmark input failed: {error}"));
        total = total.wrapping_add(sum(&record));
    }
    (black_box(long_check(total)), parser, record)
}

type PushLongState = (ByteReader<Csv>, ByteRecord, NonZeroUsize);

fn push_long_state(step: NonZeroUsize) -> PushLongState {
    let options = ParseOptions::new().headers(Headers::None);
    let parser = ByteReader::<Csv>::new(options).unwrap_or_else(|error| panic!("invalid benchmark config: {error}"));
    (parser, ByteRecord::with_capacity(1, LONG_LEN), step)
}

#[apply(benchmark!)]
#[metabench::benchmark(PUSH_LONG, WINDOW, "push_long")]
#[bench::bytes_8192(args = (DEFAULT_STEP), setup = push_long_state, teardown = drop_it)]
#[bench::bytes_256(args = (TIGHT_STEP), setup = push_long_state, teardown = drop_it)]
#[bench::bytes_32(args = (SPLIT_STEP), setup = push_long_state, teardown = drop_it)]
fn push_long(state: PushLongState) -> (u64, ReaderItems<'static, [u8; 0], Csv>, ByteRecord) {
    let (mut parser, mut record, step) = state;
    let mut total = 0_u64;
    for slice in LONG.chunks(step.get()) {
        let mut items = parser.push(slice).unwrap_or_else(|error| panic!("benchmark input failed: {error}"));
        total = total.wrapping_add(drain(&mut items, &mut record));
    }
    let mut tail = parser.finish().unwrap_or_else(|error| panic!("benchmark input failed: {error}"));
    total = total.wrapping_add(drain(&mut tail, &mut record));
    (black_box(long_check(total)), tail, record)
}

// Irreducible per-chunk floor corpus: one unterminated field spanning the
// entire corpus so every `push` absorbs without emitting and `finish`
// materializes exactly one record at EOF. Subtracting `push_floor` from
// `push_long` at the same chunk size isolates the per-chunk lifecycle from
// full-record parsing. The window grows monotonically rather than resetting per
// record, making `push_floor` a conservative bound on that round trip.

/// A single field the width of the whole long corpus, carrying no delimiter,
/// quote, or terminator, so the stream is one record that never completes
/// until it is finished.
const fn floor_corpus<const N: usize>() -> [u8; N] {
    let mut out = [0_u8; N];
    let mut index = 0;
    while index < N {
        out[index] = ALPHABET[index % 26];
        index += 1;
    }
    out
}

static FLOOR_BUF: [u8; LONG_LEN * LONG_ROWS] = floor_corpus();

/// The floor corpus: one never-completing field the size of [`LONG`].
static FLOOR: &[u8] = &FLOOR_BUF;

/// Assert the case walked the whole corpus into a single field exactly once.
fn floor_check(total: u64) -> u64 {
    let expected = FLOOR.len() as u64;
    assert_eq!(total, expected, "floor benchmark parsed the wrong bytes");
    total
}

/// Verify outside timing that `push_floor` emits zero records during every
/// `push` call and exactly one single-field record containing `FLOOR` at EOF.
fn verify_floor_eof_only(step: NonZeroUsize) {
    static VERIFIED_DEFAULT: OnceLock<()> = OnceLock::new();
    static VERIFIED_TIGHT: OnceLock<()> = OnceLock::new();
    static VERIFIED_SPLIT: OnceLock<()> = OnceLock::new();

    let check_once = || {
        let mut parser = ByteReader::<Csv>::new(ParseOptions::new().headers(Headers::None))
            .unwrap_or_else(|error| panic!("invalid benchmark config: {error}"));
        let mut record = ByteRecord::with_capacity(1, FLOOR.len());
        for slice in FLOOR.chunks(step.get()) {
            let mut items = parser.push(slice).unwrap_or_else(|error| panic!("benchmark input failed: {error}"));
            assert!(
                items
                    .next_line()
                    .unwrap_or_else(|error| panic!("benchmark input failed: {error}"))
                    .is_none(),
                "push_floor emitted a record before EOF at chunk size {}",
                step.get()
            );
        }
        let mut tail = parser.finish().unwrap_or_else(|error| panic!("benchmark input failed: {error}"));
        let mut line = tail
            .next_line()
            .unwrap_or_else(|error| panic!("benchmark input failed: {error}"))
            .expect("push_floor must emit one record at EOF");
        line.read_byte_record_into(&mut record)
            .unwrap_or_else(|error| panic!("benchmark input failed: {error}"));
        assert_eq!(record.len(), 1, "push_floor must emit a single-field record at EOF");
        assert_eq!(record.get(0), Some(FLOOR), "push_floor field bytes must match FLOOR");
        assert!(
            tail.next_line()
                .unwrap_or_else(|error| panic!("benchmark input failed: {error}"))
                .is_none(),
            "push_floor must emit only one record at EOF"
        );
    };

    match step.get() {
        DEFAULT => {
            VERIFIED_DEFAULT.get_or_init(check_once);
        }
        TIGHT => {
            VERIFIED_TIGHT.get_or_init(check_once);
        }
        SPLIT => {
            VERIFIED_SPLIT.get_or_init(check_once);
        }
        _ => check_once(),
    }
}

type PushFloorState = (ByteReader<Csv>, ByteRecord, NonZeroUsize);

fn push_floor_state(step: NonZeroUsize) -> PushFloorState {
    verify_floor_eof_only(step);
    let options = ParseOptions::new().headers(Headers::None);
    let parser = ByteReader::<Csv>::new(options).unwrap_or_else(|error| panic!("invalid benchmark config: {error}"));
    (parser, ByteRecord::with_capacity(1, FLOOR.len()), step)
}

#[apply(benchmark!)]
#[metabench::benchmark(PUSH_FLOOR, WINDOW, "push_floor")]
#[bench::bytes_8192(args = (DEFAULT_STEP), setup = push_floor_state, teardown = drop_it)]
#[bench::bytes_256(args = (TIGHT_STEP), setup = push_floor_state, teardown = drop_it)]
#[bench::bytes_32(args = (SPLIT_STEP), setup = push_floor_state, teardown = drop_it)]
fn push_floor(state: PushFloorState) -> (u64, ReaderItems<'static, [u8; 0], Csv>, ByteRecord) {
    let (mut parser, mut record, step) = state;
    let mut total = 0_u64;
    for slice in FLOOR.chunks(step.get()) {
        let mut items = parser.push(slice).unwrap_or_else(|error| panic!("benchmark input failed: {error}"));
        total = total.wrapping_add(drain(&mut items, &mut record));
    }
    let mut tail = parser.finish().unwrap_or_else(|error| panic!("benchmark input failed: {error}"));
    total = total.wrapping_add(drain(&mut tail, &mut record));
    (black_box(floor_check(total)), tail, record)
}

/// State for the comment/blank-skipping and multibyte-delimiter I/O option sweep.
type IoOptionState = (IoReader<Cursor<&'static [u8]>, Dynamic>, ByteRecord, usize);

fn io_option_state(input: (&'static [u8], FormatOptions, usize)) -> IoOptionState {
    let (bytes, format, capacity) = input;
    let parser = IoReader::<_, Dynamic>::with_options(
        Cursor::new(bytes),
        format,
        ParseOptions::new().headers(Headers::None).buffer_capacity(capacity),
    )
    .unwrap_or_else(|error| panic!("invalid benchmark config: {error}"));
    (parser, ByteRecord::with_capacity(1, LONG_LEN), LONG_ROWS)
}

fn run_io_option(state: IoOptionState) -> (u64, IoReader<Cursor<&'static [u8]>, Dynamic>, ByteRecord) {
    let (mut parser, mut record, rows) = state;
    let mut total = 0_u64;
    let mut seen = 0_usize;
    while let Some(mut line) = parser.next_line().unwrap_or_else(|error| panic!("benchmark input failed: {error}")) {
        line.read_byte_record_into(&mut record)
            .unwrap_or_else(|error| panic!("benchmark input failed: {error}"));
        total = total.wrapping_add(sum(&record));
        seen += 1;
    }
    assert_eq!(seen, rows, "benchmark parsed the wrong record count");
    (black_box(long_check(total)), parser, record)
}

/// State for the comment/blank-skipping and multibyte-delimiter push option sweep.
type PushOptionState = (ByteReader<Dynamic>, ByteRecord, NonZeroUsize);

fn push_option_state(input: (FormatOptions, NonZeroUsize)) -> PushOptionState {
    let (format, step) = input;
    let parser = ByteReader::<Dynamic>::with_options(format, ParseOptions::new().headers(Headers::None))
        .unwrap_or_else(|error| panic!("invalid benchmark config: {error}"));
    (parser, ByteRecord::with_capacity(1, LONG_LEN), step)
}

fn run_push_option(state: PushOptionState) -> (u64, ReaderItems<'static, [u8; 0], Dynamic>, ByteRecord) {
    let (mut parser, mut record, step) = state;
    let mut total = 0_u64;
    for slice in LONG.chunks(step.get()) {
        let mut items = parser.push(slice).unwrap_or_else(|error| panic!("benchmark input failed: {error}"));
        total = total.wrapping_add(drain(&mut items, &mut record));
    }
    let mut tail = parser.finish().unwrap_or_else(|error| panic!("benchmark input failed: {error}"));
    total = total.wrapping_add(drain(&mut tail, &mut record));
    (black_box(long_check(total)), tail, record)
}

const SKIPPING: FormatOptions = FormatOptions::CSV.comment(Some(b'#')).blank_records(BlankRecords::Skip);
const MULTIBYTE: FormatOptions = FormatOptions::CSV.delimiter_sequence(b"||");

#[apply(benchmark!)]
#[metabench::benchmark(IO_LONG_SKIPPING, WINDOW, "io_long_skipping")]
#[bench::bytes_8192(
        args = ((LONG, SKIPPING, DEFAULT)),
        setup = io_option_state,
        teardown = drop_it
    )]
#[bench::bytes_256(
        args = ((LONG, SKIPPING, TIGHT)),
        setup = io_option_state,
        teardown = drop_it
    )]
#[bench::bytes_32(
        args = ((LONG, SKIPPING, SPLIT)),
        setup = io_option_state,
        teardown = drop_it
    )]
fn io_long_skipping(state: IoOptionState) -> (u64, IoReader<Cursor<&'static [u8]>, Dynamic>, ByteRecord) {
    run_io_option(state)
}

#[apply(benchmark!)]
#[metabench::benchmark(PUSH_LONG_SKIPPING, WINDOW, "push_long_skipping")]
#[bench::bytes_8192(
        args = ((SKIPPING, DEFAULT_STEP)),
        setup = push_option_state,
        teardown = drop_it
    )]
#[bench::bytes_256(
        args = ((SKIPPING, TIGHT_STEP)),
        setup = push_option_state,
        teardown = drop_it
    )]
#[bench::bytes_32(
        args = ((SKIPPING, SPLIT_STEP)),
        setup = push_option_state,
        teardown = drop_it
    )]
fn push_long_skipping(state: PushOptionState) -> (u64, ReaderItems<'static, [u8; 0], Dynamic>, ByteRecord) {
    run_push_option(state)
}

#[apply(benchmark!)]
#[metabench::benchmark(IO_LONG_MULTIBYTE, WINDOW, "io_long_multibyte")]
#[bench::bytes_8192(
        args = ((LONG, MULTIBYTE, DEFAULT)),
        setup = io_option_state,
        teardown = drop_it
    )]
#[bench::bytes_256(
        args = ((LONG, MULTIBYTE, TIGHT)),
        setup = io_option_state,
        teardown = drop_it
    )]
#[bench::bytes_32(
        args = ((LONG, MULTIBYTE, SPLIT)),
        setup = io_option_state,
        teardown = drop_it
    )]
fn io_long_multibyte(state: IoOptionState) -> (u64, IoReader<Cursor<&'static [u8]>, Dynamic>, ByteRecord) {
    run_io_option(state)
}

#[apply(benchmark!)]
#[metabench::benchmark(PUSH_LONG_MULTIBYTE, WINDOW, "push_long_multibyte")]
#[bench::bytes_8192(
        args = ((MULTIBYTE, DEFAULT_STEP)),
        setup = push_option_state,
        teardown = drop_it
    )]
#[bench::bytes_256(
        args = ((MULTIBYTE, TIGHT_STEP)),
        setup = push_option_state,
        teardown = drop_it
    )]
#[bench::bytes_32(
        args = ((MULTIBYTE, SPLIT_STEP)),
        setup = push_option_state,
        teardown = drop_it
    )]
fn push_long_multibyte(state: PushOptionState) -> (u64, ReaderItems<'static, [u8; 0], Dynamic>, ByteRecord) {
    run_push_option(state)
}

const WIDE_COLS: usize = 128;
const RESET_ITERS: usize = 50;

fn wide_row_bytes() -> &'static [u8] {
    static WIDE_ROW: OnceLock<Vec<u8>> = OnceLock::new();
    WIDE_ROW
        .get_or_init(|| {
            let mut row = Vec::with_capacity(WIDE_COLS * 8);
            for col in 0..WIDE_COLS {
                if col > 0 {
                    row.push(b',');
                }
                row.extend_from_slice(b"value");
            }
            row.push(b'\n');
            row
        })
        .as_slice()
}

type PushResetWideState = (ByteReader<Csv>, ByteRecord, &'static [u8]);

fn push_reset_wide_state(iters: usize) -> (PushResetWideState, usize) {
    let input = wide_row_bytes();
    let mut parser = ByteReader::<Csv>::new(ParseOptions::new().headers(Headers::None))
        .unwrap_or_else(|error| panic!("invalid benchmark config: {error}"));
    let mut record = ByteRecord::with_capacity(WIDE_COLS, input.len());
    {
        let mut items = parser.push(input).unwrap_or_else(|error| panic!("benchmark setup failed: {error}"));
        let _ = drain(&mut items, &mut record);
    }
    ((parser, record, input), iters)
}

#[apply(benchmark!)]
#[metabench::benchmark(PUSH_RESET_WIDE, WINDOW, "push_reset_wide")]
#[bench::cols_128(args = (RESET_ITERS), setup = push_reset_wide_state, teardown = drop_it)]
fn push_reset_wide(state: (PushResetWideState, usize)) -> (u64, ByteReader<Csv>, ByteRecord) {
    let ((mut parser, mut record, input), iters) = state;
    let mut total = 0_u64;
    for _ in 0..iters {
        parser.reset();
        let mut items = parser
            .push(black_box(input))
            .unwrap_or_else(|error| panic!("benchmark input failed: {error}"));
        total = total.wrapping_add(drain(&mut items, &mut record));
    }
    assert_eq!(total, (iters * WIDE_COLS * 5) as u64, "benchmark parsed the wrong wide fields");
    (black_box(total), parser, record)
}

const LARGE_INCREMENTAL_BYTES: usize = 512 * 1024;
const LARGE_INCREMENTAL_CHUNK: NonZeroUsize = nz(4 * 1024);

fn large_incremental_corpus() -> &'static [u8] {
    static CORPUS: OnceLock<Vec<u8>> = OnceLock::new();
    CORPUS
        .get_or_init(|| {
            let mut out = vec![b'a'; LARGE_INCREMENTAL_BYTES + 1];
            out[LARGE_INCREMENTAL_BYTES] = b'\n';
            out
        })
        .as_slice()
}

type PushLargeIncrementalState = (ByteReader<Csv>, ByteRecord, &'static [u8], NonZeroUsize);

fn push_large_incremental_state(step: NonZeroUsize) -> PushLargeIncrementalState {
    let input = large_incremental_corpus();
    let parser = ByteReader::<Csv>::new(ParseOptions::new().headers(Headers::None))
        .unwrap_or_else(|error| panic!("invalid benchmark config: {error}"));
    (parser, ByteRecord::with_capacity(1, input.len()), input, step)
}

#[apply(benchmark!)]
#[metabench::benchmark(PUSH_LARGE_INCREMENTAL, WINDOW, "push_large_incremental")]
#[bench::bytes_512k_in_4k(args = (LARGE_INCREMENTAL_CHUNK), setup = push_large_incremental_state, teardown = drop_it)]
fn push_large_incremental(state: PushLargeIncrementalState) -> (u64, ReaderItems<'static, [u8; 0], Csv>, ByteRecord) {
    let (mut parser, mut record, input, step) = state;
    let mut total = 0_u64;
    for slice in input.chunks(step.get()) {
        let mut items = parser
            .push(black_box(slice))
            .unwrap_or_else(|error| panic!("benchmark input failed: {error}"));
        total = total.wrapping_add(drain(&mut items, &mut record));
    }
    let mut tail = parser.finish().unwrap_or_else(|error| panic!("benchmark finish failed: {error}"));
    total = total.wrapping_add(drain(&mut tail, &mut record));
    assert_eq!(total, LARGE_INCREMENTAL_BYTES as u64, "benchmark parsed the wrong large record");
    (black_box(total), tail, record)
}

suite!(
    IO,
    PUSH,
    IO_LONG,
    PUSH_LONG,
    PUSH_FLOOR,
    IO_LONG_SKIPPING,
    PUSH_LONG_SKIPPING,
    IO_LONG_MULTIBYTE,
    PUSH_LONG_MULTIBYTE,
    PUSH_RESET_WIDE,
    PUSH_LARGE_INCREMENTAL,
);
