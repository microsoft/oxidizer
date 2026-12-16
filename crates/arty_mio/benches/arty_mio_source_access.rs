// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Measures direct operations on an owned source through
//! `Registered::source_mut()`.
//!
//! A minimal in-memory Mio source exercises read, write, and vectored-write
//! access while isolating registration borrow overhead from operating-system
//! I/O calls.

#![allow(missing_docs, reason = "benchmark code")]
#![expect(clippy::unwrap_used, reason = "benchmark fixture failures provide sufficient context")]

use std::hint::black_box;
use std::io::{self, IoSlice};
use std::task::Waker;

use arty_io_core::{DriverOptions, DriverRole, IoContext};
use arty_mio::{MioContext, MioOptions, Registered};
use criterion::{BenchmarkId, Criterion};
use mio::event::Source;
use mio::{Interest, Registry, Token};
use thread_aware::ThreadBuilder;
use thread_aware_core::ThreadAware;

type MioDriver = <MioContext as IoContext>::Driver;

const READ_GROUP: &str = "arty_mio/source_access/read";
const WRITE_GROUP: &str = "arty_mio/source_access/write";
const VECTORED_WRITE_GROUP: &str = "arty_mio/source_access/write_vectored";
/// Supplies a fixed payload for direct read, write, and vectored-write
/// operations.
///
/// The small, arbitrary size keeps memory-copy cost minor relative to
/// registration access. The nonzero fill byte is also arbitrary and avoids a
/// default all-zero pattern.
const BUFFER: [u8; 64] = [42; 64];

/// Owns a registered in-memory source, primary driver, and destination buffer
/// for direct-access benchmarks.
struct SourceAccessState {
    /// Supplies the source borrowed through `source_mut()` in every measured
    /// operation.
    registration: Registered<BenchSource>,
    /// Keeps the registration open until teardown; the benchmark never reads
    /// this field directly.
    _driver: MioDriver,
    /// Receives bytes written by the direct read benchmark.
    destination: [u8; BUFFER.len()],
}

/// Provides minimal in-memory source operations that record each byte count.
///
/// These operations isolate `Registered::source_mut()` access from operating
/// system I/O.
#[derive(Default)]
struct BenchSource {
    /// Retains the latest operation length so the compiler observes the
    /// in-memory mutation.
    bytes: usize,
}

impl BenchSource {
    /// Copies the fixed payload into `destination` while preventing the
    /// compiler from discarding the operation.
    fn read(&mut self, destination: &mut [u8; BUFFER.len()]) -> usize {
        destination.copy_from_slice(black_box(&BUFFER));
        self.bytes = destination.len();
        self.bytes
    }

    /// Records the source slice length through an in-memory no-op write.
    fn write(&mut self, source: &[u8]) -> usize {
        self.bytes = black_box(source).len();
        self.bytes
    }

    /// Records the combined `IoSlice` length through an in-memory vectored
    /// write.
    fn write_vectored(&mut self, sources: &[IoSlice<'_>]) -> usize {
        self.bytes = black_box(sources).iter().map(|source| source.len()).sum();
        self.bytes
    }
}

impl Source for BenchSource {
    fn register(&mut self, _registry: &Registry, _token: Token, _interests: Interest) -> io::Result<()> {
        Ok(())
    }

    fn reregister(&mut self, _registry: &Registry, _token: Token, _interests: Interest) -> io::Result<()> {
        Ok(())
    }

    fn deregister(&mut self, _registry: &Registry) -> io::Result<()> {
        Ok(())
    }
}

/// Creates a relocated `MioContext` and its primary driver on the current
/// thread.
fn context() -> (MioContext, MioDriver) {
    let mut io = MioContext::new(MioOptions::default());
    let thread = ThreadBuilder::default().build(std::thread::current().id());
    io.relocate(None, &thread);
    let driver = io
        .driver(DriverOptions::new(thread, Waker::noop().clone(), DriverRole::Primary))
        .unwrap();
    (io, driver)
}

/// Creates benchmark state with one registered `BenchSource`.
fn source_access_state() -> SourceAccessState {
    let (io, driver) = context();
    let registration = io.register(BenchSource::default(), Interest::READABLE).unwrap();
    SourceAccessState {
        registration,
        _driver: driver,
        destination: [0; BUFFER.len()],
    }
}

#[metabench::benchmark(READ_DIRECT, READ_GROUP, "direct")]
#[bench::source(Box::new(source_access_state()))]
fn read_direct<S: std::borrow::BorrowMut<SourceAccessState>>(mut owned_input: S) -> (usize, S) {
    let state = owned_input.borrow_mut();
    let result = state.registration.source_mut().unwrap().read(black_box(&mut state.destination));
    (result, owned_input)
}

#[metabench::benchmark(WRITE_DIRECT, WRITE_GROUP, "direct")]
#[bench::source(Box::new(source_access_state()))]
fn write_direct<S: std::borrow::BorrowMut<SourceAccessState>>(mut owned_input: S) -> (usize, S) {
    let state = owned_input.borrow_mut();
    let result = state.registration.source_mut().unwrap().write(black_box(&BUFFER));
    (result, owned_input)
}

#[metabench::benchmark(VECTORED_WRITE_DIRECT, VECTORED_WRITE_GROUP, "direct")]
#[bench::source(Box::new(source_access_state()))]
/// Measures direct vectored access with an arbitrary non-empty slice split.
fn write_vectored_direct<S: std::borrow::BorrowMut<SourceAccessState>>(mut owned_input: S) -> (usize, S) {
    let state = owned_input.borrow_mut();
    let buffers = [IoSlice::new(&BUFFER[..16]), IoSlice::new(&BUFFER[16..])];
    let result = state.registration.source_mut().unwrap().write_vectored(black_box(&buffers));
    (result, owned_input)
}

/// Registers Criterion groups for direct read, write, and vectored-write access
/// matching the metabench identities.
fn criterion_benchmarks(criterion: &mut Criterion) {
    let mut read = criterion.benchmark_group(READ_GROUP);
    let mut direct = source_access_state();
    read.bench_function(BenchmarkId::new(READ_DIRECT.benchmark_name(), "source"), |bencher| {
        bencher.iter(|| black_box(read_direct(black_box(&mut direct)).0));
    });
    read.finish();

    let mut write = criterion.benchmark_group(WRITE_GROUP);
    let mut direct = source_access_state();
    write.bench_function(BenchmarkId::new(WRITE_DIRECT.benchmark_name(), "source"), |bencher| {
        bencher.iter(|| black_box(write_direct(black_box(&mut direct)).0));
    });
    write.finish();

    let mut vectored = criterion.benchmark_group(VECTORED_WRITE_GROUP);
    let mut direct = source_access_state();
    vectored.bench_function(BenchmarkId::new(VECTORED_WRITE_DIRECT.benchmark_name(), "source"), |bencher| {
        bencher.iter(|| black_box(write_vectored_direct(black_box(&mut direct)).0));
    });
    vectored.finish();
}

metabench::main!(
    criterion = criterion_benchmarks,
    benchmarks = [READ_DIRECT, WRITE_DIRECT, VECTORED_WRITE_DIRECT],
    allocator = std::alloc::System,
);
