// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! On-demand cache-size sweeps; not part of the small instruction-count matrix.
//!
//! ```text
//! export CARGO_TARGET_DIR="$PWD/target"
//! CARGO_BUILD_JOBS=2 cargo bench -p coseva --features derive,serde --bench scaling -- --criterion
//! CARGO_BUILD_JOBS=2 cargo bench -p coseva --features derive,serde --bench scaling -- --allocations
//! ```
//! Run these commands from the workspace root. The explicit artifact root also
//! supports Cargo layouts that put executables outside `target/release/deps`.
//!
//! Inputs are whole records rounded up from 64 KiB, 4 MiB and 32 MiB.
//! Cache capacities vary: the largest case is not guaranteed to exceed every
//! host's last-level cache. Record parsing includes two integer conversions so
//! its checksum observes the same four columns as typed decoding and Serde.
//! The three emitters write those columns to preallocated memory sinks;
//! push output is drained every 8 KiB. No filesystem I/O is measured.
//!
//! Input fixtures are initialized once, outside measurement, and retained for
//! the process lifetime, like the smaller suites' static fixtures. Parser and
//! output destruction is outside measurement. `PerIteration` batching prevents
//! Criterion from retaining many multi-MiB outputs. Teardowns check every
//! result against a checksum or exact bytes derived without a coseva parser.

use std::hint::black_box;
use std::io::Cursor;
use std::num::NonZeroUsize;
use std::sync::{LazyLock, OnceLock};

use bytesbuf::BytesView;
use bytesbuf::mem::GlobalPool;
use coseva::config::{EmitOptions, Headers, ParseOptions, WriteHeaders};
use coseva::encoding::CsvDecode;
use coseva::format::Csv;
use coseva::stream::adapters::{BytesWriter, IoReader, IoWriter, SliceReader};
use coseva::stream::{ByteReader, ReaderItems, RecordWriter};
use macro_rules_attribute::apply;

#[macro_use]
mod support;

const SCALING: &str = "scaling";
const KIB64: usize = 64 << 10;
const MIB4: usize = 4 << 20;
const MIB32: usize = 32 << 20;
const WINDOW: usize = 8192;
const ROW: &[u8] = b"12345,station-east,17,stable reading\n";
const FIELDS: [&[u8]; 4] = [b"12345", b"station-east", b"17", b"stable reading"];
const ROW_SUM: u64 = 12345 + 12 + 17 + 14;

#[derive(CsvDecode, serde::Deserialize)]
struct Reading<'a> {
    id: u64,
    name: &'a str,
    value: u64,
    note: &'a str,
}

impl Reading<'_> {
    fn checksum(&self) -> u64 {
        self.id + self.value + self.name.len() as u64 + self.note.len() as u64
    }
}

fn source(bytes: usize) -> &'static [u8] {
    static SMALL: OnceLock<Vec<u8>> = OnceLock::new();
    static MEDIUM: OnceLock<Vec<u8>> = OnceLock::new();
    static LARGE: OnceLock<Vec<u8>> = OnceLock::new();
    assert!(matches!(bytes, KIB64 | MIB4 | MIB32), "known corpus size");
    let slot = match bytes {
        MIB4 => &MEDIUM,
        MIB32 => &LARGE,
        _ => &SMALL,
    };
    slot.get_or_init(|| ROW.repeat(bytes.div_ceil(ROW.len())))
}

fn options() -> ParseOptions {
    ParseOptions::new().headers(Headers::None)
}

fn record_sum(record: &coseva::Record<'_>) -> u64 {
    record.parse::<u64>(0).expect("integer id").expect("id field")
        + record.get(1).expect("name field").len() as u64
        + record.parse::<u64>(2).expect("integer value").expect("value field")
        + record.get(3).expect("note field").len() as u64
}

fn memory() -> &'static GlobalPool {
    static POOL: LazyLock<GlobalPool> = LazyLock::new(GlobalPool::new);
    &POOL
}

fn append_view(output: &mut Vec<u8>, mut view: BytesView) {
    while !view.is_empty() {
        let slice = view.first_slice();
        let len = slice.len();
        output.extend_from_slice(slice);
        view.advance(len);
    }
}

type SliceState = (SliceReader<'static, Csv>, usize);
type IoState = (IoReader<Cursor<&'static [u8]>, Csv>, usize);
type PushState = (ByteReader<Csv>, &'static [u8]);

fn slice_state(bytes: usize) -> SliceState {
    let input = source(bytes);
    (
        SliceReader::new(input, options()).expect("valid parser options"),
        input.len() / ROW.len(),
    )
}

fn io_state(bytes: usize) -> IoState {
    let input = source(bytes);
    (
        IoReader::new(Cursor::new(input), options()).expect("valid parser options"),
        input.len() / ROW.len(),
    )
}

fn push_state(bytes: usize) -> PushState {
    (ByteReader::new(options()).expect("valid parser options"), source(bytes))
}

fn check_read<P>((sum, rows, parser): (u64, usize, P)) {
    assert_eq!(sum, rows as u64 * ROW_SUM);
    drop(parser);
}

macro_rules! read_case {
    ($identity:ident, $name:literal, $function:ident, $setup:ident, $state:ty, $body:expr) => {
        #[apply(benchmark_per_iteration!)]
        #[metabench::benchmark($identity, SCALING, $name)]
        #[bench::kib64(args = (KIB64), setup = self::$setup, teardown = self::check_read)]
        #[bench::mib4(args = (MIB4), setup = self::$setup, teardown = self::check_read)]
        #[bench::mib32(args = (MIB32), setup = self::$setup, teardown = self::check_read)]
        fn $function(mut state: $state) -> (u64, usize, $state) {
            let sum = ($body)(&mut state);
            let rows = state.1;
            black_box((sum, rows, state))
        }
    };
}

read_case!(SLICE, "slice", slice, slice_state, SliceState, |state: &mut SliceState| {
    let mut sum = 0;
    while let Some(mut line) = state.0.next_line().expect("valid CSV") {
        sum += record_sum(&line.record().expect("valid fields"));
    }
    sum
});
read_case!(IO, "io", io, io_state, IoState, |state: &mut IoState| {
    let mut sum = 0;
    while let Some(mut line) = state.0.next_line().expect("valid CSV") {
        sum += record_sum(&line.record().expect("valid fields"));
    }
    sum
});
read_case!(DECODE, "decode", decode, slice_state, SliceState, |state: &mut SliceState| {
    let mut sum = 0;
    while let Some(mut line) = state.0.next_line().expect("valid CSV") {
        let row: Reading<'_> = line.decoded().expect("valid typed row");
        sum += row.checksum();
    }
    sum
});
read_case!(SERDE, "serde", serde, slice_state, SliceState, |state: &mut SliceState| {
    let mut sum = 0;
    while let Some(mut line) = state.0.next_line().expect("valid CSV") {
        let row: Reading<'_> = line.deserialized().expect("valid typed row");
        sum += row.checksum();
    }
    sum
});

#[apply(benchmark_per_iteration!)]
#[metabench::benchmark(PUSH, SCALING, "push")]
#[bench::kib64(args = (KIB64), setup = push_state, teardown = check_read)]
#[bench::mib4(args = (MIB4), setup = push_state, teardown = check_read)]
#[bench::mib32(args = (MIB32), setup = push_state, teardown = check_read)]
fn push((mut parser, input): PushState) -> (u64, usize, ReaderItems<'static, [u8; 0], Csv>) {
    let mut sum = 0;
    for chunk in input.chunks(WINDOW) {
        let mut items = parser.push(chunk).expect("valid CSV");
        while let Some(mut line) = items.next_line().expect("valid CSV") {
            sum += record_sum(&line.record().expect("valid fields"));
        }
    }
    let mut tail = parser.finish().expect("valid CSV");
    while let Some(mut line) = tail.next_line().expect("valid CSV") {
        sum += record_sum(&line.record().expect("valid fields"));
    }
    black_box((sum, input.len() / ROW.len(), tail))
}

fn emit_options() -> EmitOptions {
    EmitOptions::new()
        .headers(WriteHeaders::None)
        .output_chunk_size(NonZeroUsize::new(WINDOW).expect("nonzero"))
}

fn vec_state(bytes: usize) -> (BytesWriter<'static, Csv>, &'static [u8]) {
    let input = source(bytes);
    (BytesWriter::new(emit_options(), memory()).expect("valid emitter options"), input)
}

fn emit_io_state(bytes: usize) -> (IoWriter<'static, Vec<u8>, Csv>, &'static [u8]) {
    let input = source(bytes);
    (
        IoWriter::new(Vec::with_capacity(input.len() + 128), emit_options(), memory()).expect("valid emitter options"),
        input,
    )
}

fn emit_push_state(bytes: usize) -> (RecordWriter<'static, Csv>, Vec<u8>, &'static [u8]) {
    let input = source(bytes);
    (
        RecordWriter::new(emit_options(), memory()).expect("valid emitter options"),
        Vec::with_capacity(input.len() + 128),
        input,
    )
}

fn check_emit<T>((output, expected, state): (Vec<u8>, &'static [u8], T)) {
    assert_eq!(output, expected);
    drop(state);
}

#[apply(benchmark_per_iteration!)]
#[metabench::benchmark(EMIT_VEC, SCALING, "emit_vec")]
#[bench::kib64(args = (KIB64), setup = vec_state, teardown = check_emit)]
#[bench::mib4(args = (MIB4), setup = vec_state, teardown = check_emit)]
#[bench::mib32(args = (MIB32), setup = vec_state, teardown = check_emit)]
fn emit_vec((mut emitter, input): (BytesWriter<'static, Csv>, &'static [u8])) -> (Vec<u8>, &'static [u8], ()) {
    for _ in 0..input.len() / ROW.len() {
        emitter.push_slices(black_box(&FIELDS)).expect("valid fields");
    }
    black_box((emitter.finish_vec().expect("valid output"), input, ()))
}

#[apply(benchmark_per_iteration!)]
#[metabench::benchmark(EMIT_IO, SCALING, "emit_io")]
#[bench::kib64(args = (KIB64), setup = emit_io_state, teardown = check_emit)]
#[bench::mib4(args = (MIB4), setup = emit_io_state, teardown = check_emit)]
#[bench::mib32(args = (MIB32), setup = emit_io_state, teardown = check_emit)]
fn emit_io((mut emitter, input): (IoWriter<'static, Vec<u8>, Csv>, &'static [u8])) -> (Vec<u8>, &'static [u8], ()) {
    for _ in 0..input.len() / ROW.len() {
        emitter.push(black_box(FIELDS)).expect("valid fields");
    }
    emitter.finish().expect("flush output");
    let output = emitter.into_inner().expect("writer did not finish");
    black_box((output, input, ()))
}

#[apply(benchmark_per_iteration!)]
#[metabench::benchmark(EMIT_PUSH, SCALING, "emit_push")]
#[bench::kib64(args = (KIB64), setup = emit_push_state, teardown = check_emit)]
#[bench::mib4(args = (MIB4), setup = emit_push_state, teardown = check_emit)]
#[bench::mib32(args = (MIB32), setup = emit_push_state, teardown = check_emit)]
fn emit_push((mut emitter, mut output, input): (RecordWriter<'static, Csv>, Vec<u8>, &'static [u8])) -> (Vec<u8>, &'static [u8], ()) {
    for _ in 0..input.len() / ROW.len() {
        for chunk in emitter.push_slices(black_box(&FIELDS)).expect("valid fields") {
            append_view(&mut output, chunk.expect("valid output"));
        }
    }
    if let Some(tail) = emitter.finish().expect("valid output") {
        append_view(&mut output, tail);
    }
    black_box((output, input, ()))
}

suite!(SLICE, IO, PUSH, DECODE, SERDE, EMIT_VEC, EMIT_IO, EMIT_PUSH);
