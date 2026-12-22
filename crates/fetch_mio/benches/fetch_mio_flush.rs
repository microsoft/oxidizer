// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Measures the no-op core flush and benchmark harness overhead baseline.

#![allow(
    missing_docs,
    reason = "benchmark measurement executables with harness = false are driven by metabench::main!, not exported library APIs"
)]
#![expect(
    clippy::panic,
    clippy::unwrap_used,
    reason = "unexpected fixture or I/O outcomes invalidate the benchmark, so stop rather than report a timing"
)]

use std::hint::black_box;
use std::io::{self, IoSlice};
use std::mem::MaybeUninit;
use std::task::{Context, Poll};

use criterion::{BenchmarkId, Criterion};
use fetch_mio::{StreamCore, StreamIo};

/// Names the flush benchmark group.
const FLUSH_GROUP: &str = "fetch_mio_flush/raw_tcp";

const fn flush_input() -> RawTcpIo {
    RawTcpIo
}

#[metabench::benchmark(POLL_FLUSH, FLUSH_GROUP, "poll_flush")]
#[bench::immediate(flush_input())]
fn poll_flush(io: RawTcpIo) -> RawTcpIo {
    let Poll::Ready(result) = StreamCore::<RawTcpIo>::poll_flush() else {
        panic!("raw TCP flush must complete immediately");
    };
    result.unwrap();
    io
}

/// Measures the immediate no-op core return, including Criterion harness overhead.
fn criterion_benchmarks(criterion: &mut Criterion) {
    _ = poll_flush(flush_input());
    let mut group = criterion.benchmark_group(FLUSH_GROUP);
    // This criterion group measures the core no-op return and harness overhead;
    // it does not call a Hyper stream adapter or perform socket I/O.
    group.bench_function(BenchmarkId::new(POLL_FLUSH.benchmark_name(), "immediate"), |bencher| {
        bencher.iter(|| black_box(StreamCore::<RawTcpIo>::poll_flush()));
    });
    group.finish();
}

/// Supplies I/O for the flush-only benchmark.
struct RawTcpIo;

// SAFETY: `read` panics without touching the destination buffer, so it preserves
// previously initialized bytes and cannot return a successful length.
unsafe impl StreamIo for RawTcpIo {
    fn read(&mut self, _buffer: &mut [MaybeUninit<u8>]) -> io::Result<usize> {
        unreachable!()
    }

    fn write(&mut self, _buffer: &[u8]) -> io::Result<usize> {
        unreachable!()
    }

    fn write_vectored(&mut self, _buffers: &[IoSlice<'_>]) -> io::Result<usize> {
        unreachable!()
    }

    fn shutdown(&self) -> io::Result<()> {
        unreachable!()
    }

    fn poll_read_ready(&mut self, _context: &mut Context<'_>) -> Poll<io::Result<()>> {
        unreachable!()
    }

    fn poll_write_ready(&mut self, _context: &mut Context<'_>) -> Poll<io::Result<()>> {
        unreachable!()
    }
}

metabench::main!(criterion = criterion_benchmarks, benchmarks = [POLL_FLUSH],);
