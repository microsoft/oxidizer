// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! The serial phases of the parallel parser and the parallel index build,
//! each counted alone.
//!
//! Whole-build instruction counts depend on which work stays on the calling
//! thread. These cases isolate each phase that does not divide among workers:
//!
//! - `boundaries`: the boundary scan every parallel path runs, every segment
//!   summarized on the calling thread and each boundary published as it is
//!   found, asked for a fixed 256 chunks (16 threads' worth) so the count does
//!   not depend on the host's CPU count.
//! - `index_hash`: the source digest, which the calling thread of a parallel
//!   index build computes while the workers index.
//! - `index_stitch`: the assembly of the workers' pieces into the finished
//!   positions, after every worker has joined. Its input comes from a single
//!   worker indexing every chunk in turn on the calling thread, so it does not
//!   depend on scheduling either.
//!
//! Each input is 8 MiB, the smallest document `CsvIndex::build` hands to the
//! parallel builder. `plain` has no quotes at all; `quoted` quotes about half
//! its fields, with delimiters, doubled quotes and line feeds inside them.
//!
//! Instruction counts show which phase is dear and how a change moves it, not
//! how much of it overlaps with the workers; that needs a wall clock.
//!
//! Clean AVX2 comparison, Callgrind instruction counts:
//!
//! | Boundaries | Before | After | Reduction |
//! |------------|-------:|------:|----------:|
//! | Plain | 6,471,906 | 3,701,519 | 42.8% |
//! | Quoted | 6,082,570 | 5,800,330 | 4.6% |
//!
//! The boundary scan is the one phase every parallel path adds. It cuts the
//! input into one segment per chunk and summarizes each as though it began
//! outside quotes, so a thread of its own and any worker waiting for a chunk
//! summarize segments side by side, and folding the summaries in order
//! publishes the boundaries. A worker waits only until the boundary ending its
//! chunk is folded. It classifies 64 bytes at a time and counts a block's lines
//! and records with a population count. Current scans cost 0.44 instructions
//! per byte for plain input and 0.69 for quoted input.
//!
//! Contended state and split slots occupy separate cache lines. Publication
//! skips the mutex when no worker waits. Workers claim chunks dynamically,
//! with bounded queues that retain output order and recycle record buffers.
//! The pipeline keeps four spare batches. One spare saves allocations but
//! slows the pipeline, so that smaller budget is not retained.
//!
//! Owned records retain useful size hints across eightfold size variations.
//! Larger outliers reset the hint instead of amplifying every later record.
//! A factor of two adds allocations for ordinary quoted rows and is rejected.
//!
//! The allocation comparison uses the same plain, quoted, and skewed inputs:
//!
//! | Case | Allocations before / after | Bytes before / after |
//! |------|----------------------------:|---------------------:|
//! | Plain, 4 workers | 178,519 / 161,735 | 15,668,185 / 14,466,115 |
//! | Quoted, 4 workers | 149,384 / 145,189 | 16,866,864 / 16,605,165 |
//! | Skewed, 1 worker | 8,196 / 13,290 | 2,215,444,992 / 2,143,915 |
//! | Skewed, 2 workers | 92,871 / 109,907 | 9,475,156,714 / 9,910,460 |
//! | Skewed, 4 workers | 173,738 / 185,287 | 7,270,075,941 / 16,657,441 |
//!
//! Allocation counts vary with scheduling and do not fall in every case.
//! Bounded hints trade extra small allocations for much lower allocated bytes.
//! Skewed-input Criterion means fall from 227/261/186 ms to 55/63/51 ms
//! at one/two/four workers in the initial comparison.
//!
//! A consecutive rerun pins both binaries to eight physical cores.
//! Plain-input means are 40.57/49.87/52.28 ms before and 38.18/47.65/56.01 ms
//! after, at one/two/four workers.
//! Quoted-input means are 33.35/48.67/47.91 ms before and 35.62/45.69/47.12 ms
//! after. Every pair has overlapping 95% confidence intervals on this shared
//! host. These timings do not establish a uniform throughput or scaling gain.
//!
//! The on-demand `parallel_scaling` group below measures the four public entry
//! points, not internal phases, at 1/2/4/8/16 requested threads. Each family
//! (`metrics`, `prose`, `wide`) has uniform and skewed 8/32/64 MiB inputs.
//! Skewed inputs replace every 1024th row with a 512 KiB quoted multiline
//! field. The byte target is rounded up to a complete row. One thread is the
//! public API's serial fallback; more threads force its parallel path.
//!
//! ```text
//! export CARGO_TARGET_DIR="$PWD/target"
//! CARGO_BUILD_JOBS=2 cargo bench -p coseva --features benchmarking,parallel,index --bench parallel_phases -- --criterion --criterion-arg parallel_scaling
//! CARGO_BUILD_JOBS=2 cargo bench -p coseva --features benchmarking,parallel,index --bench parallel_phases -- --allocations
//! ```
//! Run these commands from the workspace root.
//!
//! Every entry point computes the same order-independent checksum of every
//! field, checked against the generator's independent expected value. The
//! `for_each_record` consumer uses cache-line-separated atomic sums, one shard
//! per 4096 records modulo 128; this synchronization is included in its cost.
//! `byte_records` includes collecting and checksumming, but not destroying,
//! the owned output. Setup and output/source destruction are untimed.
//! Metabench 0.3 has no allocation-case filter; that command measures the
//! complete suite, including its original phase cases.

use std::hint::black_box;

use coseva::benchmark::{IndexStitch, index_build, index_hash, index_stitch, index_stitch_input, parallel_boundaries};
use coseva::config::{Headers, ParseOptions};
use coseva::format::Csv;
use coseva::parallel::ParallelParser;
use macro_rules_attribute::apply;

#[macro_use]
mod support;

const PHASES: &str = "parallel_phases";

const DOCUMENT_BYTES: usize = 8 << 20;

/// 16 chunks for each of 16 threads, as both parallel paths ask for.
const CHUNKS: usize = 256;

const PLAIN: bool = false;
const QUOTED: bool = true;

/// An 8 MiB document of short numeric records, quoting none of them unless
/// `quoted`, in which case every other record quotes two of its fields and
/// fills them with the bytes a boundary scan must step over.
fn document(quoted: bool) -> Vec<u8> {
    let mut document = Vec::with_capacity(DOCUMENT_BYTES + 128);
    let mut index = 0_u64;
    while document.len() < DOCUMENT_BYTES {
        let row = if quoted && index % 2 == 1 {
            format!("{index},\"name, {}\",\"line one\nline \"\"two\"\"\",{}\n", index * 3, index % 1013)
        } else {
            format!("{index},{},{},{}\n", index * 3, index % 97, index % 1013)
        };
        document.extend_from_slice(row.as_bytes());
        index += 1;
    }
    document
}

fn stitch_input(quoted: bool) -> IndexStitch {
    index_stitch_input(&document(quoted), CHUNKS).expect("a well-formed benchmark document")
}

fn drop_it<T>(value: T) {
    drop(value);
}

#[apply(benchmark_per_iteration!)]
#[metabench::benchmark(BOUNDARIES, PHASES, "boundaries")]
#[bench::plain(args = (PLAIN), setup = document, teardown = drop_it)]
#[bench::quoted(args = (QUOTED), setup = document, teardown = drop_it)]
fn boundaries(input: Vec<u8>) -> ((usize, u64), Vec<u8>) {
    let found = parallel_boundaries(black_box(&input), CHUNKS);
    black_box((found, input))
}

#[apply(benchmark_per_iteration!)]
#[metabench::benchmark(INDEX_HASH, PHASES, "index_hash")]
#[bench::plain(args = (PLAIN), setup = document, teardown = drop_it)]
#[bench::quoted(args = (QUOTED), setup = document, teardown = drop_it)]
fn hash(input: Vec<u8>) -> ([u8; 16], Vec<u8>) {
    let digest = index_hash(black_box(&input));
    black_box((digest, input))
}

#[apply(benchmark_per_iteration!)]
#[metabench::benchmark(INDEX_STITCH, PHASES, "index_stitch")]
#[bench::plain(args = (PLAIN), setup = stitch_input, teardown = drop_it)]
#[bench::quoted(args = (QUOTED), setup = stitch_input, teardown = drop_it)]
fn stitch(input: IndexStitch) -> (usize, IndexStitch) {
    let bytes = index_stitch(black_box(&input));
    black_box((bytes, input))
}

fn parse_state(threads: usize, quoted: bool) -> (ParallelParser<Csv>, Vec<u8>) {
    let input = document(quoted);
    (
        ParallelParser::builder(ParseOptions::new().headers(Headers::None))
            .threads(threads)
            .parallel_threshold(0)
            .build()
            .expect("valid parallel configuration"),
        input,
    )
}

fn skewed_state(threads: usize) -> (ParallelParser<Csv>, Vec<u8>) {
    let (parser, plain) = parse_state(threads, PLAIN);
    let mut input = Vec::with_capacity(plain.len() + (528 << 10) + 3);
    input.push(b'"');
    input.extend(std::iter::repeat_n(b'x', 528 << 10));
    input.extend_from_slice(b"\"\n");
    input.extend_from_slice(&plain);
    (parser, input)
}

#[apply(benchmark_per_iteration!)]
#[metabench::benchmark(ORDERED_COUNT, PHASES, "ordered_count")]
#[bench::plain_1(args = (1, PLAIN), setup = parse_state, teardown = drop_it)]
#[bench::plain_2(args = (2, PLAIN), setup = parse_state, teardown = drop_it)]
#[bench::plain_4(args = (4, PLAIN), setup = parse_state, teardown = drop_it)]
#[bench::quoted_1(args = (1, QUOTED), setup = parse_state, teardown = drop_it)]
#[bench::quoted_2(args = (2, QUOTED), setup = parse_state, teardown = drop_it)]
#[bench::quoted_4(args = (4, QUOTED), setup = parse_state, teardown = drop_it)]
#[bench::skewed_1(args = (1), setup = skewed_state, teardown = drop_it)]
#[bench::skewed_2(args = (2), setup = skewed_state, teardown = drop_it)]
#[bench::skewed_4(args = (4), setup = skewed_state, teardown = drop_it)]
fn ordered_count(state: (ParallelParser<Csv>, Vec<u8>)) -> (usize, ParallelParser<Csv>, Vec<u8>) {
    let (parser, input) = state;
    let mut count = 0;
    parser
        .for_each_batch(&input, |batch| {
            count += batch.len();
            Ok::<_, coseva::Error>(())
        })
        .expect("valid input");
    assert!(count > 100_000);
    black_box((count, parser, input))
}

#[apply(benchmark_per_iteration!)]
#[metabench::benchmark(ORDERED_COLLECT, PHASES, "ordered_collect")]
#[bench::plain_1(args = (1, PLAIN), setup = parse_state, teardown = drop_it)]
#[bench::plain_2(args = (2, PLAIN), setup = parse_state, teardown = drop_it)]
#[bench::plain_4(args = (4, PLAIN), setup = parse_state, teardown = drop_it)]
#[bench::quoted_1(args = (1, QUOTED), setup = parse_state, teardown = drop_it)]
#[bench::quoted_2(args = (2, QUOTED), setup = parse_state, teardown = drop_it)]
#[bench::quoted_4(args = (4, QUOTED), setup = parse_state, teardown = drop_it)]
fn ordered_collect(state: (ParallelParser<Csv>, Vec<u8>)) -> (Vec<coseva::ByteRecord>, ParallelParser<Csv>, Vec<u8>) {
    let (parser, input) = state;
    let records = parser.byte_records(&input).expect("valid input");
    assert!(records.len() > 100_000);
    black_box((records, parser, input))
}

fn index_state(threads: usize, quoted: bool) -> (Vec<u8>, usize) {
    (document(quoted), threads)
}

#[apply(benchmark_per_iteration!)]
#[metabench::benchmark(INDEX_BUILD, PHASES, "index_build")]
#[bench::plain_1(args = (1, PLAIN), setup = index_state, teardown = drop_it)]
#[bench::plain_2(args = (2, PLAIN), setup = index_state, teardown = drop_it)]
#[bench::plain_4(args = (4, PLAIN), setup = index_state, teardown = drop_it)]
#[bench::quoted_1(args = (1, QUOTED), setup = index_state, teardown = drop_it)]
#[bench::quoted_2(args = (2, QUOTED), setup = index_state, teardown = drop_it)]
#[bench::quoted_4(args = (4, QUOTED), setup = index_state, teardown = drop_it)]
fn parallel_index(state: (Vec<u8>, usize)) -> (usize, Vec<u8>) {
    let (input, threads) = state;
    let records = index_build(black_box(&input), threads).expect("valid input");
    assert!(records > 100_000);
    black_box((records, input))
}

mod scaling {
    use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};

    use super::*;

    pub(super) const GROUP: &str = "parallel_scaling";

    #[derive(Clone, Copy)]
    pub(super) enum Family {
        Metrics,
        Prose,
        Wide,
    }

    #[derive(Clone, Copy)]
    pub(super) enum Entry {
        Fold,
        Record,
        Batch,
        Collect,
    }

    pub(super) struct State {
        parser: ParallelParser<Csv>,
        input: Vec<u8>,
        expected: u64,
        rows: usize,
    }

    fn field_sum(index: usize, field: &[u8]) -> u64 {
        (index as u64 + 1)
            * (field.len() as u64
                + u64::from(field.first().copied().unwrap_or_default())
                + u64::from(field.last().copied().unwrap_or_default()))
    }

    fn row_sum<'a>(fields: impl Iterator<Item = &'a [u8]>) -> u64 {
        fields.enumerate().map(|(i, field)| field_sum(i, field)).sum()
    }

    pub(super) fn state(threads: usize, bytes: usize, family: Family, skewed: bool) -> State {
        let fields: Vec<&[u8]> = match family {
            Family::Metrics => vec![b"1735776000", b"42", b"17.25", b"sensor-east", b"true", b"200"],
            Family::Prose => vec![
                b"1735776000",
                b"The station reports steady rain, with \"gusts\" overnight.\nNo damage reported.",
                b"operator-east",
            ],
            Family::Wide => (0..128).map(|_| b"1735776000".as_slice()).collect(),
        };
        // Encode independently of coseva so boundary and quoting errors cannot
        // give both the benchmark and its oracle the same wrong answer.
        let encode = |fields: &[&[u8]]| {
            let mut row = Vec::new();
            for (i, field) in fields.iter().enumerate() {
                if i != 0 {
                    row.push(b',');
                }
                if field.iter().any(|b| matches!(b, b',' | b'"' | b'\n')) {
                    row.push(b'"');
                    for &byte in *field {
                        row.push(byte);
                        if byte == b'"' {
                            row.push(byte);
                        }
                    }
                    row.push(b'"');
                } else {
                    row.extend_from_slice(field);
                }
            }
            row.push(b'\n');
            row
        };
        let plain = encode(&fields);
        let plain_sum = row_sum(fields.iter().copied());
        let mut outlier = vec![b'x'; 512 << 10];
        outlier[1024] = b'\n';
        outlier[2048] = b'"';
        let mut skew_fields = fields.clone();
        skew_fields[1] = &outlier;
        let skew = encode(&skew_fields);
        let skew_sum = row_sum(skew_fields.iter().copied());
        let mut input = Vec::with_capacity(bytes + skew.len());
        let mut expected = 0;
        let mut rows = 0;
        while input.len() < bytes {
            let is_skewed = skewed && rows % 1024 == 1023;
            input.extend_from_slice(if is_skewed { &skew } else { &plain });
            expected += if is_skewed { skew_sum } else { plain_sum };
            rows += 1;
        }
        State {
            parser: ParallelParser::builder(ParseOptions::new().headers(Headers::None))
                .threads(threads)
                .parallel_threshold(0)
                .build()
                .expect("valid configuration"),
            input,
            expected,
            rows,
        }
    }

    #[repr(align(64))]
    struct Shard(AtomicU64, AtomicUsize);

    pub(super) struct Output {
        state: State,
        sum: u64,
        rows: usize,
        records: Vec<coseva::ByteRecord>,
        folds: Vec<(u64, usize)>,
        shards: Vec<Shard>,
    }

    pub(super) fn run(state: State, entry: Entry) -> Output {
        let mut output = Output {
            state,
            sum: 0,
            rows: 0,
            records: Vec::new(),
            folds: Vec::new(),
            shards: Vec::new(),
        };
        match entry {
            Entry::Fold => {
                output.folds = output
                    .state
                    .parser
                    .fold(
                        &output.state.input,
                        || (0, 0),
                        |sum, record| {
                            sum.0 += row_sum(record.iter());
                            sum.1 += 1;
                            Ok::<_, coseva::Error>(())
                        },
                    )
                    .expect("valid input");
                for &(sum, rows) in &output.folds {
                    output.sum += sum;
                    output.rows += rows;
                }
            }
            Entry::Record => {
                output.shards = (0..128).map(|_| Shard(AtomicU64::new(0), AtomicUsize::new(0))).collect();
                output
                    .state
                    .parser
                    .for_each_record(&output.state.input, |record| {
                        let shard = &output.shards[usize::try_from((record.index() / 4096) % 128).expect("bounded shard index")];
                        shard.0.fetch_add(row_sum(record.iter()), Ordering::Relaxed);
                        shard.1.fetch_add(1, Ordering::Relaxed);
                        Ok::<_, coseva::Error>(())
                    })
                    .expect("valid input");
                for shard in &output.shards {
                    output.sum += shard.0.load(Ordering::Relaxed);
                    output.rows += shard.1.load(Ordering::Relaxed);
                }
            }
            Entry::Batch => {
                output
                    .state
                    .parser
                    .for_each_batch(&output.state.input, |batch| {
                        for record in batch.iter() {
                            output.sum += row_sum(record.iter());
                            output.rows += 1;
                        }
                        Ok::<_, coseva::Error>(())
                    })
                    .expect("valid input");
            }
            Entry::Collect => {
                output.records = output.state.parser.byte_records(&output.state.input).expect("valid input");
                output.rows = output.records.len();
                output.sum = output.records.iter().map(|record| row_sum(record.iter())).sum();
            }
        }
        black_box(output)
    }

    pub(super) fn check(output: Output) {
        assert_eq!(output.sum, output.state.expected, "field checksum");
        assert_eq!(output.rows, output.state.rows, "record count");
        drop(output);
    }
}

macro_rules! scaling_entry {
    ($identity:ident, $name:literal, $function:ident, $entry:ident, $family:ident, $skewed:literal) => {
        #[apply(benchmark_per_iteration!)]
        #[metabench::benchmark($identity, PARALLEL_SCALING, $name)]
        #[bench::mib8_t1(args = (1, 8 << 20, scaling::Family::$family, $skewed), setup = self::scaling::state, teardown = self::scaling::check)]
        #[bench::mib8_t2(args = (2, 8 << 20, scaling::Family::$family, $skewed), setup = self::scaling::state, teardown = self::scaling::check)]
        #[bench::mib8_t4(args = (4, 8 << 20, scaling::Family::$family, $skewed), setup = self::scaling::state, teardown = self::scaling::check)]
        #[bench::mib8_t8(args = (8, 8 << 20, scaling::Family::$family, $skewed), setup = self::scaling::state, teardown = self::scaling::check)]
        #[bench::mib8_t16(args = (16, 8 << 20, scaling::Family::$family, $skewed), setup = self::scaling::state, teardown = self::scaling::check)]
        #[bench::mib32_t1(args = (1, 32 << 20, scaling::Family::$family, $skewed), setup = self::scaling::state, teardown = self::scaling::check)]
        #[bench::mib32_t2(args = (2, 32 << 20, scaling::Family::$family, $skewed), setup = self::scaling::state, teardown = self::scaling::check)]
        #[bench::mib32_t4(args = (4, 32 << 20, scaling::Family::$family, $skewed), setup = self::scaling::state, teardown = self::scaling::check)]
        #[bench::mib32_t8(args = (8, 32 << 20, scaling::Family::$family, $skewed), setup = self::scaling::state, teardown = self::scaling::check)]
        #[bench::mib32_t16(args = (16, 32 << 20, scaling::Family::$family, $skewed), setup = self::scaling::state, teardown = self::scaling::check)]
        #[bench::mib64_t1(args = (1, 64 << 20, scaling::Family::$family, $skewed), setup = self::scaling::state, teardown = self::scaling::check)]
        #[bench::mib64_t2(args = (2, 64 << 20, scaling::Family::$family, $skewed), setup = self::scaling::state, teardown = self::scaling::check)]
        #[bench::mib64_t4(args = (4, 64 << 20, scaling::Family::$family, $skewed), setup = self::scaling::state, teardown = self::scaling::check)]
        #[bench::mib64_t8(args = (8, 64 << 20, scaling::Family::$family, $skewed), setup = self::scaling::state, teardown = self::scaling::check)]
        #[bench::mib64_t16(args = (16, 64 << 20, scaling::Family::$family, $skewed), setup = self::scaling::state, teardown = self::scaling::check)]
        fn $function(state: scaling::State) -> scaling::Output {
            scaling::run(state, scaling::Entry::$entry)
        }
    };
}

const PARALLEL_SCALING: &str = scaling::GROUP;

scaling_entry!(FOLD_METRICS, "fold_metrics_uniform", fold_metrics, Fold, Metrics, false);
scaling_entry!(FOLD_METRICS_SKEW, "fold_metrics_skewed", fold_metrics_skew, Fold, Metrics, true);
scaling_entry!(FOLD_PROSE, "fold_prose_uniform", fold_prose, Fold, Prose, false);
scaling_entry!(FOLD_PROSE_SKEW, "fold_prose_skewed", fold_prose_skew, Fold, Prose, true);
scaling_entry!(FOLD_WIDE, "fold_wide_uniform", fold_wide, Fold, Wide, false);
scaling_entry!(FOLD_WIDE_SKEW, "fold_wide_skewed", fold_wide_skew, Fold, Wide, true);
scaling_entry!(
    RECORD_METRICS,
    "for_each_record_metrics_uniform",
    record_metrics,
    Record,
    Metrics,
    false
);
scaling_entry!(
    RECORD_METRICS_SKEW,
    "for_each_record_metrics_skewed",
    record_metrics_skew,
    Record,
    Metrics,
    true
);
scaling_entry!(RECORD_PROSE, "for_each_record_prose_uniform", record_prose, Record, Prose, false);
scaling_entry!(
    RECORD_PROSE_SKEW,
    "for_each_record_prose_skewed",
    record_prose_skew,
    Record,
    Prose,
    true
);
scaling_entry!(RECORD_WIDE, "for_each_record_wide_uniform", record_wide, Record, Wide, false);
scaling_entry!(
    RECORD_WIDE_SKEW,
    "for_each_record_wide_skewed",
    record_wide_skew,
    Record,
    Wide,
    true
);
scaling_entry!(
    BATCH_METRICS,
    "for_each_batch_metrics_uniform",
    batch_metrics,
    Batch,
    Metrics,
    false
);
scaling_entry!(
    BATCH_METRICS_SKEW,
    "for_each_batch_metrics_skewed",
    batch_metrics_skew,
    Batch,
    Metrics,
    true
);
scaling_entry!(BATCH_PROSE, "for_each_batch_prose_uniform", batch_prose, Batch, Prose, false);
scaling_entry!(
    BATCH_PROSE_SKEW,
    "for_each_batch_prose_skewed",
    batch_prose_skew,
    Batch,
    Prose,
    true
);
scaling_entry!(BATCH_WIDE, "for_each_batch_wide_uniform", batch_wide, Batch, Wide, false);
scaling_entry!(BATCH_WIDE_SKEW, "for_each_batch_wide_skewed", batch_wide_skew, Batch, Wide, true);
scaling_entry!(
    COLLECT_METRICS,
    "byte_records_metrics_uniform",
    collect_metrics,
    Collect,
    Metrics,
    false
);
scaling_entry!(
    COLLECT_METRICS_SKEW,
    "byte_records_metrics_skewed",
    collect_metrics_skew,
    Collect,
    Metrics,
    true
);
scaling_entry!(COLLECT_PROSE, "byte_records_prose_uniform", collect_prose, Collect, Prose, false);
scaling_entry!(
    COLLECT_PROSE_SKEW,
    "byte_records_prose_skewed",
    collect_prose_skew,
    Collect,
    Prose,
    true
);
scaling_entry!(COLLECT_WIDE, "byte_records_wide_uniform", collect_wide, Collect, Wide, false);
scaling_entry!(
    COLLECT_WIDE_SKEW,
    "byte_records_wide_skewed",
    collect_wide_skew,
    Collect,
    Wide,
    true
);

suite!(
    BOUNDARIES,
    INDEX_HASH,
    INDEX_STITCH,
    ORDERED_COUNT,
    ORDERED_COLLECT,
    INDEX_BUILD,
    FOLD_METRICS,
    FOLD_METRICS_SKEW,
    FOLD_PROSE,
    FOLD_PROSE_SKEW,
    FOLD_WIDE,
    FOLD_WIDE_SKEW,
    RECORD_METRICS,
    RECORD_METRICS_SKEW,
    RECORD_PROSE,
    RECORD_PROSE_SKEW,
    RECORD_WIDE,
    RECORD_WIDE_SKEW,
    BATCH_METRICS,
    BATCH_METRICS_SKEW,
    BATCH_PROSE,
    BATCH_PROSE_SKEW,
    BATCH_WIDE,
    BATCH_WIDE_SKEW,
    COLLECT_METRICS,
    COLLECT_METRICS_SKEW,
    COLLECT_PROSE,
    COLLECT_PROSE_SKEW,
    COLLECT_WIDE,
    COLLECT_WIDE_SKEW,
);
