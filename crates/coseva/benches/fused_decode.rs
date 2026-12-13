// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Compare typed decoding through a line, an iterator, reuse, and a consumer.
//!
//! These cases use the same six-field records and checksum.
//! They stay separate from `decode_into.rs` because additional monomorphizations
//! can change inlining in that suite and invalidate its instruction limits.
//!
//! Fused decoding calls generated field decoders without a mapped-record
//! wrapper. It still uses checked field spans. It does not skip CSV validation
//! or supply a separate span-free scanner.
//!
//! A clean `x86_64` comparison includes cached fused eligibility, allocation
//! reuse, an inline cached-header check, and smaller error captures:
//!
//! | Case | Before Ir/record | After Ir/record |
//! |------|-----------------:|----------------:|
//! | `direct` | 638 | 635 |
//! | `iterator` | 686 | 666 |
//! | `reuse` | 696 | 619 |
//! | `consumer` | 699 | 645 |
//!
//! Counts use the difference between 100 and 1,000 records. Extra iterator
//! inlining produced identical counts and is not retained.
//!
//! A separate consumer-format comparison measured 701 instructions per row
//! with the static CSV variant and 661 with the runtime parser. The consumer
//! therefore keeps the runtime parser rather than the extra variant dispatch.
//!
//! The separate allocation-reuse sentinels keep their original limits.
//! Narrow decoding drops from 655,690 to 532,649 instructions. Wide decoding
//! drops from 3,155,414 to 3,020,376. Both allocate zero bytes.
//! The original hard limits of 536,112 and 3,085,830 remain unchanged.
//! A word-based ASCII check applies only to fields of at most 16 bytes.
//! Other fields keep the standard UTF-8 validator and its exact errors.
//! The wider typed matrix improves slice decoding by 1.2% to 4.3%.
//! Its Io and Push cases trade 0.04% to 0.35% more instructions for these gains.

use std::hint::black_box;

use coseva::config::{Headers, ParseOptions};
use coseva::encoding::CsvDecode;
use coseva::format::Csv;
use coseva::stream::adapters::SliceReader;
use macro_rules_attribute::apply;

#[macro_use]
mod support;

#[derive(CsvDecode, Default)]
struct Six(u64, u64, u64, u64, u64, u64);

impl Six {
    fn total(&self) -> u64 {
        self.0 + self.1 + self.2 + self.3 + self.4 + self.5
    }
}

static FUSED_INPUT: [u8; 12_000] = {
    let mut input = [0; 12_000];
    let row = b"1,2,3,4,5,6\n";
    let mut index = 0;
    while index < input.len() {
        input[index] = row[index % row.len()];
        index += 1;
    }
    input
};

fn options() -> ParseOptions {
    ParseOptions::new().headers(Headers::None)
}

fn drop_it<T>(value: T) {
    drop(value);
}

fn fused_state(rows: usize) -> (SliceReader<'static, Csv>, usize) {
    (SliceReader::new(&FUSED_INPUT[..rows * 12], options()).expect("valid input"), rows)
}

const FUSED: &str = "fused";

#[apply(benchmark!)]
#[metabench::benchmark(FUSED_DIRECT, FUSED, "direct")]
#[bench::rows_100(args = (100), setup = fused_state, teardown = drop_it)]
#[bench::rows_1000(args = (1000), setup = fused_state, teardown = drop_it)]
fn fused_direct(state: (SliceReader<'static, Csv>, usize)) -> u64 {
    let (mut parser, rows) = state;
    let mut total = 0;
    while let Some(mut line) = parser.next_line().expect("valid input") {
        total += line.decoded::<Six>().expect("valid fields").total();
    }
    assert_eq!(total, rows as u64 * 21);
    black_box(total)
}

#[apply(benchmark!)]
#[metabench::benchmark(FUSED_ITERATOR, FUSED, "iterator")]
#[bench::rows_100(args = (100), setup = fused_state, teardown = drop_it)]
#[bench::rows_1000(args = (1000), setup = fused_state, teardown = drop_it)]
fn fused_iterator(state: (SliceReader<'static, Csv>, usize)) -> u64 {
    let (mut parser, rows) = state;
    let total = parser
        .decoded_records::<Six>()
        .map(|record| record.expect("valid fields").total())
        .sum::<u64>();
    assert_eq!(total, rows as u64 * 21);
    black_box(total)
}

#[apply(benchmark!)]
#[metabench::benchmark(FUSED_REUSE, FUSED, "reuse")]
#[bench::rows_100(args = (100), setup = fused_state, teardown = drop_it)]
#[bench::rows_1000(args = (1000), setup = fused_state, teardown = drop_it)]
fn fused_reuse(state: (SliceReader<'static, Csv>, usize)) -> u64 {
    let (mut parser, rows) = state;
    let mut output = Six::default();
    let mut total = 0;
    while let Some(mut line) = parser.next_line().expect("valid input") {
        line.decode_into(&mut output).expect("valid fields");
        total += output.total();
    }
    assert_eq!(total, rows as u64 * 21);
    black_box(total)
}

#[apply(benchmark!)]
#[metabench::benchmark(FUSED_CONSUMER, FUSED, "consumer")]
#[bench::rows_100(args = (100))]
#[bench::rows_1000(args = (1000))]
fn fused_consumer(rows: usize) -> u64 {
    let total = coseva::decode_from_slice::<Six, _>(&FUSED_INPUT[..rows * 12], coseva::config::FormatOptions::CSV, options())
        .expect("valid input")
        .map(|record| record.expect("valid fields").total())
        .sum::<u64>();
    assert_eq!(total, rows as u64 * 21);
    black_box(total)
}

suite!(FUSED_DIRECT, FUSED_ITERATOR, FUSED_REUSE, FUSED_CONSUMER);
