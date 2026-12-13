// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Filtering by a column predicate, across selectivities.
//!
//! [`next_matching_line`] exists to skip work: it tests one column and only
//! materializes a record when that column matches. How much that is worth
//! depends entirely on how often the predicate is true, which is why
//! selectivity rather than record count is this suite's axis.
//!
//! # The comparison
//!
//! The core comparison scans the short, unquoted 1,000-record corpus and counts
//! matches. The slice cases cover predicates on the first and last columns, the
//! io cases run the separate pushdown the I/O front end implements, and the
//! push cases feed 32-byte chunks so every 51-byte record crosses a chunk
//! boundary, with a 4 KiB variant beside them so chunk-copy cost and filter
//! cost are separable. `manual` reads every record through [`next_line`] and
//! tests column 0 itself, which is what a caller writes without the filter;
//! `csv` does the same through the `csv` crate, which has no filtering path of
//! its own.
//!
//! Two separate families complement that baseline: `long_*` scans 128 records
//! of ~2 KiB each to isolate skip-scan cost, and `stream_shapes` exercises 96
//! quoted, wide, and long records across `io` and `push` with lightweight
//! timed identity guards plus full byte-level checksum validation in untimed
//! teardown.
//!
//! `manual` is the row that matters. `filtered` beating `csv` would say little
//! — the two crates differ for reasons this suite is not about — but `filtered`
//! against `manual` is the same crate over the same bytes with only the filter
//! changed, so their difference is what the filter actually buys.
//!
//! # The two predicates
//!
//! `equals` compares the whole field. `contains` runs the SIMD literal search
//! in `search.rs`, which is a different code path and the one with the more
//! interesting failure mode: a needle that is absent must be proven absent, so
//! the search cannot stop early on a miss.
//!
//! # The corpus
//!
//! 1000 records of a fixed 51 bytes. Matching records contain `Boston` in
//! column 0 and `true` in column 5; misses contain the same-width `Austin` and
//! `nope`. All three corpora are therefore byte-identical in size and every
//! case scans exactly the same number of bytes. Each pair also serves both the
//! equality and contains predicates.
//!
//! Selectivity is `all` (every record matches), `hundredth` (10 matches) and
//! `thousandth` (1 match). Each case asserts its match count, so a filter that
//! stopped matching would fail rather than post a better number.
//!
//! # Results
//!
//! Callgrind instruction counts for one scan of 1000 records.
//!
//! `equals`:
//!
//! | Case       | all       | hundredth | thousandth |
//! |------------|-----------|-----------|------------|
//! | `filtered` |   458,919 |    71,143 |     65,058 |
//! | `manual`   |   346,172 |   341,742 |    341,706 |
//! | `csv`      | 1,011,525 | 1,006,561 |  1,006,530 |
//!
//! `contains`, which runs the SIMD literal search:
//!
//! | Case       | all     | hundredth | thousandth |
//! |------------|---------|-----------|------------|
//! | `filtered` | 533,247 |   138,753 |    131,888 |
//! | `manual`   | 417,188 |   382,538 |    382,223 |
//!
//! # What the numbers say
//!
//! The filter is worth a great deal when it rejects, and still costs something
//! when it does not. At one match in a thousand it runs 5.3× cheaper than
//! testing every record by hand — 65,058 against 341,706 — and 15× cheaper
//! than the `csv` crate. At every record matching it is 33% *dearer* than
//! doing it by hand, 458,919 against 346,172. `contains` behaves the same way,
//! 2.9× cheaper at one in a thousand and 28% dearer at all.
//!
//! Those two rows fit a line. Rejecting a record costs about 65 instructions
//! and accepting one about 459, against a flat 344 or so to parse and test a
//! record by hand. So the filter pays for itself up to roughly 70% selectivity
//! and loses only above it; for `contains`, rejecting at 132 and accepting at
//! 533 against 382-417 by hand, the line crosses at about 68%. A rejection is
//! mostly the literal search. `Boston` is found by scanning for `B`, the byte
//! a static frequency rank rates rarest, which no rejected record holds, so one
//! vector scan passes over a whole run of rejected records. `osto` holds no
//! byte ranked clearly rarer than its final `o`, so it anchors there, and the
//! `o` in every rejected record's `nope` costs a candidate check and a fresh
//! vector scan. That is why `contains` rejects at twice the cost of `equals`
//! here. `next_matching_line` states
//! the crossover on all three parsers, because a threshold that high is one
//! most callers reaching for a filter are on the winning side of and none of
//! them can otherwise know about.
//!
//! # The record is not parsed twice
//!
//! It is tempting to read the `all` column as the cost of a second pass.
//! Profiling says otherwise: the
//! accepted record is parsed exactly once, because `advance_with_filter`
//! publishes `cursor_end` and `materialize_full` reuses the extent rather than
//! re-parsing. `fill_record_spans` accounts for 7% of the profile, not 50%.
//!
//! Three things keep the filter path off the costs a naive implementation
//! would carry. `fill_record_spans` is generic over `F`, so filtering a
//! `SliceReader<Csv>` runs the monomorphized parser rather than the
//! dynamically-dispatched one, worth 8%. `Predicate::is_skippable`, asked
//! once per record whether the literal can be searched for in raw input,
//! answers from a byte set precomputed at construction rather than rescanning
//! the literal, five bitset tests instead, worth a further
//! 18%. And the loop resolves the candidate field's span directly rather than
//! building a whole `Record` to read one field from, four of that type's six
//! fields having no bearing on
//! reading a field; that is worth a further 2.9% on
//! `equals` and 2.7% on `contains`, with every `manual` row unmoved.
//!
//! What remains is about 113 instructions per accepted record for the filter's
//! own bookkeeping. No single piece of that has been identified, and at 33% of
//! a hand-written loop it is small enough that the crossover is documented
//! rather than chased.
//!
//! `contains`'s `manual` row costs 8% less when it misses — 382,223 against
//! 417,188 — because the field test finds `osto` by its final byte, which
//! `Austin` does not hold, so a miss is one failed scan of a six-byte field.
//! `equals` is flat to within 1%, since a comparison against `Austin` fails on
//! its first byte.
//!
//! Against `csv`, which is flat because it has no filtering path to vary,
//! everything here wins: the hand-written coseva loop by 66% and the filter by
//! anything from 55% to 15×, depending on how much it gets to skip.
//!
//! # The three front ends do not filter alike
//!
//! The same predicate over the same bytes, by front end, at the extremes of
//! selectivity:
//!
//! | Front end          | all     | thousandth | All matches ÷ one in 1,000 |
//! |--------------------|---------|------------|----------------------------|
//! | `slice`            | 458,919 |     65,058 |                       7.1× |
//! | `io`               | 493,185 |    110,072 |                       4.5× |
//! | `push` (4 KiB)     | 524,351 |    177,376 |                       3.0× |
//! | `push` (32 B)      | 3.92 M  |     3.89 M |                      1.01× |
//!
//! The `All matches ÷ one in 1,000` column compares two match rates on the same
//! filtered path (selectivity scaling), not filtered versus manual parsing —
//! the separate `filtered` vs `manual` comparison above measures what adopting
//! filtering buys. The slice path skips the most, and the io path nearly as
//! much, a rejected record costing about 45 instructions more there. The push
//! path skips too at 4 KiB chunks, where whole records sit inside one chunk and
//! per-chunk copying no longer dominates, but less: one match in a thousand
//! costs 34% of every record matching, against 14% on the slice path.
//!
//! The 32-byte push rows cannot show this at all, which is why the 4 KiB ones
//! exist: at that size the copy is 80% of the number and swamps the rest.
//!
//! On io, `contains` at one in a thousand costs 176,761 while `equals` costs
//! 110,072. That is the same gap, about 67 instructions per record, as on the
//! slice path (131,888 against 65,058), so it belongs to the predicates'
//! searches rather than to the front end.
//!
//! # Long records, where skipping is most of the cost
//!
//! `long_*` replaces the 51-byte record with a 2 KiB one carrying a single wide
//! filler column, so a rejected record is a scan across many vector blocks
//! rather than a few bytes:
//!
//! | Case                   | all     | sparse  |
//! |------------------------|---------|---------|
//! | `long_equals`          | 496,646 | 338,408 |
//! | `long_contains`        | 506,452 | 331,015 |
//! | `long_late_equals`     | 612,652 | 344,729 |
//! | `long_late_contains`   | 618,148 | 345,292 |
//!
//! `sparse` matches one record in 128 and still costs between a half and two
//! thirds of what accepting all of them does, though it splits no fields and
//! materializes one record. At this record length the skip scan, not the parse
//! it avoids, is what the number is made of.
//!
//! The `long_late_*` pair puts the predicate on the last column instead of the
//! first, which moves the candidate hit to the end of its record and so leaves
//! the span handed to the backward terminator search ending about 2 KiB past
//! the previous record ending. Nearby hits stop in the short scalar tail.
//! `rfind1` checks that 16-byte tail, then scans whole blocks backward
//! with AVX2 or NEON. A clean `x86_64` comparison disables only AVX2 for the
//! scalar control. `long_late_equals` falls from 388,183 to 297,119 instructions
//! at full selectivity and from 461,361 to 449,982 in the sparse case.
//! `long_late_contains` falls from 394,263 to 303,199 and from 461,939 to
//! 450,560. The short tail avoids vector setup for nearby record endings.
//!
//! # A needle long enough for the two-way search
//!
//! Both needles above are shorter than eight bytes. `long_needle_contains`
//! searches column 1 for `achusetts`, nine bytes that every record holds, so
//! the pushdown search and the field test both run the two-way search once
//! per record, from a factorization the predicate computes once when it is
//! built.
//!
//! # What this does not measure
//!
//! The suite deliberately fixes record width within each corpus and uses two
//! push chunk sizes. It does not sweep field width or column count; those are
//! separate scaling axes.
//!
//! Numbers in this file are comparable only to each other; `fixture.rs`
//! records the measurement showing why.
//!
//! [`next_matching_line`]: coseva::stream::adapters::SliceReader::next_matching_line
//! [`next_line`]: coseva::stream::adapters::SliceReader::next_line

#![expect(clippy::panic, reason = "a bad fixture must fail loudly")]

use std::fmt::Write as _;
use std::hint::black_box;
use std::io::Cursor;

use coseva::config::{Headers, ParseOptions};
use coseva::format::Csv;
use coseva::stream::adapters::{IoReader, SliceReader};
use coseva::stream::{ByteReader, ReaderItems};
use coseva::{ByteRecord, Predicate, Record};
use macro_rules_attribute::apply;

#[macro_use]
mod support;

const EQUALS: &str = "equals";
const CONTAINS: &str = "contains";

#[path = "fixture.rs"]
#[expect(
    dead_code,
    reason = "this suite builds its own two-valued corpus and counts matches instead of bytes"
)]
mod fixture;

#[path = "filter_corpus.rs"]
mod filter_corpus;

use filter_corpus::{
    ALL, EARLY_HIT, EARLY_NEEDLE, HUNDREDTH, LATE_HIT, LATE_NEEDLE, LONG_ALL, LONG_NEEDLE, LONG_ROW_LEN, LONG_ROWS, LONG_SPARSE, ROW_LEN,
    THOUSANDTH,
};
use fixture::{BUFFER, FIELDS, drop_it};

/// Smaller than one record, forcing every push record across a chunk boundary.
const PUSH_CHUNK: usize = 32;

/// Larger than one record by enough that most records sit whole inside a chunk.
///
/// At [`PUSH_CHUNK`] the per-chunk copy dominates and hides whatever the filter
/// does, so the two sizes are measured separately rather than averaged: this
/// one is where a pushdown on the push front end would become visible.
const PUSH_CHUNK_LARGE: usize = 4096;

/// The corpus and the number of its records that match, so every case can
/// assert it counted them all.
type Input = (&'static [u8], u64);

static ALL_IN: Input = (&ALL, 1000);
static HUNDREDTH_IN: Input = (&HUNDREDTH, 10);
static THOUSANDTH_IN: Input = (&THOUSANDTH, 1);

static LONG_ALL_IN: Input = (&LONG_ALL, LONG_ROWS as u64);
static LONG_SPARSE_IN: Input = (&LONG_SPARSE, 1);

fn check(found: u64, expected: u64) -> u64 {
    assert_eq!(found, expected, "benchmark matched the wrong records");
    found
}

fn options() -> ParseOptions {
    ParseOptions::new().headers(Headers::None).buffer_capacity(BUFFER)
}

type SliceState = (SliceReader<'static, Csv>, Predicate, u64);

fn equals_state(input: Input) -> SliceState {
    state(input, Predicate::equals(0, EARLY_HIT))
}

fn late_equals_state(input: Input) -> SliceState {
    state(input, Predicate::equals(5, LATE_HIT))
}

/// The same predicate keyed by header name instead of index.
///
/// Headers are *provided* rather than read from the corpus so the bytes
/// scanned stay identical to the indexed cases and the two are directly
/// comparable: the difference is the column resolution and nothing else.
fn named_state(input: Input) -> SliceState {
    let (bytes, expected) = input;
    let headers = ByteRecord::from_iter([&b"city"[..], b"state", b"pop", b"lat", b"lon", b"flag"]);
    let parser = SliceReader::<Csv>::new(
        bytes,
        ParseOptions::new().headers(Headers::Provided(headers)).buffer_capacity(BUFFER),
    )
    .unwrap_or_else(|error| panic!("invalid benchmark config: {error}"));
    (parser, Predicate::equals("city", EARLY_HIT), expected)
}

fn contains_state(input: Input) -> SliceState {
    state(input, Predicate::contains(0, EARLY_NEEDLE))
}

fn late_contains_state(input: Input) -> SliceState {
    state(input, Predicate::contains(5, LATE_NEEDLE))
}

/// Every corpus matches [`LONG_NEEDLE`] in all of its records.
static LONG_NEEDLE_IN: Input = (&THOUSANDTH, 1000);

fn long_needle_contains_state(input: Input) -> SliceState {
    state(input, Predicate::contains(1, LONG_NEEDLE))
}

fn state(input: Input, predicate: Predicate) -> SliceState {
    let (bytes, expected) = input;
    let parser = SliceReader::<Csv>::new(bytes, options()).unwrap_or_else(|error| panic!("invalid benchmark config: {error}"));
    (parser, predicate, expected)
}

/// Slice filtered cases using predicate pushdown.
fn run_filtered(state: SliceState) -> (u64, SliceReader<'static, Csv>, Predicate) {
    let (mut parser, predicate, expected) = state;
    let mut found = 0_u64;
    while let Some(mut line) = parser
        .next_matching_line(&predicate)
        .unwrap_or_else(|error| panic!("benchmark input failed: {error}"))
    {
        let record = line.record().unwrap_or_else(|error| panic!("benchmark input failed: {error}"));
        found = found.wrapping_add(record.len() as u64 / FIELDS as u64);
    }
    (black_box(check(found, expected)), parser, predicate)
}

#[apply(benchmark!)]
#[metabench::benchmark(EQUALS_FILTERED, EQUALS, "equals_filtered")]
#[bench::all(args = (ALL_IN), setup = equals_state, teardown = drop_it)]
#[bench::hundredth(args = (HUNDREDTH_IN), setup = equals_state, teardown = drop_it)]
#[bench::thousandth(args = (THOUSANDTH_IN), setup = equals_state, teardown = drop_it)]
fn equals_filtered(state: SliceState) -> (u64, SliceReader<'static, Csv>, Predicate) {
    run_filtered(state)
}

#[apply(benchmark!)]
#[metabench::benchmark(CONTAINS_FILTERED, CONTAINS, "contains_filtered")]
#[bench::all(args = (ALL_IN), setup = contains_state, teardown = drop_it)]
#[bench::hundredth(args = (HUNDREDTH_IN), setup = contains_state, teardown = drop_it)]
#[bench::thousandth(args = (THOUSANDTH_IN), setup = contains_state, teardown = drop_it)]
fn contains_filtered(state: SliceState) -> (u64, SliceReader<'static, Csv>, Predicate) {
    run_filtered(state)
}

#[apply(benchmark!)]
#[metabench::benchmark(LATE_EQUALS_FILTERED, EQUALS, "late_equals_filtered")]
#[bench::all(args = (ALL_IN), setup = late_equals_state, teardown = drop_it)]
#[bench::hundredth(args = (HUNDREDTH_IN), setup = late_equals_state, teardown = drop_it)]
#[bench::thousandth(args = (THOUSANDTH_IN), setup = late_equals_state, teardown = drop_it)]
fn late_equals_filtered(state: SliceState) -> (u64, SliceReader<'static, Csv>, Predicate) {
    run_filtered(state)
}

#[apply(benchmark!)]
#[metabench::benchmark(LATE_CONTAINS_FILTERED, CONTAINS, "late_contains_filtered")]
#[bench::all(args = (ALL_IN), setup = late_contains_state, teardown = drop_it)]
#[bench::hundredth(args = (HUNDREDTH_IN), setup = late_contains_state, teardown = drop_it)]
#[bench::thousandth(args = (THOUSANDTH_IN), setup = late_contains_state, teardown = drop_it)]
fn late_contains_filtered(state: SliceState) -> (u64, SliceReader<'static, Csv>, Predicate) {
    run_filtered(state)
}

#[apply(benchmark!)]
#[metabench::benchmark(LONG_NEEDLE_CONTAINS_FILTERED, CONTAINS, "long_needle_contains")]
#[bench::all(args = (LONG_NEEDLE_IN), setup = long_needle_contains_state, teardown = drop_it)]
fn long_needle_contains_filtered(state: SliceState) -> (u64, SliceReader<'static, Csv>, Predicate) {
    run_filtered(state)
}

/// Push-reader state for chunked filtering where every 32-byte chunk splits a
/// record boundary.
type PushState = (ByteReader<Csv>, Predicate, &'static [u8], u64);

fn push_state(input: Input, predicate: Predicate) -> PushState {
    let (bytes, expected) = input;
    let parser = ByteReader::<Csv>::new(options()).unwrap_or_else(|error| panic!("invalid benchmark config: {error}"));
    (parser, predicate, bytes, expected)
}

fn push_equals_state(input: Input) -> PushState {
    push_state(input, Predicate::equals(0, EARLY_HIT))
}

fn push_late_equals_state(input: Input) -> PushState {
    push_state(input, Predicate::equals(5, LATE_HIT))
}

fn push_contains_state(input: Input) -> PushState {
    push_state(input, Predicate::contains(0, EARLY_NEEDLE))
}

fn push_late_contains_state(input: Input) -> PushState {
    push_state(input, Predicate::contains(5, LATE_NEEDLE))
}

fn drain_filtered<B: AsRef<[u8]>>(items: &mut ReaderItems<'_, B, Csv>, predicate: &Predicate) -> u64 {
    let mut found = 0_u64;
    while let Some(mut line) = items
        .next_matching_line(predicate)
        .unwrap_or_else(|error| panic!("benchmark input failed: {error}"))
    {
        let record = line.record().unwrap_or_else(|error| panic!("benchmark input failed: {error}"));
        found = found.wrapping_add(record.len() as u64 / FIELDS as u64);
    }
    found
}

fn run_push_filtered(state: PushState, chunk_bytes: usize) -> (u64, ReaderItems<'static, [u8; 0], Csv>, Predicate) {
    let (mut parser, predicate, input, expected) = state;
    let mut found = 0_u64;
    for slice in input.chunks(chunk_bytes) {
        let mut items = parser.push(slice).unwrap_or_else(|error| panic!("benchmark input failed: {error}"));
        found = found.wrapping_add(drain_filtered(&mut items, &predicate));
    }
    let mut tail = parser.finish().unwrap_or_else(|error| panic!("benchmark input failed: {error}"));
    found = found.wrapping_add(drain_filtered(&mut tail, &predicate));
    (black_box(check(found, expected)), tail, predicate)
}

macro_rules! push_benchmark {
    ($group:ident, $identity:ident, $name:ident, $label:literal, $setup:ident, $chunk:expr) => {
        #[apply(benchmark!)]
        #[metabench::benchmark($identity, $group, $label)]
        #[bench::all(args = (ALL_IN), setup = self::$setup, teardown = drop_it)]
        #[bench::hundredth(args = (HUNDREDTH_IN), setup = self::$setup, teardown = drop_it)]
        #[bench::thousandth(args = (THOUSANDTH_IN), setup = self::$setup, teardown = drop_it)]
        fn $name(state: PushState) -> (u64, ReaderItems<'static, [u8; 0], Csv>, Predicate) {
            run_push_filtered(state, $chunk)
        }
    };
}

push_benchmark!(
    EQUALS,
    PUSH_EQUALS_FILTERED,
    push_equals_filtered,
    "push_equals_filtered",
    push_equals_state,
    PUSH_CHUNK
);
push_benchmark!(
    EQUALS,
    PUSH_LATE_EQUALS_FILTERED,
    push_late_equals_filtered,
    "push_late_equals_filtered",
    push_late_equals_state,
    PUSH_CHUNK
);
push_benchmark!(
    CONTAINS,
    PUSH_CONTAINS_FILTERED,
    push_contains_filtered,
    "push_contains_filtered",
    push_contains_state,
    PUSH_CHUNK
);
push_benchmark!(
    CONTAINS,
    PUSH_LATE_CONTAINS_FILTERED,
    push_late_contains_filtered,
    "push_late_contains_filtered",
    push_late_contains_state,
    PUSH_CHUNK
);

// The same work at a chunk size spanning about eighty records, so the per-chunk
// copy no longer dominates and the filter's own cost is separable.
push_benchmark!(
    EQUALS,
    PUSH_EQUALS_FILTERED_LARGE,
    push_equals_filtered_large,
    "push_equals_filtered_large",
    push_equals_state,
    PUSH_CHUNK_LARGE
);
push_benchmark!(
    CONTAINS,
    PUSH_CONTAINS_FILTERED_LARGE,
    push_contains_filtered_large,
    "push_contains_filtered_large",
    push_contains_state,
    PUSH_CHUNK_LARGE
);

/// I/O-reader state exercising the streaming front end's own pushdown path.
type IoState = (IoReader<Cursor<&'static [u8]>, Csv>, Predicate, u64);

fn io_state(input: Input, predicate: Predicate) -> IoState {
    let (bytes, expected) = input;
    let parser = IoReader::<_, Csv>::new(Cursor::new(bytes), options()).unwrap_or_else(|error| panic!("invalid benchmark config: {error}"));
    (parser, predicate, expected)
}

fn io_equals_state(input: Input) -> IoState {
    io_state(input, Predicate::equals(0, EARLY_HIT))
}

fn io_contains_state(input: Input) -> IoState {
    io_state(input, Predicate::contains(0, EARLY_NEEDLE))
}

fn run_io_filtered(state: IoState) -> (u64, IoReader<Cursor<&'static [u8]>, Csv>, Predicate) {
    let (mut parser, predicate, expected) = state;
    let mut found = 0_u64;
    while let Some(mut line) = parser
        .next_matching_line(&predicate)
        .unwrap_or_else(|error| panic!("benchmark input failed: {error}"))
    {
        let record = line.record().unwrap_or_else(|error| panic!("benchmark input failed: {error}"));
        found = found.wrapping_add(record.len() as u64 / FIELDS as u64);
    }
    (black_box(check(found, expected)), parser, predicate)
}

#[apply(benchmark!)]
#[metabench::benchmark(IO_EQUALS_FILTERED, EQUALS, "io_equals_filtered")]
#[bench::all(args = (ALL_IN), setup = io_equals_state, teardown = drop_it)]
#[bench::hundredth(args = (HUNDREDTH_IN), setup = io_equals_state, teardown = drop_it)]
#[bench::thousandth(args = (THOUSANDTH_IN), setup = io_equals_state, teardown = drop_it)]
fn io_equals_filtered(state: IoState) -> (u64, IoReader<Cursor<&'static [u8]>, Csv>, Predicate) {
    run_io_filtered(state)
}

#[apply(benchmark!)]
#[metabench::benchmark(IO_CONTAINS_FILTERED, CONTAINS, "io_contains_filtered")]
#[bench::all(args = (ALL_IN), setup = io_contains_state, teardown = drop_it)]
#[bench::hundredth(args = (HUNDREDTH_IN), setup = io_contains_state, teardown = drop_it)]
#[bench::thousandth(args = (THOUSANDTH_IN), setup = io_contains_state, teardown = drop_it)]
fn io_contains_filtered(state: IoState) -> (u64, IoReader<Cursor<&'static [u8]>, Csv>, Predicate) {
    run_io_filtered(state)
}

/// The long corpus counts matched records rather than fields, because a long
/// record has three columns and the short one has six.
fn run_long_filtered(state: SliceState) -> (u64, SliceReader<'static, Csv>, Predicate) {
    let (mut parser, predicate, expected) = state;
    let mut found = 0_u64;
    while let Some(mut line) = parser
        .next_matching_line(&predicate)
        .unwrap_or_else(|error| panic!("benchmark input failed: {error}"))
    {
        let record = line.record().unwrap_or_else(|error| panic!("benchmark input failed: {error}"));
        found = found.wrapping_add(u64::from(record.len() == 3));
    }
    (black_box(check(found, expected)), parser, predicate)
}

/// Verify outside the timed loop that the long-record reader consumed the full
/// corpus and reached EOF.
fn verify_long_eof((found, mut parser, predicate): (u64, SliceReader<'static, Csv>, Predicate)) {
    assert_eq!(
        parser.location().byte,
        LONG_ROW_LEN * LONG_ROWS,
        "long-record reader stopped before EOF"
    );
    assert!(
        parser
            .next_line()
            .unwrap_or_else(|error| panic!("long-record EOF check failed: {error}"))
            .is_none(),
        "long-record reader had unread records remaining"
    );
    drop((found, parser, predicate));
}

/// The long corpus's flag column, roughly 2 KiB into the record.
///
/// A predicate here puts the candidate hit at the *end* of its record, so the
/// span the skip path hands to the backward terminator search ends far past the
/// previous record ending. That forces `rfind1` beyond its short scalar tail
/// and into the reverse vector scan. A hit in column 0 stays near the ending.
const LONG_LATE_COLUMN: usize = 2;

fn long_late_equals_state(input: Input) -> SliceState {
    state(input, Predicate::equals(LONG_LATE_COLUMN, LATE_HIT))
}

fn long_late_contains_state(input: Input) -> SliceState {
    state(input, Predicate::contains(LONG_LATE_COLUMN, LATE_NEEDLE))
}

// A skipped 2 KiB record is a scan across every block it occupies, so these are
// the cases in which the cost of the skip path, rather than of parsing what it
// accepts, is what the number is made of.
#[apply(benchmark!)]
#[metabench::benchmark(LONG_EQUALS_FILTERED, EQUALS, "long_equals_filtered")]
#[bench::all(args = (LONG_ALL_IN), setup = equals_state, teardown = verify_long_eof)]
#[bench::sparse(args = (LONG_SPARSE_IN), setup = equals_state, teardown = verify_long_eof)]
fn long_equals_filtered(state: SliceState) -> (u64, SliceReader<'static, Csv>, Predicate) {
    run_long_filtered(state)
}

#[apply(benchmark!)]
#[metabench::benchmark(LONG_CONTAINS_FILTERED, CONTAINS, "long_contains_filtered")]
#[bench::all(args = (LONG_ALL_IN), setup = contains_state, teardown = verify_long_eof)]
#[bench::sparse(args = (LONG_SPARSE_IN), setup = contains_state, teardown = verify_long_eof)]
fn long_contains_filtered(state: SliceState) -> (u64, SliceReader<'static, Csv>, Predicate) {
    run_long_filtered(state)
}

// The two cases that drive the backward vector scan.
#[apply(benchmark!)]
#[metabench::benchmark(LONG_LATE_EQUALS_FILTERED, EQUALS, "long_late_equals_filtered")]
#[bench::all(args = (LONG_ALL_IN), setup = long_late_equals_state, teardown = verify_long_eof)]
#[bench::sparse(args = (LONG_SPARSE_IN), setup = long_late_equals_state, teardown = verify_long_eof)]
fn long_late_equals_filtered(state: SliceState) -> (u64, SliceReader<'static, Csv>, Predicate) {
    run_long_filtered(state)
}

#[apply(benchmark!)]
#[metabench::benchmark(LONG_LATE_CONTAINS_FILTERED, CONTAINS, "long_late_contains_filtered")]
#[bench::all(args = (LONG_ALL_IN), setup = long_late_contains_state, teardown = verify_long_eof)]
#[bench::sparse(args = (LONG_SPARSE_IN), setup = long_late_contains_state, teardown = verify_long_eof)]
fn long_late_contains_filtered(state: SliceState) -> (u64, SliceReader<'static, Csv>, Predicate) {
    run_long_filtered(state)
}

// The cost of a name-keyed predicate, which resolves its column once per run
// and then compares the cached name per record it accepts.
#[apply(benchmark!)]
#[metabench::benchmark(NAMED_FILTERED, EQUALS, "named_filtered")]
#[bench::all(args = (ALL_IN), setup = named_state, teardown = drop_it)]
#[bench::hundredth(args = (HUNDREDTH_IN), setup = named_state, teardown = drop_it)]
#[bench::thousandth(args = (THOUSANDTH_IN), setup = named_state, teardown = drop_it)]
fn named_filtered(state: SliceState) -> (u64, SliceReader<'static, Csv>, Predicate) {
    run_filtered(state)
}

/// Manual scan baseline: what a caller writes without predicate pushdown.
fn run_manual(state: SliceState) -> (u64, SliceReader<'static, Csv>, Predicate) {
    let (mut parser, predicate, expected) = state;
    let mut found = 0_u64;
    while let Some(mut line) = parser.next_line().unwrap_or_else(|error| panic!("benchmark input failed: {error}")) {
        let record = line.record().unwrap_or_else(|error| panic!("benchmark input failed: {error}"));
        if predicate.matches_field(record.get(0)) {
            found = found.wrapping_add(record.len() as u64 / FIELDS as u64);
        }
    }
    (black_box(check(found, expected)), parser, predicate)
}

#[apply(benchmark!)]
#[metabench::benchmark(EQUALS_MANUAL, EQUALS, "equals_manual")]
#[bench::all(args = (ALL_IN), setup = equals_state, teardown = drop_it)]
#[bench::hundredth(args = (HUNDREDTH_IN), setup = equals_state, teardown = drop_it)]
#[bench::thousandth(args = (THOUSANDTH_IN), setup = equals_state, teardown = drop_it)]
fn equals_manual(state: SliceState) -> (u64, SliceReader<'static, Csv>, Predicate) {
    run_manual(state)
}

#[apply(benchmark!)]
#[metabench::benchmark(CONTAINS_MANUAL, CONTAINS, "contains_manual")]
#[bench::all(args = (ALL_IN), setup = contains_state, teardown = drop_it)]
#[bench::hundredth(args = (HUNDREDTH_IN), setup = contains_state, teardown = drop_it)]
#[bench::thousandth(args = (THOUSANDTH_IN), setup = contains_state, teardown = drop_it)]
fn contains_manual(state: SliceState) -> (u64, SliceReader<'static, Csv>, Predicate) {
    run_manual(state)
}

/// External baseline using the `csv` crate, which has no filtering path.
type CsvState = (::csv::Reader<Cursor<&'static [u8]>>, ::csv::ByteRecord, Predicate, u64);

fn csv_state(input: Input) -> CsvState {
    let (bytes, expected) = input;
    let reader = ::csv::ReaderBuilder::new()
        .has_headers(false)
        .buffer_capacity(BUFFER)
        .from_reader(Cursor::new(bytes));
    (
        reader,
        ::csv::ByteRecord::with_capacity(ROW_LEN, FIELDS),
        Predicate::equals(0, EARLY_HIT),
        expected,
    )
}

#[apply(benchmark!)]
#[metabench::benchmark(CSV_MANUAL, EQUALS, "csv_manual")]
#[bench::all(args = (ALL_IN), setup = csv_state, teardown = drop_it)]
#[bench::hundredth(args = (HUNDREDTH_IN), setup = csv_state, teardown = drop_it)]
#[bench::thousandth(args = (THOUSANDTH_IN), setup = csv_state, teardown = drop_it)]
fn csv_manual(state: CsvState) -> (u64, ::csv::Reader<Cursor<&'static [u8]>>, ::csv::ByteRecord, Predicate) {
    let (mut reader, mut record, predicate, expected) = state;
    let mut found = 0_u64;
    while reader
        .read_byte_record(&mut record)
        .unwrap_or_else(|error| panic!("benchmark input failed: {error}"))
    {
        if predicate.matches_field(record.get(0)) {
            found = found.wrapping_add(record.len() as u64 / FIELDS as u64);
        }
    }
    (black_box(check(found, expected)), reader, record, predicate)
}

const STREAM_SHAPES: &str = "stream_shapes";
const SHAPE_ROWS: usize = 96;
const LONG_SHAPE_FIELD: [u8; 2048] = [b'x'; 2048];
const DEFAULT_SHAPE_FIELD: &[u8] = b"xy";

/// Representative streaming-filter fixture shapes (not a systematic field-width
/// or column-count sweep):
/// - `Quoted`: 6 columns with embedded commas, doubled quotes, and newlines in
///   column 0.
/// - `Wide`: 32 columns with the same quoted column 0 and predicate on the last
///   column.
/// - `Long`: 6 columns adding a 2 KiB quoted filler field in column 1.
///
/// The full byte-level checksum is computed from the unescaped original field
/// bytes during setup and verified against parsed records in untimed teardown;
/// timed iterations check match count, column count, predicate-column equality,
/// and a constant-time row-identity digest instead.
#[derive(Clone, Copy)]
enum StreamShape {
    Quoted,
    Wide,
    Long,
}

impl StreamShape {
    const fn columns(self) -> usize {
        match self {
            Self::Wide => 32,
            Self::Quoted | Self::Long => 6,
        }
    }
}

struct ShapeInput {
    bytes: Vec<u8>,
    predicate: Predicate,
    columns: usize,
    chunk: usize,
    matches: u64,
    identity: u64,
    checksum: u64,
}

fn field_checksum(index: usize, bytes: &[u8]) -> u64 {
    bytes.iter().enumerate().fold(0, |sum, (offset, byte)| {
        sum.wrapping_add((index as u64 + 1) * (offset as u64 + 1) * u64::from(*byte))
    })
}

fn row_identity(first_field: &[u8]) -> u64 {
    let tag = first_field.get(3).copied().unwrap_or(0);
    (first_field.len() as u64).wrapping_mul(257).wrapping_add(u64::from(tag))
}

fn shape_input(shape: StreamShape, stride: usize, contains: bool, chunk: usize) -> ShapeInput {
    let columns = shape.columns();
    let mut bytes = Vec::new();
    let mut first_field = String::with_capacity(32);
    let mut matches = 0_u64;
    let mut identity = 0_u64;
    let mut checksum = 0_u64;
    for row in 0..SHAPE_ROWS {
        let hit = row % stride == 0;
        first_field.clear();
        write!(&mut first_field, "row{row},\"quoted\"\nnext").expect("writing to String cannot fail");
        let last_field: &[u8] = if hit { EARLY_HIT } else { b"Austin" };
        for index in 0..columns {
            let field: &[u8] = if index == 0 {
                first_field.as_bytes()
            } else if index == columns - 1 {
                last_field
            } else if matches!(shape, StreamShape::Long) && index == 1 {
                &LONG_SHAPE_FIELD
            } else {
                DEFAULT_SHAPE_FIELD
            };
            if index != 0 {
                bytes.push(b',');
            }
            bytes.push(b'"');
            for &byte in field {
                bytes.push(byte);
                if byte == b'"' {
                    bytes.push(b'"');
                }
            }
            bytes.push(b'"');
            if hit {
                checksum = checksum.wrapping_add(field_checksum(index, field));
            }
        }
        bytes.push(b'\n');
        if hit {
            matches += 1;
            identity = identity.wrapping_add(row_identity(first_field.as_bytes()));
        }
    }
    let predicate = if contains {
        Predicate::contains(columns - 1, EARLY_NEEDLE)
    } else {
        Predicate::equals(columns - 1, EARLY_HIT)
    };
    ShapeInput {
        bytes,
        predicate,
        columns,
        chunk,
        matches,
        identity,
        checksum,
    }
}

type ShapeIo = (IoReader<Cursor<Vec<u8>>, Csv>, Predicate, usize, u64, u64, u64);

fn shape_io(shape: StreamShape, stride: usize, contains: bool) -> ShapeIo {
    let input = shape_input(shape, stride, contains, BUFFER);
    let parser =
        IoReader::<_, Csv>::new(Cursor::new(input.bytes), options()).unwrap_or_else(|error| panic!("invalid benchmark config: {error}"));
    (
        parser,
        input.predicate,
        input.columns,
        input.matches,
        input.identity,
        input.checksum,
    )
}

fn shape_push(shape: StreamShape, stride: usize, contains: bool, chunk: usize) -> (ByteReader<Csv>, ShapeInput) {
    let parser = ByteReader::<Csv>::new(options()).unwrap_or_else(|error| panic!("invalid benchmark config: {error}"));
    (parser, shape_input(shape, stride, contains, chunk))
}

fn shape_record_checksum(record: &Record<'_>) -> u64 {
    (0..record.len()).fold(0_u64, |sum, index| {
        sum.wrapping_add(field_checksum(index, record.get(index).expect("missing field")))
    })
}

fn check_shape_match(record: &Record<'_>, columns: usize) -> u64 {
    assert_eq!(record.len(), columns, "wrong stream-shape column count");
    assert_eq!(record.get(columns - 1), Some(EARLY_HIT), "matched wrong predicate column");
    row_identity(record.get(0).expect("missing first field"))
}

/// Untimed teardown that replays the I/O stream to verify the full byte-level
/// field checksum outside the measured loop.
fn verify_shape_io((_identity, (parser, predicate, _columns, matches, _expected_id, expected_checksum)): (u64, ShapeIo)) {
    let bytes = parser.into_inner().into_inner();
    let mut verifier =
        IoReader::<_, Csv>::new(Cursor::new(bytes), options()).unwrap_or_else(|error| panic!("invalid benchmark config: {error}"));
    let (mut found, mut checksum) = (0_u64, 0_u64);
    while let Some(mut line) = verifier
        .next_matching_line(&predicate)
        .unwrap_or_else(|error| panic!("shape verify failed: {error}"))
    {
        let record = line.record().unwrap_or_else(|error| panic!("shape record failed: {error}"));
        checksum = checksum.wrapping_add(shape_record_checksum(&record));
        found += 1;
    }
    assert_eq!((found, checksum), (matches, expected_checksum), "shape I/O checksum mismatch");
}

/// Untimed teardown that replays the chunked push stream to verify the full
/// byte-level field checksum outside the measured loop.
fn verify_shape_push((_identity, tail, input): (u64, ReaderItems<'static, [u8; 0], Csv>, ShapeInput)) {
    drop(tail);
    let mut verifier = ByteReader::<Csv>::new(options()).unwrap_or_else(|error| panic!("invalid benchmark config: {error}"));
    let (mut found, mut checksum) = (0_u64, 0_u64);
    for slice in input.bytes.chunks(input.chunk) {
        let mut items = verifier.push(slice).unwrap_or_else(|error| panic!("shape verify failed: {error}"));
        while let Some(mut line) = items
            .next_matching_line(&input.predicate)
            .unwrap_or_else(|error| panic!("shape verify failed: {error}"))
        {
            let record = line.record().unwrap_or_else(|error| panic!("shape record failed: {error}"));
            checksum = checksum.wrapping_add(shape_record_checksum(&record));
            found += 1;
        }
    }
    let mut finish = verifier.finish().unwrap_or_else(|error| panic!("shape verify failed: {error}"));
    while let Some(mut line) = finish
        .next_matching_line(&input.predicate)
        .unwrap_or_else(|error| panic!("shape verify failed: {error}"))
    {
        let record = line.record().unwrap_or_else(|error| panic!("shape record failed: {error}"));
        checksum = checksum.wrapping_add(shape_record_checksum(&record));
        found += 1;
    }
    assert_eq!((found, checksum), (input.matches, input.checksum), "shape push checksum mismatch");
}

macro_rules! shape_io_benchmark {
    ($id:ident, $function:ident, $label:literal, $contains:literal) => {
        #[apply(benchmark_large!)]
        #[metabench::benchmark($id, STREAM_SHAPES, $label)]
        #[bench::quoted_all(args = (StreamShape::Quoted, 1, $contains), setup = self::shape_io, teardown = self::verify_shape_io)]
        #[bench::quoted_sparse(args = (StreamShape::Quoted, 96, $contains), setup = self::shape_io, teardown = self::verify_shape_io)]
        #[bench::wide_all(args = (StreamShape::Wide, 1, $contains), setup = self::shape_io, teardown = self::verify_shape_io)]
        #[bench::wide_sparse(args = (StreamShape::Wide, 96, $contains), setup = self::shape_io, teardown = self::verify_shape_io)]
        #[bench::long_all(args = (StreamShape::Long, 1, $contains), setup = self::shape_io, teardown = self::verify_shape_io)]
        #[bench::long_sparse(args = (StreamShape::Long, 96, $contains), setup = self::shape_io, teardown = self::verify_shape_io)]
        fn $function(state: ShapeIo) -> (u64, ShapeIo) {
            let (mut parser, predicate, columns, matches, expected_identity, expected_checksum) = state;
            let (mut found, mut identity) = (0_u64, 0_u64);
            while let Some(mut line) = parser
                .next_matching_line(&predicate)
                .unwrap_or_else(|error| panic!("filter failed: {error}"))
            {
                let record = line.record().unwrap_or_else(|error| panic!("record failed: {error}"));
                identity = identity.wrapping_add(check_shape_match(&record, columns));
                found += 1;
            }
            assert_eq!((found, identity), (matches, expected_identity));
            black_box((
                identity,
                (parser, predicate, columns, matches, expected_identity, expected_checksum),
            ))
        }
    };
}

macro_rules! shape_push_benchmark {
    ($id:ident, $function:ident, $label:literal, $contains:literal, $chunk:literal) => {
        #[apply(benchmark_large!)]
        #[metabench::benchmark($id, STREAM_SHAPES, $label)]
        #[bench::quoted_all(args = (StreamShape::Quoted, 1, $contains, $chunk), setup = self::shape_push, teardown = self::verify_shape_push)]
        #[bench::quoted_sparse(args = (StreamShape::Quoted, 96, $contains, $chunk), setup = self::shape_push, teardown = self::verify_shape_push)]
        #[bench::wide_all(args = (StreamShape::Wide, 1, $contains, $chunk), setup = self::shape_push, teardown = self::verify_shape_push)]
        #[bench::wide_sparse(args = (StreamShape::Wide, 96, $contains, $chunk), setup = self::shape_push, teardown = self::verify_shape_push)]
        #[bench::long_all(args = (StreamShape::Long, 1, $contains, $chunk), setup = self::shape_push, teardown = self::verify_shape_push)]
        #[bench::long_sparse(args = (StreamShape::Long, 96, $contains, $chunk), setup = self::shape_push, teardown = self::verify_shape_push)]
        fn $function(state: (ByteReader<Csv>, ShapeInput)) -> (u64, ReaderItems<'static, [u8; 0], Csv>, ShapeInput) {
            let (mut parser, input) = state;
            let (mut found, mut identity) = (0_u64, 0_u64);
            for slice in input.bytes.chunks($chunk) {
                let mut items = parser.push(slice).unwrap_or_else(|error| panic!("filter failed: {error}"));
                while let Some(mut line) = items
                    .next_matching_line(&input.predicate)
                    .unwrap_or_else(|error| panic!("filter failed: {error}"))
                {
                    let record = line.record().unwrap_or_else(|error| panic!("record failed: {error}"));
                    identity = identity.wrapping_add(check_shape_match(&record, input.columns));
                    found += 1;
                }
            }
            let mut tail = parser.finish().unwrap_or_else(|error| panic!("filter failed: {error}"));
            while let Some(mut line) = tail
                .next_matching_line(&input.predicate)
                .unwrap_or_else(|error| panic!("filter failed: {error}"))
            {
                let record = line.record().unwrap_or_else(|error| panic!("record failed: {error}"));
                identity = identity.wrapping_add(check_shape_match(&record, input.columns));
                found += 1;
            }
            assert_eq!((found, identity), (input.matches, input.identity));
            black_box((identity, tail, input))
        }
    };
}

shape_io_benchmark!(SHAPE_IO_EQUALS, shape_io_equals, "io_equals", false);
shape_io_benchmark!(SHAPE_IO_CONTAINS, shape_io_contains, "io_contains", true);
shape_push_benchmark!(SHAPE_PUSH_EQUALS, shape_push_equals, "push_equals_4096", false, 4096);
shape_push_benchmark!(SHAPE_PUSH_CONTAINS, shape_push_contains, "push_contains_4096", true, 4096);
shape_push_benchmark!(SHAPE_PUSH_EQUALS_SMALL, shape_push_equals_small, "push_equals_32", false, 32);
shape_push_benchmark!(SHAPE_PUSH_CONTAINS_SMALL, shape_push_contains_small, "push_contains_32", true, 32);

suite!(
    SHAPE_IO_EQUALS,
    SHAPE_IO_CONTAINS,
    SHAPE_PUSH_EQUALS,
    SHAPE_PUSH_CONTAINS,
    SHAPE_PUSH_EQUALS_SMALL,
    SHAPE_PUSH_CONTAINS_SMALL,
    EQUALS_FILTERED,
    LATE_EQUALS_FILTERED,
    PUSH_EQUALS_FILTERED,
    PUSH_LATE_EQUALS_FILTERED,
    PUSH_EQUALS_FILTERED_LARGE,
    IO_EQUALS_FILTERED,
    LONG_EQUALS_FILTERED,
    LONG_LATE_EQUALS_FILTERED,
    NAMED_FILTERED,
    EQUALS_MANUAL,
    CSV_MANUAL,
    CONTAINS_FILTERED,
    LATE_CONTAINS_FILTERED,
    PUSH_CONTAINS_FILTERED,
    PUSH_LATE_CONTAINS_FILTERED,
    PUSH_CONTAINS_FILTERED_LARGE,
    IO_CONTAINS_FILTERED,
    LONG_CONTAINS_FILTERED,
    LONG_LATE_CONTAINS_FILTERED,
    LONG_NEEDLE_CONTAINS_FILTERED,
    CONTAINS_MANUAL,
);
