// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Compare typed decoding through a line, an iterator, reuse, and a consumer.
//!
//! All four cases decode the same six-field integer records (`1,2,3,4,5,6`)
//! and verify the same aggregate checksum across 100 and 1,000 records.
//! Differencing the 100- and 1,000-record counts isolates marginal per-record
//! cost. This suite stays separate from `decode_into.rs` so extra
//! monomorphizations do not perturb inlining in that suite.
//!
//! Fused decoding calls generated field decoders directly without a
//! mapped-record wrapper while keeping checked field spans, full CSV
//! validation, and exact UTF-8 validation errors (a word-based ASCII check
//! applies only to fields of at most 16 bytes; longer fields use the standard
//! UTF-8 validator). The consumer case uses the runtime format parser rather
//! than a static CSV variant to avoid extra variant dispatch overhead.

use std::hint::black_box;

use coseva::config::{FormatOptions, Headers, ParseOptions};
use coseva::decode_from_slice;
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

const ROW: &[u8] = b"1,2,3,4,5,6\n";
const ROW_LEN: usize = ROW.len();
const ROW_SUM: u64 = 1 + 2 + 3 + 4 + 5 + 6;
const MAX_ROWS: usize = 1_000;

static FUSED_INPUT: [u8; ROW_LEN * MAX_ROWS] = {
    let mut input = [0; ROW_LEN * MAX_ROWS];
    let mut index = 0;
    while index < input.len() {
        input[index] = ROW[index % ROW_LEN];
        index += 1;
    }
    input
};

fn fused_input(rows: usize) -> &'static [u8] {
    &FUSED_INPUT[..rows * ROW_LEN]
}

fn options() -> ParseOptions {
    ParseOptions::new().headers(Headers::None)
}

fn drop_it<T>(value: T) {
    drop(value);
}

fn fused_state(rows: usize) -> (SliceReader<'static, Csv>, usize) {
    (SliceReader::new(fused_input(rows), options()).expect("valid input"), rows)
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
    assert_eq!(total, rows as u64 * ROW_SUM);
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
    assert_eq!(total, rows as u64 * ROW_SUM);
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
    assert_eq!(total, rows as u64 * ROW_SUM);
    black_box(total)
}

#[apply(benchmark!)]
#[metabench::benchmark(FUSED_CONSUMER, FUSED, "consumer")]
#[bench::rows_100(args = (100))]
#[bench::rows_1000(args = (1000))]
fn fused_consumer(rows: usize) -> u64 {
    let total = decode_from_slice::<Six, _>(fused_input(rows), FormatOptions::CSV, options())
        .expect("valid input")
        .map(|record| record.expect("valid fields").total())
        .sum::<u64>();
    assert_eq!(total, rows as u64 * ROW_SUM);
    black_box(total)
}

suite!(FUSED_DIRECT, FUSED_ITERATOR, FUSED_REUSE, FUSED_CONSUMER);
