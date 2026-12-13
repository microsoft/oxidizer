// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Building a record index, and seeking with one.
//!
//! An index turns "read record 900,000" from a scan of everything before it
//! into an offset lookup and a parser positioned at that offset. Whether that
//! is worth doing depends on two numbers this suite exists to supply: what
//! building the index costs per record, and what a seek costs once
//! it is built.
//!
//! # Three ways to build
//!
//! [`CsvIndex::build`] parses the source and keeps a byte offset and a
//! physical line per record in memory, packed in blocks of 64 records.
//! [`coseva::index::create`]
//! parses the same source but streams each position straight to a writer
//! and keeps nothing, so its working set is constant no matter how long the
//! file is. [`coseva::index::generate`] has no source to parse: it encodes typed
//! values into a document with [`CsvEncode`] and indexes the record it just
//! wrote, in the same pass, so a caller building a document from values
//! already in memory is not made to write it and read it back just to index
//! it. Every record `generate` writes is still fully validated against the
//! index's own limits before being counted — by scanning the record's own
//! bytes for field and record boundaries wherever that scan alone can settle
//! the question, falling back to a parser only for the formats where it
//! cannot. All three are measured, because each exists for a caller who does
//! not have what the other two assume, and deserves to know the price of the
//! guarantee it buys.
//!
//! # Validating what `generate` just wrote
//!
//! `FastValidator` is what makes that validation cheap: built once per call
//! to `generate`, not once per record, it walks a record's bytes looking for
//! the same delimiter, quote and terminator a parser would, using the same
//! SIMD-accelerated search the crate's own borrowed parser already uses to do
//! it. For a safe, unambiguous dialect this settles a record's field count,
//! field lengths and total length — everything [`Limits`] governs — without
//! ever constructing a parser. [`Quoting::Raw`] and other ambiguity-capable
//! configurations are excluded from the standalone fast-validator path up
//! front, since encoded output in those dialects can be structurally ambiguous
//! in ways that require `RecordValidator`. Inside `RecordValidator`, an
//! unambiguous [`Quoting::Raw`] record without a configured comment byte can
//! still be settled by its internal fast raw scan, falling back to a single
//! [`ByteReader`] lazily constructed and reused across the whole call only when
//! the scan cannot confidently settle a record. `generate_raw` benchmarks
//! [`Quoting::Raw`] generation through `RecordValidator` alongside the
//! standalone fast-validator paths.
//!
//! A clean-build comparison disables counted emission and its limit proof
//! in the control. On `x86_64` Rust 1.100.1, the marginal instruction counts
//! fall from 2,813 to 1,982 for City and from 2,176 to 1,619 for long fields.
//! Narrow numeric rows fall from 536 to 517, and wide rows fall from 19,817
//! to 12,692. Raw and quoted fallback counts stay within 0.01% of the control.
//! Counts use `(rows_1000 - rows_100) / 900`.
//! Counted emission preserves the static format through the terminator write.
//! Its inline sink methods remove newline bookkeeping for rendered numbers.
//!
//! Loading validates complete blocks directly in the reader's buffer.
//! The body digest includes buffered bytes once and excludes the trailer.
//! Split blocks retain exact reads, and noncanonical blocks retain repacking.
//!
//! A clean `x86_64` comparison reduces the marginal cost from 44.63 to
//! 7.94 instructions per record. The final totals are 3,802 for 100 records
//! and 10,952 for 1,000. This uses 82.2% fewer instructions than the rebuilt
//! control. It exceeds a tenfold reduction from the historical 81.3 count.
//! Inlining block validation avoids a large fallible callback per block.
//! Corrupt-format, interrupted-read, and truncation tests still apply.
//!
//! Cold index paths use a fixed header array and cache at most 64 KiB of
//! directory offsets. Packed writes do not zero bytes that they overwrite.
//! A clean 1,000-row comparison measures these allocation reductions:
//!
//! | Case | Allocations before / after | Bytes before / after |
//! |------|----------------------------:|---------------------:|
//! | Create | 12 / 10 | 21,253 / 18,920 |
//! | Generate | 20 / 18 | 32,249 / 29,916 |
//! | Generate narrow | 19 / 17 | 18,981 / 17,632 |
//! | Generate wide | 21 / 19 | 44,541 / 42,208 |
//! | Save | 2 / 1 | 8,285 / 8,192 |
//!
//! Generation instruction totals fall from 2,144,862 to 2,136,420 for City,
//! 568,845 to 565,177 for narrow rows, and 12,433,622 to 12,426,284 for wide rows.
//! The original 8 KiB buffers remain. Source byte counts do not estimate
//! record counts for eager reservations. A redundant probe seek is removed.
//!
//! Replacing one indexing worker with the calling thread loses hash/index
//! overlap. Consecutive Criterion comparisons pin both versions to the same
//! eight physical cores. At two/four workers, plain input takes
//! 17.43/14.93 ms before and 20.09/16.31 ms after.
//! Quoted input improves from 34.49/29.23 to 30.59/27.06 ms.
//! That tradeoff is rejected, so all indexing workers still overlap hashing.
//!
//! # The two ways to seek
//!
//! `at_first`, `at_middle` and `at_last` all do the same work: resolve one
//! record to a location, stand up a parser there, and read that record. The
//! record number is swept only to demonstrate that it does not matter, which
//! is the whole claim an index makes. `reader_at_*` asks the same of
//! [`CsvIndexReader`], which reads positions back from the index rather than
//! holding them.
//!
//! `seek` includes [`CsvIndex::validate_source`], because
//! [`CsvIndex::parser_at`] hashes the full source slice on every seek: an
//! index is bound to the exact bytes it was built from, and the API refuses to
//! hand back a parser without checking. `reader_seek` instead calls
//! [`CsvIndexReader::parser_at_reader`], which verifies the index on first use
//! and checks the source length rather than hashing the full source stream.
//! Both checks are part of what each seek API costs, so they are measured
//! rather than hidden.
//!
//! # Binding a source
//!
//! [`CsvIndex::parser_at`] validates its source on every call, because
//! nothing tells it two calls were ever given the same bytes to compare.
//! [`CsvIndex::bind`] validates once and returns a [`BoundSource`], whose own
//! [`BoundSource::parser_at`] skips that check: it already holds the exact
//! slice `bind` validated, so there is nothing left to recheck. This exists
//! for a caller who seeks the same source repeatedly, where the choice is
//! between paying [`CsvIndex::validate_source`]'s cost once, up front, or
//! once per seek. `seek_by_size` and `bound_seek` measure exactly that
//! choice, swept over corpus size rather than position, since size is what
//! binding changes the cost of.
//!
//! # Results
//!
//! Callgrind instruction counts. Per record for the build, shape and
//! persistence groups is `(rows_1000 - rows_100) / 900`, which cancels the
//! fixed setup.
//!
//! Building:
//!
//! | Case       | 1      | 10     | 100     | 1000      | Per record |
//! |------------|--------|--------|---------|-----------|------------|
//! | `build`    |  2,972 |  6,486 |  38,838 |   356,100 |        353 |
//! | `create`   | 16,242 | 21,895 |  79,731 |   670,605 |        657 |
//! | `generate` | 10,129 | 37,855 | 313,656 | 3,104,532 |      3,101 |
//!
//! Five more `generate` calls, each varying one thing about the record's shape
//! rather than its size, to separate what the byte count buys from what the
//! field count, quoting or a single long field costs:
//!
//! | Case              | 1      | 10      | 100       | 1000       | Per record |
//! |-------------------|--------|---------|-----------|------------|------------|
//! | `generate_narrow` |  6,542 |  10,851 |    54,363 |    477,523 |        470 |
//! | `generate_wide`   | 30,519 | 235,957 | 2,311,351 | 23,074,292 |     23,070 |
//! | `generate_quoted` | 10,483 |  42,523 |   352,217 |  3,535,002 |      3,536 |
//! | `generate_raw`    | 10,524 |  39,240 |   324,773 |  3,212,849 |      3,209 |
//! | `generate_long`   |  9,242 |  26,377 |   225,745 |  2,189,346 |      2,182 |
//!
//! Saving an index into a `Vec` with [`CsvIndex::save_to`] and loading it back
//! over a `Cursor` with [`CsvIndex::load_from`], for an index of 100 and of
//! 1000 records (the `load_from` row below is the historical pre-buffered-block
//! baseline; the current buffered-block loader measures 7.94 instructions per
//! record, 3,802 for 100 and 10,952 for 1,000, as noted above):
//!
//! | Case                     | 100    | 1000   | Per record |
//! |--------------------------|--------|--------|------------|
//! | `save_to`                |  1,880 |  6,488 |        5.1 |
//! | `load_from` (historical) | 10,874 | 84,026 |       81.3 |
//!
//! Seeking one record of a 1000-record index. This is a fixed cost, and the
//! record number is swept only to show that it is:
//!
//! | Case          | first  | middle | last   |
//! |---------------|--------|--------|--------|
//! | `seek`        | 35,808 | 35,845 | 35,448 |
//! | `reader_seek` | 12,457 | 12,536 | 11,683 |
//!
//! Seeking the last record of an index, corpus size swept instead of position:
//!
//! | Case           | 1     | 10    | 100   | 1000   |
//! |----------------|-------|-------|-------|--------|
//! | `seek_by_size` | 2,006 | 2,410 | 5,415 | 35,448 |
//! | `bound_seek`   | 1,888 | 1,925 | 1,925 |  1,925 |
//!
//! # What the numbers say
//!
//! Seeking does not depend on how far into the file the record is. `seek` spans
//! 397 instructions across the whole corpus, 1.1%, and `reader_seek` 853, 7.3%.
//! That is the property an index is bought for, and it is worth having as a
//! measurement rather than as a description of the data structure. What little
//! varies is where a record sits in its block of 64: the first record of a
//! block is its header, and any later one also reads its entry. `reader_seek`'s
//! last position is cheaper than its first two rather than dearer, which rules
//! out a scan.
//!
//! Streaming the index costs about 1.9 times as much per record as building it
//! in memory, 657 against 353, and pays a much larger fixed cost, 16,242
//! instructions before the first record against 2,972. Most of the per-record
//! difference is the full parse `create` runs where `build` only finds where
//! each record starts. So `create` is not something to reach for by default,
//! but it is what a bounded working set costs, and on any file large enough to
//! need one the fixed cost stops mattering.
//!
//! `generate` costs 3,101 instructions per record on `City`'s six fields, about
//! 5 times `create` and 9 times `build`, because it does more than either. In
//! one pass it encodes a typed value, writes it, indexes the record, and
//! validates it against the same limits a stored source would face.
//! `generate_narrow`, at 470 instructions per record for a single `u32` field,
//! is the floor that per-record bookkeeping alone costs once field count and
//! quoting stop being variables, and it already sits below `create`.
//! `generate_wide` writes a hundred two-byte fields and lands at 23,070 per
//! record, about 231 per field. The per-field cost does not change as a record
//! grows wider: it is linear in field count, as a boundary scan should be.
//! `generate_quoted` forces every field through the quoted-field scan instead
//! of the unquoted one and costs 14% more than plain `generate`, so quoting is
//! not what makes validation expensive here.
//!
//! `generate_long` writes a different record: a short name, a `u32` and a
//! summary of about 300 bytes that needs no quotes. It costs 2,182 per record,
//! less than `generate`, because it has three fields and no floats, where
//! `City` has six fields and two `f64` to format. So 300 bytes in one field
//! cost less than three more fields and two floats, since the boundary scan is
//! one pass over whatever length a field turns out to have.
//!
//! `generate_raw` exercises [`Quoting::Raw`] mode, which bypasses the
//! standalone `FastValidator` and enters `RecordValidator`. Because raw
//! emission writes fields unescaped, a record's bytes can contain delimiters or
//! terminators that require a real parser to resolve. Inside `RecordValidator`,
//! unambiguous raw records without a comment byte can still take the internal
//! fast raw scan, while ambiguous records (or comment-enabled formats) fall
//! back to a single lazily initialized [`ByteReader`] reused across the call.
//! That reuse is not a shortcut through the checks: `tests/index_generate.rs`
//! verifies that fallback reparsing still catches oversized fields, excess
//! fields, and quoting ambiguity at every point in the reused parser's
//! lifetime, including after many earlier records have already passed. Measured
//! in the historical baseline above, `generate_raw` cost 3.5% more than plain
//! `generate` per record.
//!
//! Saving costs 5.1 instructions per record; loading cost 81.3 in the
//! historical baseline above before buffered-block validation reduced it to
//! 7.94 instructions per record. `save_to` writes the blocks the index already
//! holds, whereas `load_from` validates stored blocks, packs positions into
//! tables, and verifies checksums, paying per record for work `save_to` does
//! not do.
//!
//! `seek` costs 2.9 times `reader_seek`, at 35,808 against 12,457, which
//! inverts what the shapes suggest: one reads positions from blocks already in
//! memory, the other from a `Cursor`. The difference is
//! [`CsvIndex::validate_source`], which `parser_at` runs over the entire source
//! on every seek and `parser_at_reader` cannot, having no slice to run it over.
//! These two rows therefore do not measure the same work: the gap is the price
//! of a safety check, not a reason to prefer the reader. It also means `seek`'s
//! cost is proportional to the size of the file rather than to anything about
//! the index, which is worth knowing before seeking in a loop.
//!
//! `seek_by_size` and `bound_seek` measure that proportionality by sweeping
//! corpus size instead of position. `seek_by_size`, a plain `parser_at` call,
//! grows from 2,006 instructions at one row to 35,448 at a thousand, because
//! `validate_source` hashes the whole source every call. `bound_seek`, the same
//! seek through a [`BoundSource`] returned by [`CsvIndex::bind`], stays between
//! 1,888 and 1,925 across the same range, because that hash happened once, in
//! `bind`, and [`BoundSource::parser_at`] never touches the source again. This
//! is not inferred from the flat shape: `tests/index.rs` proves it directly by
//! counting calls into the source's own `AsRef` implementation and showing
//! `bind` makes exactly one while repeated seeks make none. A caller seeking
//! the same source more than a handful of times pays the hash once under `bind`
//! instead of once per seek, and the saving grows with the source, not with the
//! number of seeks.
//!
//! Building does less than a parse. It finds where each record starts and
//! checks the record against the limits, but it never materializes a field. An
//! index is therefore a one-pass investment that makes every later access
//! independent of position.
//!
//! # Index size
//!
//! Measured on the same corpus, whose records are a fixed 51 bytes:
//!
//! | Records | Source bytes | Index bytes | Per record |
//! |---------|--------------|-------------|------------|
//! | 1       |           51 |         150 |     150.00 |
//! | 10      |          510 |         168 |      16.80 |
//! | 100     |        5,100 |         371 |       3.71 |
//! | 1000    |       51,000 |       2,493 |       2.49 |
//!
//! Records are stored in blocks of 64. A block keeps its first record's
//! offset and line whole, in a 17-byte header with an 8-byte slot in a
//! directory of blocks, and every later record as an offset from the first,
//! in the fewest of 1, 2, 4 or 8 bytes that hold the block's widest. These
//! 51-byte rows need 2, so an index costs about 2.4 bytes per record
//! asymptotically (1,500,000 records take 2.36) over 125 bytes of header and
//! checksums. The in-memory index holds the same blocks, with a 32-byte
//! header each, so it costs about 2.5 bytes per record without the header.
//!
//! An index is therefore 5% of the size of this source. Rows of up to about
//! 1 KiB need the same 2 bytes; longer rows need 4, about 4.4 bytes per
//! record.
//!
//! The line is not redundant with the record number in general, since a quoted
//! field may contain a newline and push a record past its ordinal line. It is
//! what lets an error raised after a seek report the physical line rather than
//! only the record, which is the reason both are kept. A block stores its lines
//! only when one of its records does not begin one line after the last, so a
//! source without quoted newlines pays nothing for them; the worst case, with
//! both stored 8 bytes wide, is about 16.4 bytes per record.
//!
//! # Building past a million records
//!
//! `build_large` builds a 1,500,000-record copy of the corpus, 76.5 MB, and
//! is read for its heap rather than its instructions. Run with
//! `--gungraun-arg=--tools=dhat`, DHAT reports three blocks and a peak of
//! 3,703,396 bytes: 23,438 block headers at 32 bytes, 2,953,124 bytes of
//! 2-byte entries, and the parser's 256-byte buffer. `--allocations` counts
//! the same three. Both tables are reserved once, from the record count and
//! entry width the source's size predicts, so neither grows on the way.
//!
//! # Building in parallel
//!
//! `build_parallel` builds a 16 MiB copy of the corpus, twice the size at
//! which a build goes parallel, and like `build_large` is read for its heap.
//! It needs `--features parallel`, and the build splits the document among
//! `available_parallelism` workers, which `taskset` sets: under
//! `taskset -c 0-3`, DHAT reports a peak of 826,753 bytes and `--allocations`
//! counts 56, and about 152 with sixteen CPUs. One CPU takes the serial path,
//! at 8. The count follows the workers, not the document: DHAT attributes 16
//! of its 42 blocks to finding the CPU count and spawning five threads, four
//! workers and the boundary scan, and each worker allocates its parser and its
//! own tables. The calling thread hashes the source while the workers index
//! it, and the stitch that joins the workers' blocks copies them as stored.
//! Without `parallel` the same document takes the serial path, at
//! 126,236,738 instructions.
//!
//! # What this does not measure
//!
//! The `paths` group covers `build_path`, `create_path`, `save`, `load`, and
//! `CsvIndexReader::open`. Each case uses its own temporary directory.
//! These end-to-end costs include filesystem work and depend on the host.
//! The `persisting` group isolates `save_to` and `load_from` with memory sinks.
//! The suite does not compare `csv-index`, which is not a dependency.
//!
//! Numbers in this file are comparable only to each other; `fixture.rs`
//! records the measurement showing why.
//!
//! [`CsvIndex::build`]: coseva::index::CsvIndex::build
//! [`coseva::index::create`]: coseva::index::create
//! [`coseva::index::generate`]: coseva::index::coseva::index::generate
//! [`CsvIndex::bind`]: coseva::index::CsvIndex::bind
//! [`CsvIndex::save_to`]: coseva::index::CsvIndex::save_to
//! [`CsvIndex::load_from`]: coseva::index::CsvIndex::load_from
//! [`CsvIndex::parser_at`]: coseva::index::CsvIndex::parser_at
//! [`CsvIndex::validate_source`]: coseva::index::CsvIndex::validate_source
//! [`CsvIndexReader`]: coseva::index::CsvIndexReader
//! [`BoundSource`]: coseva::index::BoundSource
//! [`BoundSource::parser_at`]: coseva::index::BoundSource::parser_at
//! [`CsvEncode`]: coseva::encoding::CsvEncode
//! [`Limits`]: coseva::config::Limits
//! [`Quoting::Raw`]: coseva::config::Quoting::Raw
//! [`ByteReader`]: coseva::stream::ByteReader

#![expect(clippy::panic, reason = "a bad fixture must fail loudly")]

use std::fs::File;
use std::hint::black_box;
use std::io::Cursor;
use std::num::NonZeroUsize;
use std::path::PathBuf;
use std::sync::Mutex;

use coseva::config::{EmitOptions, FormatOptions, Quoting, WriteHeaders};
use coseva::encoding::CsvEncode;
use coseva::index::{BoundSource, CsvIndex, CsvIndexReader, IndexOptions};
use coseva::stream::adapters::IoReader;
use macro_rules_attribute::apply;

#[macro_use]
mod support;

const BUILDING: &str = "building";
const GENERATE_SHAPES: &str = "generate_shapes";
const PERSISTING: &str = "persisting";
const SEEKING: &str = "seeking";
const BOUND_SEEKING: &str = "bound_seeking";
const PATHS: &str = "paths";

#[path = "fixture.rs"]
#[expect(dead_code, reason = "this suite indexes the shared corpus but uses none of its checksum helpers")]
mod fixture;

use fixture::{ROWS_1, ROWS_10, ROWS_100, ROWS_1000, drop_it};

/// The record every seek case asks for in the `at_middle` position.
const MIDDLE: usize = 500;

/// The last record of the 1000-record corpus.
const LAST: usize = 999;

/// Assert the index found one entry per record, so a case cannot quietly index
/// a truncated source and still look cheap.
fn check(index: &CsvIndex, input: &[u8]) -> u64 {
    let expected = (input.len() / fixture::ROW_LEN) as u64;
    let last = usize::try_from(expected - 1).expect("corpus fits in usize");
    assert!(
        index.record_offset(last).is_some() && index.record_offset(last + 1).is_none(),
        "benchmark indexed the wrong number of records"
    );
    expected
}

#[apply(benchmark!)]
#[metabench::benchmark(BUILD, BUILDING, "build")]
#[bench::rows_1(args = (ROWS_1), teardown = drop_it)]
#[bench::rows_10(args = (ROWS_10), teardown = drop_it)]
#[bench::rows_100(args = (ROWS_100), teardown = drop_it)]
#[bench::rows_1000(args = (ROWS_1000), teardown = drop_it)]
fn build(input: &'static [u8]) -> CsvIndex {
    let index = CsvIndex::build(input, IndexOptions::default()).unwrap_or_else(|error| panic!("benchmark input failed: {error}"));
    black_box(check(&index, input));
    index
}

/// Records in the `build_large` document: half again past 2^20, so the
/// build's tables hold well over a million positions.
const LARGE_ROWS: usize = 1_500_000;

fn large_source(rows: usize) -> Vec<u8> {
    fixture::ROW.repeat(rows)
}

// The suite builds without `parallel`, so this document of more than 8 MiB
// still takes the serial path. Its point is the tables' peak heap and
// allocation count, which DHAT and `--allocations` report; its instruction
// count is dominated by the same per-record work `build` already measures.
#[apply(benchmark_per_iteration!)]
#[metabench::benchmark(BUILD_LARGE, BUILDING, "build_large")]
#[bench::rows_1500000(args = (LARGE_ROWS), setup = large_source, teardown = drop_it)]
fn build_large(input: Vec<u8>) -> (CsvIndex, Vec<u8>) {
    let index = CsvIndex::build(&input, IndexOptions::default()).unwrap_or_else(|error| panic!("benchmark input failed: {error}"));
    black_box(check(&index, &input));
    (index, input)
}

/// Records in the `build_parallel` document: the fewest that pass 16 MiB, so
/// the build takes the parallel path whenever the suite has `parallel`.
const PARALLEL_ROWS: usize = (16 << 20) / fixture::ROW_LEN + 1;

// Without `parallel` this is a serial build of the same document, which makes
// the two runs a direct comparison. Like `build_large`, it is read for its
// heap and allocations, at a CPU count pinned with `taskset`.
#[apply(benchmark_per_iteration!)]
#[metabench::benchmark(BUILD_PARALLEL, BUILDING, "build_parallel")]
#[bench::mib_16(args = (PARALLEL_ROWS), setup = large_source, teardown = drop_it)]
fn build_parallel(input: Vec<u8>) -> (CsvIndex, Vec<u8>) {
    let index = CsvIndex::build(&input, IndexOptions::default()).unwrap_or_else(|error| panic!("benchmark input failed: {error}"));
    black_box(check(&index, &input));
    (index, input)
}

// The `Vec` behind the cursor is pre-sized in setup, so the measured region
// pays for writing the index rather than for growing the buffer it lands in.
fn create_state(input: &'static [u8]) -> (&'static [u8], Cursor<Vec<u8>>) {
    let records = input.len() / fixture::ROW_LEN;
    (input, Cursor::new(Vec::with_capacity(64 + records * 16)))
}

#[apply(benchmark!)]
#[metabench::benchmark(CREATE, BUILDING, "create")]
#[bench::rows_1(args = (ROWS_1), setup = create_state, teardown = drop_it)]
#[bench::rows_10(args = (ROWS_10), setup = create_state, teardown = drop_it)]
#[bench::rows_100(args = (ROWS_100), setup = create_state, teardown = drop_it)]
#[bench::rows_1000(args = (ROWS_1000), setup = create_state, teardown = drop_it)]
fn create(state: (&'static [u8], Cursor<Vec<u8>>)) -> CsvIndexReader<Cursor<Vec<u8>>> {
    let (input, sink) = state;
    coseva::index::create(input, sink, IndexOptions::default()).unwrap_or_else(|error| panic!("benchmark input failed: {error}"))
}

/// 8,193 blocks of 64 tiny records (524,352 rows), pushing the directory past
/// the 64 KiB in-memory cache so finalization spills to block readback.
const SPILL_ROWS: usize = 8_193 * 64;

fn create_spill_state(rows: usize) -> (Vec<u8>, Cursor<Vec<u8>>) {
    let input = b"a\n".repeat(rows);
    let sink = Cursor::new(Vec::with_capacity(64 + rows * 4));
    (input, sink)
}

#[apply(benchmark_per_iteration!)]
#[metabench::benchmark(CREATE_SPILL, BUILDING, "create_spill")]
#[bench::rows_524352(args = (SPILL_ROWS), setup = create_spill_state, teardown = drop_it)]
fn create_spill(state: (Vec<u8>, Cursor<Vec<u8>>)) -> (CsvIndexReader<Cursor<Vec<u8>>>, Vec<u8>) {
    let (input, sink) = state;
    let reader = coseva::index::create(input.as_slice(), sink, IndexOptions::default())
        .unwrap_or_else(|error| panic!("benchmark input failed: {error}"));
    assert_eq!(reader.len(), SPILL_ROWS as u64, "benchmark indexed the wrong number of records");
    (black_box(reader), input)
}

// The same row [`fixture::ROW`] parses, as a struct, so `generate` writes
// exactly the corpus `build` and `create` read. Kept local rather than moved
// into `fixture.rs`, since that module is shared by suites that only ever
// read and none of them need a `CsvEncode` type.
#[derive(Clone, CsvEncode)]
#[expect(clippy::struct_field_names, reason = "the field names are the corpus's header names")]
struct City {
    city: &'static str,
    state: &'static str,
    population: u32,
    latitude: f64,
    longitude: f64,
    coastal: bool,
}

static CITY: City = City {
    city: "Boston",
    state: "Massachusetts",
    population: 4_500_000,
    latitude: 42.3601,
    longitude: -71.0589,
    coastal: true,
};

/// Values, a pre-sized document sink and a pre-sized index sink, so the
/// measured region pays for encoding and indexing rather than for growing
/// either buffer it lands in.
type GenerateState = (Vec<City>, Cursor<Vec<u8>>, Cursor<Vec<u8>>);

fn generate_state(rows: usize) -> GenerateState {
    let values = vec![CITY.clone(); rows];
    let out = Cursor::new(Vec::with_capacity(rows * fixture::ROW_LEN + 64));
    let idx = Cursor::new(Vec::with_capacity(64 + rows * 16));
    (values, out, idx)
}

#[apply(benchmark!)]
#[metabench::benchmark(GENERATE, BUILDING, "generate")]
#[bench::rows_1(args = (1), setup = generate_state, teardown = drop_it)]
#[bench::rows_10(args = (10), setup = generate_state, teardown = drop_it)]
#[bench::rows_100(args = (100), setup = generate_state, teardown = drop_it)]
#[bench::rows_1000(args = (1000), setup = generate_state, teardown = drop_it)]
fn generate(state: GenerateState) -> CsvIndexReader<Cursor<Vec<u8>>> {
    let (values, out, idx) = state;
    let rows = values.len();
    let reader = coseva::index::generate(
        out,
        idx,
        values,
        IndexOptions::default(),
        EmitOptions::new()
            .headers(WriteHeaders::None)
            .output_chunk_size(NonZeroUsize::new(fixture::BUFFER).expect("nonzero")),
    )
    .unwrap_or_else(|error| panic!("benchmark input failed: {error}"));
    assert_eq!(reader.len(), rows as u64, "benchmark generated the wrong number of records");
    black_box(reader)
}

// `generate` above already exercises `FastValidator`'s common case: a handful
// of short, unquoted fields. The five cases below each change exactly one
// axis of a record's shape away from that baseline, isolating what the shape
// of a record — rather than its count — costs. Every case shares `generate`'s
// own structure (encode into a pre-sized document sink, index into a
// pre-sized index sink, assert the record count) so a row is comparable
// across cases the same way it already is across corpus sizes.

/// A record of one short field, narrower than `City`, isolating the
/// fixed per-record cost (encode, entry write, checksum, top-level
/// [`Limits`] checks) from any per-field cost the other cases below add on
/// top of it.
#[derive(Clone, CsvEncode)]
struct Narrow {
    value: u32,
}

type NarrowState = (Vec<Narrow>, Cursor<Vec<u8>>, Cursor<Vec<u8>>);

fn narrow_state(rows: usize) -> NarrowState {
    let values = vec![Narrow { value: 42 }; rows];
    let out = Cursor::new(Vec::with_capacity(rows * 8 + 64));
    let idx = Cursor::new(Vec::with_capacity(64 + rows * 16));
    (values, out, idx)
}

#[apply(benchmark!)]
#[metabench::benchmark(GENERATE_NARROW, GENERATE_SHAPES, "generate_narrow")]
#[bench::rows_1(args = (1), setup = narrow_state, teardown = drop_it)]
#[bench::rows_10(args = (10), setup = narrow_state, teardown = drop_it)]
#[bench::rows_100(args = (100), setup = narrow_state, teardown = drop_it)]
#[bench::rows_1000(args = (1000), setup = narrow_state, teardown = drop_it)]
fn generate_narrow(state: NarrowState) -> CsvIndexReader<Cursor<Vec<u8>>> {
    let (values, out, idx) = state;
    let rows = values.len();
    let reader = coseva::index::generate(
        out,
        idx,
        values,
        IndexOptions::default(),
        EmitOptions::new()
            .headers(WriteHeaders::None)
            .output_chunk_size(NonZeroUsize::new(fixture::BUFFER).expect("nonzero")),
    )
    .unwrap_or_else(|error| panic!("benchmark input failed: {error}"));
    assert_eq!(reader.len(), rows as u64, "benchmark generated the wrong number of records");
    black_box(reader)
}

/// The number of columns [`Wide`] encodes, matching `decode_wide.rs`'s own
/// hundred-column convention for what this crate calls a "wide" record.
const WIDE_COLUMNS: usize = 100;

/// A record of a hundred short fields, to see whether `FastValidator`'s
/// per-field cost scales linearly with field count or carries a hidden cost
/// per record that only a many-field record would expose.
///
/// Implemented by hand rather than derived: a hundred named fields would be
/// pure boilerplate for a shape whose only interesting property is its field
/// count. `tests/emitter.rs`'s `CommaAt` establishes the same
/// hand-written-`CsvEncode` pattern for a field count picked at runtime
/// rather than spelled out in a struct definition.
#[derive(Clone)]
struct Wide;

impl CsvEncode for Wide {
    fn csv_encode<V: coseva::encoding::EncodeVisitor + ?Sized>(&self, visitor: &mut V) -> Result<(), coseva::Error> {
        for index in 0..WIDE_COLUMNS {
            visitor.visit_field(index, "c", b"42")?;
        }
        Ok(())
    }

    fn field_names() -> &'static [&'static str] {
        // Not read by `generate` (no header is written; see
        // `WriteHeaders::None` below), so a hundred identical names cost
        // nothing here.
        &["c"; WIDE_COLUMNS]
    }
}

type WideState = (Vec<Wide>, Cursor<Vec<u8>>, Cursor<Vec<u8>>);

fn wide_state(rows: usize) -> WideState {
    let values = vec![Wide; rows];
    let row_len = WIDE_COLUMNS * 3; // "42," per column, one trailing "\n".
    let out = Cursor::new(Vec::with_capacity(rows * row_len + 64));
    let idx = Cursor::new(Vec::with_capacity(64 + rows * 16));
    (values, out, idx)
}

#[apply(benchmark!)]
#[metabench::benchmark(GENERATE_WIDE, GENERATE_SHAPES, "generate_wide")]
#[bench::rows_1(args = (1), setup = wide_state, teardown = drop_it)]
#[bench::rows_10(args = (10), setup = wide_state, teardown = drop_it)]
#[bench::rows_100(args = (100), setup = wide_state, teardown = drop_it)]
#[bench::rows_1000(args = (1000), setup = wide_state, teardown = drop_it)]
fn generate_wide(state: WideState) -> CsvIndexReader<Cursor<Vec<u8>>> {
    let (values, out, idx) = state;
    let rows = values.len();
    let reader = coseva::index::generate(
        out,
        idx,
        values,
        IndexOptions::default(),
        EmitOptions::new()
            .headers(WriteHeaders::None)
            .output_chunk_size(NonZeroUsize::new(fixture::BUFFER).expect("nonzero")),
    )
    .unwrap_or_else(|error| panic!("benchmark input failed: {error}"));
    assert_eq!(reader.len(), rows as u64, "benchmark generated the wrong number of records");
    black_box(reader)
}

/// Prepare `City` inputs and pre-sized document/index sinks for [`generate_quoted`].
fn quoted_state(rows: usize) -> GenerateState {
    generate_state(rows)
}

/// Generate and index `City` rows under `Quoting::Always`.
///
/// Every field takes `FastValidator::scan_quoted_field` rather than
/// `FastValidator::scan_unquoted_field`. None of `City`'s fields are long
/// enough to escalate past the manual scalar prefix (see
/// `FAST_SCALAR_PREFIX_BYTES` in `src/index/generate.rs`), so this isolates
/// the quoted path's own per-field cost from the escalation `generate_long`
/// measures instead.
#[apply(benchmark!)]
#[metabench::benchmark(GENERATE_QUOTED, GENERATE_SHAPES, "generate_quoted")]
#[bench::rows_1(args = (1), setup = quoted_state, teardown = drop_it)]
#[bench::rows_10(args = (10), setup = quoted_state, teardown = drop_it)]
#[bench::rows_100(args = (100), setup = quoted_state, teardown = drop_it)]
#[bench::rows_1000(args = (1000), setup = quoted_state, teardown = drop_it)]
fn generate_quoted(state: GenerateState) -> CsvIndexReader<Cursor<Vec<u8>>> {
    let (values, out, idx) = state;
    let rows = values.len();
    let reader = coseva::index::generate(
        out,
        idx,
        values,
        IndexOptions::default().format(FormatOptions::CSV.quoting(Quoting::Always)),
        EmitOptions::new()
            .headers(WriteHeaders::None)
            .output_chunk_size(NonZeroUsize::new(fixture::BUFFER).expect("nonzero")),
    )
    .unwrap_or_else(|error| panic!("benchmark input failed: {error}"));
    assert_eq!(reader.len(), rows as u64, "benchmark generated the wrong number of records");
    black_box(reader)
}

/// Prepare `City` inputs and pre-sized document/index sinks for [`generate_raw`].
fn raw_state(rows: usize) -> GenerateState {
    generate_state(rows)
}

/// Generate and index `City` rows under [`Quoting::Raw`].
///
/// `FastValidator::for_format` declines `Quoting::Raw` so generation enters
/// `RecordValidator`, which handles unambiguous raw records via its internal
/// fast scan (when no comment byte is configured) and lazily falls back to a
/// reused `ByteReader` only when a record cannot be settled by that scan. This
/// case keeps `Quoting::Raw` validation visible alongside the standalone fast
/// validator paths.
#[apply(benchmark!)]
#[metabench::benchmark(GENERATE_RAW, GENERATE_SHAPES, "generate_raw")]
#[bench::rows_1(args = (1), setup = raw_state, teardown = drop_it)]
#[bench::rows_10(args = (10), setup = raw_state, teardown = drop_it)]
#[bench::rows_100(args = (100), setup = raw_state, teardown = drop_it)]
#[bench::rows_1000(args = (1000), setup = raw_state, teardown = drop_it)]
fn generate_raw(state: GenerateState) -> CsvIndexReader<Cursor<Vec<u8>>> {
    let (values, out, idx) = state;
    let rows = values.len();
    let reader = coseva::index::generate(
        out,
        idx,
        values,
        IndexOptions::default().format(FormatOptions::CSV.quoting(Quoting::Raw)),
        EmitOptions::new()
            .headers(WriteHeaders::None)
            .output_chunk_size(NonZeroUsize::new(fixture::BUFFER).expect("nonzero")),
    )
    .unwrap_or_else(|error| panic!("benchmark input failed: {error}"));
    assert_eq!(reader.len(), rows as u64, "benchmark generated the wrong number of records");
    black_box(reader)
}

/// A free-text field running a few hundred bytes, beside two short ones —
/// `documents.rs`'s own convention for a "long" field (see its `prose`
/// corpus), reused here for the same reason: a field this size is common
/// enough (a description, a note, a comment column) to deserve its own case
/// rather than being extrapolated from `City`'s much shorter fields.
///
/// `SUMMARY` holds no delimiter, quote or record-ending byte, so under the
/// default [`Quoting::Necessary`] it is written unquoted and this measures
/// `FastValidator::scan_unquoted_field`'s manual-prefix-then-escalate scan
/// (`near3`/`near4` in `src/index/generate.rs`) with the escalation path
/// actually taken, rather than only the short-field case every other row in
/// this suite exercises.
const SUMMARY: &str = "A quick survey of regional infrastructure spending across \
the last four fiscal years shows steady growth in transit and roadway \
maintenance budgets offset in part by declining allocations toward new \
construction projects and a modest increase in administrative overhead \
across most reporting districts and neighboring counties as well";

#[derive(Clone, CsvEncode)]
struct Long {
    name: &'static str,
    id: u32,
    summary: &'static str,
}

type LongState = (Vec<Long>, Cursor<Vec<u8>>, Cursor<Vec<u8>>);

fn long_state(rows: usize) -> LongState {
    let value = Long {
        name: "Boston",
        id: 1,
        summary: SUMMARY,
    };
    let values = vec![value; rows];
    let row_len = SUMMARY.len() + 32;
    let out = Cursor::new(Vec::with_capacity(rows * row_len + 64));
    let idx = Cursor::new(Vec::with_capacity(64 + rows * 16));
    (values, out, idx)
}

#[apply(benchmark!)]
#[metabench::benchmark(GENERATE_LONG, GENERATE_SHAPES, "generate_long")]
#[bench::rows_1(args = (1), setup = long_state, teardown = drop_it)]
#[bench::rows_10(args = (10), setup = long_state, teardown = drop_it)]
#[bench::rows_100(args = (100), setup = long_state, teardown = drop_it)]
#[bench::rows_1000(args = (1000), setup = long_state, teardown = drop_it)]
fn generate_long(state: LongState) -> CsvIndexReader<Cursor<Vec<u8>>> {
    let (values, out, idx) = state;
    let rows = values.len();
    let reader = coseva::index::generate(
        out,
        idx,
        values,
        IndexOptions::default(),
        EmitOptions::new()
            .headers(WriteHeaders::None)
            .output_chunk_size(NonZeroUsize::new(fixture::BUFFER).expect("nonzero")),
    )
    .unwrap_or_else(|error| panic!("benchmark input failed: {error}"));
    assert_eq!(reader.len(), rows as u64, "benchmark generated the wrong number of records");
    black_box(reader)
}

/// Index `input` outside the measured region.
fn built(input: &'static [u8]) -> CsvIndex {
    CsvIndex::build(input, IndexOptions::default()).unwrap_or_else(|error| panic!("benchmark input failed: {error}"))
}

/// An index and a sink pre-sized for its persisted form, so the measured
/// region pays for encoding the index rather than for growing the sink.
fn save_state(input: &'static [u8]) -> (CsvIndex, Vec<u8>) {
    let records = input.len() / fixture::ROW_LEN;
    (built(input), Vec::with_capacity(256 + records * 16))
}

/// Reload what `save_to` wrote, so a case that wrote less cannot look cheap.
fn check_saved(state: (CsvIndex, Vec<u8>)) {
    let (index, stored) = state;
    let loaded = CsvIndex::load_from(Cursor::new(stored)).unwrap_or_else(|error| panic!("benchmark output failed to load: {error}"));
    assert_eq!(loaded, index, "benchmark saved a different index");
}

#[apply(benchmark!)]
#[metabench::benchmark(SAVE_TO, PERSISTING, "save_to")]
#[bench::rows_100(args = (ROWS_100), setup = save_state, teardown = check_saved)]
#[bench::rows_1000(args = (ROWS_1000), setup = save_state, teardown = check_saved)]
fn save_to(state: (CsvIndex, Vec<u8>)) -> (CsvIndex, Vec<u8>) {
    let (index, mut stored) = state;
    index
        .save_to(&mut stored)
        .unwrap_or_else(|error| panic!("benchmark input failed: {error}"));
    black_box((index, stored))
}

/// The persisted form of an index of `input`, written outside the measured
/// region, and the record count loading it must find.
fn load_state(input: &'static [u8]) -> (Cursor<Vec<u8>>, usize) {
    let mut stored = Vec::new();
    built(input)
        .save_to(&mut stored)
        .unwrap_or_else(|error| panic!("benchmark input failed: {error}"));
    (Cursor::new(stored), input.len() / fixture::ROW_LEN)
}

fn check_loaded(state: (CsvIndex, Cursor<Vec<u8>>, usize)) {
    let (index, _, records) = state;
    assert_eq!(index.len(), records, "benchmark loaded the wrong number of records");
}

// The cursor is lent rather than moved into `load_from`, so freeing the stored
// bytes falls in the teardown rather than in the measured region.
#[apply(benchmark!)]
#[metabench::benchmark(LOAD_FROM, PERSISTING, "load_from")]
#[bench::rows_100(args = (ROWS_100), setup = load_state, teardown = check_loaded)]
#[bench::rows_1000(args = (ROWS_1000), setup = load_state, teardown = check_loaded)]
fn load_from(state: (Cursor<Vec<u8>>, usize)) -> (CsvIndex, Cursor<Vec<u8>>, usize) {
    let (mut stored, records) = state;
    let index = CsvIndex::load_from(&mut stored).unwrap_or_else(|error| panic!("benchmark input failed: {error}"));
    black_box((index, stored, records))
}

type SeekState = (CsvIndex, &'static [u8], usize);

fn seek_state(record: usize) -> SeekState {
    let index = CsvIndex::build(ROWS_1000, IndexOptions::default()).unwrap_or_else(|error| panic!("benchmark input failed: {error}"));
    (index, ROWS_1000, record)
}

// The record is read, not merely positioned at, because an index that returned
// a parser pointing anywhere would look identically fast otherwise.
#[apply(benchmark!)]
#[metabench::benchmark(SEEK, SEEKING, "seek")]
#[bench::at_first(args = (0), setup = seek_state, teardown = drop_it)]
#[bench::at_middle(args = (MIDDLE), setup = seek_state, teardown = drop_it)]
#[bench::at_last(args = (LAST), setup = seek_state, teardown = drop_it)]
fn seek(state: SeekState) -> (u64, CsvIndex) {
    let (index, source, record) = state;
    let mut parser = index
        .parser_at(source, record)
        .unwrap_or_else(|error| panic!("benchmark input failed: {error}"));
    let mut line = parser
        .next_line()
        .unwrap_or_else(|error| panic!("benchmark input failed: {error}"))
        .unwrap_or_else(|| panic!("benchmark input failed: record {record} missing"));
    let fields = line.record().unwrap_or_else(|error| panic!("benchmark input failed: {error}"));
    assert_eq!(fields.index(), record as u64, "benchmark seeked to the wrong record");
    (black_box(fields.len() as u64), index)
}

type ReaderState = (CsvIndexReader<Cursor<Vec<u8>>>, usize);

fn reader_state(record: usize) -> ReaderState {
    let reader = coseva::index::create(ROWS_1000, Cursor::new(Vec::new()), IndexOptions::default())
        .unwrap_or_else(|error| panic!("benchmark input failed: {error}"));
    (reader, record)
}

#[apply(benchmark!)]
#[metabench::benchmark(READER_SEEK, SEEKING, "reader_seek")]
#[bench::at_first(args = (0), setup = reader_state, teardown = drop_it)]
#[bench::at_middle(args = (MIDDLE), setup = reader_state, teardown = drop_it)]
#[bench::at_last(args = (LAST), setup = reader_state, teardown = drop_it)]
fn reader_seek(state: ReaderState) -> (u64, CsvIndexReader<Cursor<Vec<u8>>>) {
    let (mut reader, record) = state;
    let mut parser = reader
        .parser_at_reader(Cursor::new(ROWS_1000), record)
        .unwrap_or_else(|error| panic!("benchmark input failed: {error}"));
    let mut line = parser
        .next_line()
        .unwrap_or_else(|error| panic!("benchmark input failed: {error}"))
        .unwrap_or_else(|| panic!("benchmark input failed: record {record} missing"));
    let fields = line.record().unwrap_or_else(|error| panic!("benchmark input failed: {error}"));
    assert_eq!(fields.index(), record as u64, "benchmark seeked to the wrong record");
    (black_box(fields.len() as u64), reader)
}

fn count_fields(parser: &mut IoReader<Cursor<&'static [u8]>>, record: usize) -> usize {
    let mut line = parser
        .next_line()
        .unwrap_or_else(|error| panic!("benchmark input failed: {error}"))
        .unwrap_or_else(|| panic!("benchmark input failed: record {record} missing"));
    let fields = line.record().unwrap_or_else(|error| panic!("benchmark input failed: {error}"));
    assert_eq!(fields.index(), record as u64);
    fields.len()
}

#[apply(benchmark!)]
#[metabench::benchmark(READER_SEEK_NEARBY, SEEKING, "reader_seek_nearby")]
#[bench::uncached(args = (false), setup = reader_state_nearby, teardown = drop_it)]
#[bench::cached(args = (true), setup = reader_state_nearby, teardown = drop_it)]
fn reader_seek_nearby((mut reader, cached): (CsvIndexReader<Cursor<Vec<u8>>>, bool)) -> usize {
    let records = core::iter::repeat_n([259, 260, 301, 257, 302, 260, 277, 300], 16).flatten();
    if cached {
        let mut bound = reader
            .bind_reader(Cursor::new(ROWS_1000))
            .unwrap_or_else(|error| panic!("benchmark input failed: {error}"));
        records
            .map(|record| {
                let parser = bound
                    .parser_at(record)
                    .unwrap_or_else(|error| panic!("benchmark input failed: {error}"));
                count_fields(parser, record)
            })
            .sum()
    } else {
        records
            .map(|record| {
                let mut parser = reader
                    .parser_at_reader(Cursor::new(ROWS_1000), record)
                    .unwrap_or_else(|error| panic!("benchmark input failed: {error}"));
                count_fields(&mut parser, record)
            })
            .sum()
    }
}

fn reader_state_nearby(cached: bool) -> (CsvIndexReader<Cursor<Vec<u8>>>, bool) {
    (reader_state(0).0, cached)
}

// `seek` sweeps position at one fixed corpus size to show a seek does not
// depend on where the record is. `bound_seek` and `seek_by_size` instead
// sweep corpus size at one fixed position (the last record), because the
// property they are measuring — whether a seek's cost depends on how large
// the source is — is invisible to a sweep across positions in a single,
// already-built corpus.
type OneShotSeekBySizeState = (CsvIndex, &'static [u8], usize);

fn one_shot_seek_by_size_state(input: &'static [u8]) -> OneShotSeekBySizeState {
    let index = CsvIndex::build(input, IndexOptions::default()).unwrap_or_else(|error| panic!("benchmark input failed: {error}"));
    let last = input.len() / fixture::ROW_LEN - 1;
    (index, input, last)
}

// The one-shot baseline for `bound_seek`, over the same corpus sizes.
// `parser_at` calls `validate_source`, which hashes the entire source on
// every call, so this is expected to grow with corpus size where a seek
// through an already-bound source does not.
#[apply(benchmark!)]
#[metabench::benchmark(SEEK_BY_SIZE, BOUND_SEEKING, "seek_by_size")]
#[bench::rows_1(args = (ROWS_1), setup = one_shot_seek_by_size_state, teardown = drop_it)]
#[bench::rows_10(args = (ROWS_10), setup = one_shot_seek_by_size_state, teardown = drop_it)]
#[bench::rows_100(args = (ROWS_100), setup = one_shot_seek_by_size_state, teardown = drop_it)]
#[bench::rows_1000(args = (ROWS_1000), setup = one_shot_seek_by_size_state, teardown = drop_it)]
fn seek_by_size(state: OneShotSeekBySizeState) -> (u64, CsvIndex) {
    let (index, source, record) = state;
    let mut parser = index
        .parser_at(source, record)
        .unwrap_or_else(|error| panic!("benchmark input failed: {error}"));
    let mut line = parser
        .next_line()
        .unwrap_or_else(|error| panic!("benchmark input failed: {error}"))
        .unwrap_or_else(|| panic!("benchmark input failed: record {record} missing"));
    let fields = line.record().unwrap_or_else(|error| panic!("benchmark input failed: {error}"));
    assert_eq!(fields.index(), record as u64, "benchmark seeked to the wrong record");
    (black_box(fields.len() as u64), index)
}

type BoundSeekState = (BoundSource<'static, 'static>, usize);

/// Bind a leaked, `'static` index to `input`, so the measured region in
/// [`bound_seek`] pays only for [`BoundSource::parser_at`] — never for
/// [`CsvIndex::build`] or the one hash [`CsvIndex::bind`] performs.
///
/// The index is leaked deliberately: a `BoundSource` borrows the index it is
/// bound to, and this benchmark's only use for that index is being seeked
/// through, never freed. Each corpus's index is built and leaked once, then
/// reused, because the Criterion mirror runs setup on every iteration.
fn bound_seek_state(input: &'static [u8]) -> BoundSeekState {
    static INDEXES: Mutex<Vec<(usize, &'static CsvIndex)>> = Mutex::new(Vec::new());

    let key = input.as_ptr().addr();
    let cached = INDEXES
        .lock()
        .expect("benchmark index cache mutex should never be poisoned")
        .iter()
        .find(|&&(entry_key, _)| entry_key == key)
        .map(|&(_, index)| index);

    // Build outside the mutex so a fallible build panic cannot poison the cache.
    let index = if let Some(index) = cached {
        index
    } else {
        let candidate = CsvIndex::build(input, IndexOptions::default()).unwrap_or_else(|error| panic!("benchmark input failed: {error}"));
        let mut indexes = INDEXES.lock().expect("benchmark index cache mutex should never be poisoned");
        if let Some(&(_, existing)) = indexes.iter().find(|&&(entry_key, _)| entry_key == key) {
            existing
        } else {
            let leaked: &'static CsvIndex = Box::leak(Box::new(candidate));
            indexes.push((key, leaked));
            leaked
        }
    };
    let last = input.len() / fixture::ROW_LEN - 1;
    let bound = index.bind(input).unwrap_or_else(|error| panic!("benchmark input failed: {error}"));
    (bound, last)
}

// `CsvIndex::bind` is called once in setup, outside the measured region, so
// what is measured here is exactly what repeating `BoundSource::parser_at`
// costs: a location lookup and a parser construction, never another pass over
// the source. Swept across the same corpus sizes as `seek_by_size` for a
// direct, apples-to-apples contrast between the two.
#[apply(benchmark!)]
#[metabench::benchmark(BOUND_SEEK, BOUND_SEEKING, "bound_seek")]
#[bench::rows_1(args = (ROWS_1), setup = bound_seek_state, teardown = drop_it)]
#[bench::rows_10(args = (ROWS_10), setup = bound_seek_state, teardown = drop_it)]
#[bench::rows_100(args = (ROWS_100), setup = bound_seek_state, teardown = drop_it)]
#[bench::rows_1000(args = (ROWS_1000), setup = bound_seek_state, teardown = drop_it)]
fn bound_seek(state: BoundSeekState) -> (u64, BoundSource<'static, 'static>) {
    let (bound, record) = state;
    let mut parser = bound
        .parser_at(record)
        .unwrap_or_else(|error| panic!("benchmark input failed: {error}"));
    let mut line = parser
        .next_line()
        .unwrap_or_else(|error| panic!("benchmark input failed: {error}"))
        .unwrap_or_else(|| panic!("benchmark input failed: record {record} missing"));
    let fields = line.record().unwrap_or_else(|error| panic!("benchmark input failed: {error}"));
    assert_eq!(fields.index(), record as u64, "benchmark seeked to the wrong record");
    (black_box(fields.len() as u64), bound)
}

struct PathState {
    directory: tempfile::TempDir,
    source_path: PathBuf,
    index_path: PathBuf,
    index: CsvIndex,
}

fn path_write_state(_: ()) -> PathState {
    let directory = tempfile::tempdir().expect("benchmark temporary directory");
    let source_path = directory.path().join("source.csv");
    let index_path = directory.path().join("source.idx");
    std::fs::write(&source_path, ROWS_1000).expect("benchmark source is writable");
    let index = CsvIndex::build(ROWS_1000, IndexOptions::default()).expect("valid benchmark source");
    assert!(!index_path.exists(), "write benchmarks must start without an existing index file");
    PathState {
        directory,
        source_path,
        index_path,
        index,
    }
}

fn path_read_state(_: ()) -> PathState {
    let state = path_write_state(());
    state.index.save(&state.index_path).expect("benchmark index is writable");
    state
}

fn check_path<T>((value, state): (T, PathState)) {
    let loaded = CsvIndex::load(&state.index_path).expect("benchmark index reloads");
    black_box(check(&loaded, ROWS_1000));
    loaded.validate_source(ROWS_1000).expect("benchmark index matches its source");
    drop(value);
    drop(state.directory);
}

fn check_path_index((index, state): (CsvIndex, PathState)) {
    black_box(check(&index, ROWS_1000));
    check_path((index, state));
}

fn check_path_reader((mut index, state): (CsvIndexReader<File>, PathState)) {
    assert_eq!(index.len(), 1000);
    assert_eq!(index.source_len(), ROWS_1000.len() as u64);
    assert_eq!(index.record_offset(0).expect("first offset"), Some(0));
    assert_eq!(
        index.record_offset(999).expect("last offset"),
        Some((999 * fixture::ROW_LEN) as u64)
    );
    assert_eq!(index.record_line(999).expect("last line"), Some(1000));
    assert_eq!(index.record_offset(1000).expect("end of index"), None);
    check_path((index, state));
}

#[apply(benchmark!)]
#[metabench::benchmark(PATH_BUILD, PATHS, "build_path")]
#[bench::rows_1000(args = (()), setup = path_write_state, teardown = check_path_index)]
fn path_build(state: PathState) -> (CsvIndex, PathState) {
    let index = CsvIndex::build_path(&state.source_path, &state.index_path, IndexOptions::default()).expect("valid benchmark paths");
    (black_box(index), state)
}

#[apply(benchmark!)]
#[metabench::benchmark(PATH_CREATE, PATHS, "create_path")]
#[bench::rows_1000(args = (()), setup = path_write_state, teardown = check_path_reader)]
fn path_create(state: PathState) -> (CsvIndexReader<File>, PathState) {
    let index = coseva::index::create_path(&state.source_path, &state.index_path, IndexOptions::default()).expect("valid benchmark paths");
    (black_box(index), state)
}

#[apply(benchmark!)]
#[metabench::benchmark(PATH_SAVE, PATHS, "save")]
#[bench::rows_1000(args = (()), setup = path_write_state, teardown = check_path)]
fn path_save(state: PathState) -> ((), PathState) {
    state.index.save(&state.index_path).expect("benchmark index is writable");
    ((), black_box(state))
}

#[apply(benchmark!)]
#[metabench::benchmark(PATH_LOAD, PATHS, "load")]
#[bench::rows_1000(args = (()), setup = path_read_state, teardown = check_path_index)]
fn path_load(state: PathState) -> (CsvIndex, PathState) {
    let index = CsvIndex::load(&state.index_path).expect("valid benchmark index");
    (black_box(index), state)
}

#[apply(benchmark!)]
#[metabench::benchmark(PATH_OPEN, PATHS, "reader_open")]
#[bench::rows_1000(args = (()), setup = path_read_state, teardown = check_path_reader)]
fn path_open(state: PathState) -> (CsvIndexReader<File>, PathState) {
    let index = CsvIndexReader::open(&state.index_path).expect("valid benchmark index");
    (black_box(index), state)
}

// On-demand 4,096/16,384-block plain/multiline builds and repeated seeks.
// From the workspace root: `export CARGO_TARGET_DIR="$PWD/target"`.
// `cargo bench -p coseva --features index,derive --bench coseva_index -- --criterion --criterion-arg index_scaling`
// `cargo bench -p coseva --features index,derive --bench coseva_index -- --allocations`
include!("index_scaling.rs");

suite!(
    BUILD,
    BUILD_LARGE,
    BUILD_PARALLEL,
    CREATE,
    CREATE_SPILL,
    GENERATE,
    GENERATE_NARROW,
    GENERATE_WIDE,
    GENERATE_QUOTED,
    GENERATE_RAW,
    GENERATE_LONG,
    SAVE_TO,
    LOAD_FROM,
    SEEK,
    READER_SEEK,
    READER_SEEK_NEARBY,
    SEEK_BY_SIZE,
    BOUND_SEEK,
    PATH_BUILD,
    PATH_CREATE,
    PATH_SAVE,
    PATH_LOAD,
    PATH_OPEN,
    SCALING_BUILD,
    SCALING_REBUILD,
    SCALING_BOUND,
    SCALING_READER_BOUND,
    SCALING_READER,
);
