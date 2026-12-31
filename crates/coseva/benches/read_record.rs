// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Reading records, through each front end, next to `csv-core`.
//!
//! Each corpus is a `static` built at compile time from copies of one unquoted
//! six-field record, so every benchmark parses exactly the same bytes into
//! exactly the same fields and returns the same checksum. Running 1, 10, 100
//! and 1000 records separates the two things a single size conflates: the
//! fixed cost a front end pays once, and the marginal cost it pays per record.
//! Only the second is a parsing speed.
//!
//! Differencing the sizes gives the marginal cost directly, and it is flat
//! across every decade, which is what says the corpora are large enough to be
//! measuring steady state rather than warm-up:
//!
//! | Case       |    1 |    10 |   100 |   1000 | Per record |
//! |------------|------|-------|-------|--------|------------|
//! | `slice`    |  775 |  4934 | 45821 | 455265 |        455 |
//! | `push`     | 1347 |  5884 | 50551 | 497795 |        497 |
//! | `csv_core` | 1250 |  9575 | 92825 | 925325 |        925 |
//!
//! # Why [`IoReader`] is not here
//!
//! `csv-core` is a raw
//! state machine that never reads anything, and `slice` and `push` are handed
//! bytes that are already in memory. [`IoReader`] reads from a source and owns
//! a window, so most of what would separate its column from the others is
//! buffering
//! rather than parsing — and Callgrind measures buffering particularly badly,
//! charging `rep movsb` an instruction per byte where a vectorized copy costs
//! one per thirty-two. Nudging a buffer size across one of
//! glibc's internal thresholds is enough to move such a row by 5% with the
//! machine copying exactly as many bytes as before.
//!
//! [`IoReader`] appears in the `byte_record` and `text_record` tables
//! instead, next to the `csv` crate, which also buffers, also reads, and also
//! returns an owned record. That is a comparison between two things of the
//! same shape, which this one is not.
//!
//! # What is and is not measured
//!
//! Constructing a parser allocates its buffers and resolves its dialect, and
//! dropping one frees those buffers. Neither is per-record work, so neither is
//! measured: `setup` builds the parser before Callgrind starts counting, and
//! the benchmark hands it back so `teardown` drops it after counting stops.
//! What remains inside the measured region is reading the records and walking
//! their fields.
//!
//! # Reading the `push` number
//!
//! [`ByteReader`] and `csv-core` are the same shape of design, and coseva hands
//! back slices where `csv-core` copies, so `push` should win. It does at every
//! size past a single record, and by 46% at a thousand.
//!
//! [`IoReader`]: coseva::stream::adapters::IoReader
//!
//! It loses at one record, where the fixed costs of setting a parser
//! running outweigh a single record's worth of copying. The dominant fixed
//! costs are not parsing, and the one-record ratio of 1.08x depends on
//! avoiding both. Opening a chunk in absorbing mode with nothing to absorb
//! spends a round
//! parsing an empty window before handing the chunk to the borrowed path; a
//! record whose terminator lands on the chunk's last byte, if rewound, copied
//! into the window and parsed a second time from the copy, is half the total
//! work at one record and the only reason the parser
//! allocates at all. Recognizing such a record as whole avoids the second
//! parse, the copy and the allocation together.
//!
//! Against `slice` the steady-state difference is framing rather than parsing,
//! and this is worth stating precisely because it is easy to assume otherwise.
//! The parse kernel is the same code doing the same work: 371,479 instructions
//! against 371,026, a tenth of a percent apart. Every instruction separating
//! the two front ends is spent around that kernel, not inside it, which means
//! there is nothing to gain here by making the parser faster.
//!
//! What is left is 42 instructions per record of accepting partial input:
//! deciding whether a record that reaches the end of a chunk is whole, holding
//! the loan on the caller's bytes, and the `Advance` plumbing that reports
//! truncation back to the caller. `slice` pays none of it because it borrows
//! input it knows is complete. Holding the gap at 42 rather than 113
//! instructions per record rests on counting a record's newline while
//! parsing it rather than rescanning the bytes being dropped, forcing the
//! window advance inline so it stops paying a call frame, fusing the borrowed
//! path so the loan is tested once instead of twice, and cutting the rewind
//! snapshot down to the four fields that cannot be recovered from the cursor.
//!
//! Instruction counts cannot see memory traffic, and a 51 KB corpus that fits
//! in L2 cache cannot show it either.
//!
//! # Fairness
//!
//! All three cases use the CSV dialect through coseva's compile-time [`Csv`]
//! format, take their input from the same `static`, iterate fields in index
//! order, and return the same sum of field lengths. The checksum is asserted
//! rather than assumed, so a case cannot quietly drift into parsing something
//! else and still look comparable.
//!
//! The `csv-core` case is the closest external equivalent, not an identical
//! one, and the difference cuts both ways. `csv-core` copies each field into a
//! caller-supplied output buffer, where coseva's borrowed records hand back
//! slices pointing into the input; that copy is work coseva does not do. In
//! exchange `csv-core` is a raw state machine with no header handling, no
//! field-count validation, and no record bookkeeping. Read the gap as "these
//! two are in the same ballpark", not as a like-for-like ratio.
//!
//! # Per-record bookmarks
//!
//! This separate group uses eight bytes per row and two fields. It checks
//! the sum of the line numbers after each row outside the measured loop.
//! Callgrind instructions on x86-64-v3, Rust 1.97.1, bench profile:
//!
//! | Input and operation | 256 | 512 | 1024 | 2048 |
//! |---|---:|---:|---:|---:|
//! | Plain, scan only | 48581 | 95005 | 187853 | 373549 |
//! | Plain, query from origin | 105874 | 255066 | 689402 | 2115370 |
//! | Plain, query from checkpoint | 58310 | 114462 | 226766 | 451374 |
//! | Multiline, scan only | 114099 | 226995 | 452787 | 904371 |
//! | Multiline, query from origin | 171392 | 387056 | 954336 | 2646192 |
//! | Multiline, query from checkpoint | 174187 | 392667 | 965579 | 2668699 |
//! | Comments, scan only | 150260 | 299132 | 596876 | 1192364 |
//! | Comments, query from origin | 207553 | 459193 | 1098425 | 2934185 |
//! | Comments, query from checkpoint | 210348 | 464804 | 1109668 | 2956692 |
//!
//! Scan-only counts did not change. Counting every prefix visits
//! `4 * n * (n + 1)` bytes. For plain rows, the scan counter shows that
//! the running tally limits the total to at most the length of the input.
//! The quoted and comment cases leave gaps in the tally: they still scan
//! the suffix from the last checkpoint and pay about 11 extra instructions
//! per query. The reader does not maintain a separate line index.

#![expect(clippy::panic, reason = "a bad fixture must fail loudly")]

use std::hint::black_box;
use std::sync::LazyLock;

use coseva::config::{FormatOptions, Headers, ParseOptions};
use coseva::format::{Csv, Dynamic};
use coseva::stream::adapters::SliceReader;
use coseva::stream::{ByteReader, ReaderItems};
use macro_rules_attribute::apply;

#[macro_use]
mod support;

const READ_RECORD: &str = "read_record";

#[path = "fixture.rs"]
#[expect(dead_code, reason = "FIELDS is used by owned-record suites")]
mod fixture;

use fixture::{BUFFER, ROW_LEN, ROWS_1, ROWS_10, ROWS_100, ROWS_1000, check, drop_it};

fn options() -> ParseOptions {
    ParseOptions::new().headers(Headers::None).buffer_capacity(BUFFER)
}

fn slice_parser(input: &'static [u8]) -> (SliceReader<'static, Csv>, &'static [u8]) {
    let parser = SliceReader::<Csv>::new(input, options()).unwrap_or_else(|error| panic!("invalid benchmark config: {error}"));
    (parser, input)
}

fn push_parser(input: &'static [u8]) -> (ByteReader<Csv>, &'static [u8]) {
    let parser = ByteReader::<Csv>::new(options()).unwrap_or_else(|error| panic!("invalid benchmark config: {error}"));
    (parser, input)
}

/// A `csv-core` reader plus the output buffers it writes fields into.
///
/// coseva allocates its buffers when the parser is built, so `csv-core`'s
/// equivalent storage is allocated here too rather than inside the measured
/// region.
// The generated benchmark module below takes the `csv_core` name, so the crate
// itself is reached through an absolute path everywhere in this file.
fn core_reader(input: &'static [u8]) -> (::csv_core::Reader, Vec<u8>, Vec<usize>, &'static [u8]) {
    (::csv_core::ReaderBuilder::new().build(), vec![0; ROW_LEN], vec![0; 16], input)
}

#[apply(benchmark!)]
#[metabench::benchmark(SLICE, READ_RECORD, "slice")]
#[bench::rows_1(args = (ROWS_1), setup = slice_parser, teardown = drop_it)]
#[bench::rows_10(args = (ROWS_10), setup = slice_parser, teardown = drop_it)]
#[bench::rows_100(args = (ROWS_100), setup = slice_parser, teardown = drop_it)]
#[bench::rows_1000(args = (ROWS_1000), setup = slice_parser, teardown = drop_it)]
fn slice(state: (SliceReader<'static, Csv>, &'static [u8])) -> (u64, SliceReader<'static, Csv>) {
    let (mut parser, input) = state;
    let mut total = 0_u64;
    while let Some(mut line) = parser.next_line().unwrap_or_else(|error| panic!("benchmark input failed: {error}")) {
        let record = line.record().unwrap_or_else(|error| panic!("benchmark input failed: {error}"));
        for index in 0..record.len() {
            total = total.wrapping_add(record.get(index).map_or(0, <[u8]>::len) as u64);
        }
    }
    (black_box(check(total, input)), parser)
}

// The push front end, handed the whole record in one chunk. `finish` stays
// inside the measured region because it signals EOF once per stream, even for
// these newline-terminated inputs.
#[apply(benchmark!)]
#[metabench::benchmark(PUSH, READ_RECORD, "push")]
#[bench::rows_1(args = (ROWS_1), setup = push_parser, teardown = drop_it)]
#[bench::rows_10(args = (ROWS_10), setup = push_parser, teardown = drop_it)]
#[bench::rows_100(args = (ROWS_100), setup = push_parser, teardown = drop_it)]
#[bench::rows_1000(args = (ROWS_1000), setup = push_parser, teardown = drop_it)]
fn push(state: (ByteReader<Csv>, &'static [u8])) -> (u64, ReaderItems<'static, [u8; 0], Csv>) {
    let (mut parser, input) = state;
    let mut total = 0_u64;
    {
        let mut items = parser.push(input).unwrap_or_else(|error| panic!("benchmark input failed: {error}"));
        total = total.wrapping_add(drain(&mut items));
    }
    let mut tail = parser.finish().unwrap_or_else(|error| panic!("benchmark input failed: {error}"));
    total = total.wrapping_add(drain(&mut tail));
    (black_box(check(total, input)), tail)
}

fn drain<B: AsRef<[u8]>>(items: &mut ReaderItems<'_, B, Csv>) -> u64 {
    let mut total = 0_u64;
    while let Some(mut line) = items.next_line().unwrap_or_else(|error| panic!("benchmark input failed: {error}")) {
        let record = line.record().unwrap_or_else(|error| panic!("benchmark input failed: {error}"));
        for index in 0..record.len() {
            total = total.wrapping_add(record.get(index).map_or(0, <[u8]>::len) as u64);
        }
    }
    total
}

// `csv-core` reading the same record into its caller-supplied buffers. The loop
// mirrors the coseva cases: read one record, then walk its fields in index
// order summing their lengths. `csv-core` reports field ends rather than
// fields, so the lengths come from successive differences.
#[apply(benchmark!)]
#[metabench::benchmark(CSV_CORE, READ_RECORD, "csv_core")]
#[bench::rows_1(args = (ROWS_1), setup = core_reader, teardown = drop_it)]
#[bench::rows_10(args = (ROWS_10), setup = core_reader, teardown = drop_it)]
#[bench::rows_100(args = (ROWS_100), setup = core_reader, teardown = drop_it)]
#[bench::rows_1000(args = (ROWS_1000), setup = core_reader, teardown = drop_it)]
fn csv_core(state: (::csv_core::Reader, Vec<u8>, Vec<usize>, &'static [u8])) -> (u64, (::csv_core::Reader, Vec<u8>, Vec<usize>)) {
    let (mut reader, mut output, mut ends, corpus) = state;
    let mut total = 0_u64;
    let mut input: &[u8] = corpus;
    loop {
        let (result, read, _written, fields) = reader.read_record(input, &mut output, &mut ends);
        input = &input[read..];
        match result {
            ::csv_core::ReadRecordResult::Record => {
                let mut start = 0;
                for &end in &ends[..fields] {
                    total = total.wrapping_add((end - start) as u64);
                    start = end;
                }
            }
            ::csv_core::ReadRecordResult::End => break,
            ::csv_core::ReadRecordResult::InputEmpty => {}
            other => panic!("benchmark input failed: {other:?}"),
        }
    }
    (black_box(check(total, corpus)), (reader, output, ends))
}

const BOOKMARKS: &str = "read_record/bookmarks";
type BookmarkState = (SliceReader<'static, Dynamic>, u64);
static PLAIN: LazyLock<Vec<u8>> = LazyLock::new(|| b"abc,def\n".repeat(2048));
static MULTI: LazyLock<Vec<u8>> = LazyLock::new(|| b"\"a\nb\",c\n".repeat(2048));
static COMMENT: LazyLock<Vec<u8>> = LazyLock::new(|| b"#ab\nc,d\n".repeat(2048));

fn bookmark_state(input: &'static [u8], rows: usize, query: bool) -> BookmarkState {
    let comments = input[0] == b'#';
    let format = FormatOptions::CSV.comment(comments.then_some(b'#'));
    let reader = SliceReader::with_options(&input[..8 * rows], format, options()).expect("valid bookmark benchmark options");
    let lines = u64::from(comments || input[0] == b'"') + 1;
    let n = rows as u64;
    let expected = 2 * n + if query { n + lines * n * (n + 1) / 2 } else { 0 };
    (reader, expected)
}

fn verify_bookmarks((total, (_, expected)): (u64, BookmarkState)) {
    assert_eq!(total, expected);
}

macro_rules! bookmarks {
    ($id:ident, $function:ident, $name:literal, $input:ident, $query:literal) => {
        #[apply(benchmark!)]
        #[metabench::benchmark($id, BOOKMARKS, $name)]
        #[bench::rows_256(args = (&$input, 256, $query), setup = bookmark_state, teardown = verify_bookmarks)]
        #[bench::rows_512(args = (&$input, 512, $query), setup = bookmark_state, teardown = verify_bookmarks)]
        #[bench::rows_1024(args = (&$input, 1024, $query), setup = bookmark_state, teardown = verify_bookmarks)]
        #[bench::rows_2048(args = (&$input, 2048, $query), setup = bookmark_state, teardown = verify_bookmarks)]
        fn $function(mut state: BookmarkState) -> (u64, BookmarkState) {
            let mut total = 0;
            while let Some(mut line) = state.0.next_line().expect("valid bookmark corpus") {
                total += line.record().expect("two fields in each generated row").len() as u64;
                if $query {
                    total += state.0.location().line;
                }
            }
            (black_box(total), state)
        }
    };
}

bookmarks!(PLAIN_SCAN, plain_scan, "plain_scan", PLAIN, false);
bookmarks!(PLAIN_QUERY, plain_query, "plain_query", PLAIN, true);
bookmarks!(MULTI_SCAN, multi_scan, "multi_scan", MULTI, false);
bookmarks!(MULTI_QUERY, multi_query, "multi_query", MULTI, true);
bookmarks!(COMMENT_SCAN, comment_scan, "comment_scan", COMMENT, false);
bookmarks!(COMMENT_QUERY, comment_query, "comment_query", COMMENT, true);

suite!(
    SLICE,
    PUSH,
    CSV_CORE,
    PLAIN_SCAN,
    PLAIN_QUERY,
    MULTI_SCAN,
    MULTI_QUERY,
    COMMENT_SCAN,
    COMMENT_QUERY
);
