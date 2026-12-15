// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Benchmarks first-time I/O setup and warm context acquisition.
//!
//! The worker cases enter the runtime once per Criterion sample. Raw
//! `iter_custom` timing starts inside the worker so the sample measures only
//! context acquisition, not `block_on` entry and exit overhead.

use std::convert::Infallible;
use std::hint::black_box;
use std::io;
use std::task::Waker;
use std::thread::current;
use std::time::Instant;

use arty::runtime::{Runtime, ThreadPool};
use arty_io_core::{Cycle, Driver, DriverError, DriverOptions, IoContext};
use arty_io_host::{DriverHost, IoRuntime};
use criterion::{BatchSize, Criterion, criterion_group, criterion_main};
use observed::Sink;
use thread_aware::{Thread, ThreadAware, ThreadBuilder};

/// Supplies a primary-role fixture without driver work.
#[derive(Clone)]
struct PrimaryContext;

impl ThreadAware for PrimaryContext {
    fn relocate(&mut self, _source: Option<&Thread>, _destination: &Thread) {}
}

impl IoContext for PrimaryContext {
    type ContextOptions = ();
    type Driver = TestDriver;

    fn new((): Self::ContextOptions) -> Self {
        Self
    }

    fn driver(&mut self, _options: DriverOptions) -> Result<Self::Driver, DriverError> {
        Ok(TestDriver)
    }
}

/// Supplies a secondary-role fixture without driver work.
#[derive(Clone)]
struct SecondaryContext;

impl ThreadAware for SecondaryContext {
    fn relocate(&mut self, _source: Option<&Thread>, _destination: &Thread) {}
}

impl IoContext for SecondaryContext {
    type ContextOptions = ();
    type Driver = TestDriver;

    fn new((): Self::ContextOptions) -> Self {
        Self
    }

    fn driver(&mut self, _options: DriverOptions) -> Result<Self::Driver, DriverError> {
        Ok(TestDriver)
    }
}

/// Supplies a context type whose options intentionally fail.
#[derive(Clone, Debug)]
struct UnavailableContext;

impl ThreadAware for UnavailableContext {
    fn relocate(&mut self, _source: Option<&Thread>, _destination: &Thread) {}
}

impl IoContext for UnavailableContext {
    type ContextOptions = ();
    type Driver = TestDriver;

    fn new((): Self::ContextOptions) -> Self {
        Self
    }

    fn driver(&mut self, _options: DriverOptions) -> Result<Self::Driver, DriverError> {
        Ok(TestDriver)
    }
}

/// Supplies the minimum driver behavior needed for context acquisition.
struct TestDriver;

impl Driver for TestDriver {
    fn waker(&self) -> Waker {
        Waker::noop().clone()
    }

    fn execute_cycle(&mut self, _cycle: &mut Cycle) -> Result<(), DriverError> {
        Ok(())
    }

    fn shutdown(self) -> Result<(), DriverError> {
        Ok(())
    }
}

/// Creates a host on the benchmark caller's thread coordinate.
fn driver_host() -> (IoRuntime, DriverHost) {
    let runtime = IoRuntime::new(Sink::noop());
    let thread = ThreadBuilder::default().build(current().id());
    let host = runtime
        .clone()
        .driver_host(thread, Waker::noop().clone())
        .expect("benchmark host uses the current thread coordinate");
    (runtime, host)
}

/// Creates the fixed options error used to make a context unavailable.
fn unavailable_options() -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    Err(Box::new(io::Error::other("unavailable")))
}

/// Measures fresh host acquisition while excluding prepared fixture teardown.
///
/// The `second_worker` case uses two hosts on the same OS thread.
fn benchmark_create(criterion: &mut Criterion) {
    let mut group = criterion.benchmark_group("arty_io/create");

    group.bench_function("primary", |bencher| {
        bencher.iter_batched_ref(
            driver_host,
            |(_runtime, host)| {
                // Borrow the fixture so host shutdown remains outside the timing.
                black_box(host.context_with::<PrimaryContext, Infallible>(|| Ok(())))
            },
            BatchSize::SmallInput,
        );
    });
    group.bench_function("secondary", |bencher| {
        bencher.iter_batched_ref(
            || {
                let fixture = driver_host();
                fixture
                    .1
                    .context_with::<PrimaryContext, Infallible>(|| Ok(()))
                    .expect("primary setup succeeds");
                fixture
            },
            |(_runtime, host)| {
                // Borrow the fixture so host shutdown remains outside the timing.
                black_box(host.context_with::<SecondaryContext, Infallible>(|| Ok(())))
            },
            BatchSize::SmallInput,
        );
    });
    group.bench_function("second_worker", |bencher| {
        bencher.iter_batched_ref(
            || {
                let (runtime, first_host) = driver_host();
                first_host
                    .context_with::<PrimaryContext, Infallible>(|| Ok(()))
                    .expect("first worker setup succeeds");
                let thread = ThreadBuilder::default().build(current().id());
                let second_host = runtime
                    .clone()
                    .driver_host(thread, Waker::noop().clone())
                    .expect("benchmark host uses the current thread coordinate");
                (runtime, first_host, second_host)
            },
            |(_runtime, _first_host, second_host)| {
                // Borrow the fixture so host shutdown remains outside the timing.
                black_box(second_host.context_with::<PrimaryContext, Infallible>(|| Ok(())))
            },
            BatchSize::SmallInput,
        );
    });
    group.bench_function("options_error", |bencher| {
        bencher.iter_batched_ref(
            driver_host,
            |(_runtime, host)| {
                // Borrow the fixture so host shutdown remains outside the timing.
                black_box(host.context_with::<UnavailableContext, _>(|| Err(io::Error::other("unavailable"))))
            },
            BatchSize::SmallInput,
        );
    });

    group.finish();
}

/// Measures worker-local access to warm caches inside one runtime entry.
fn benchmark_acquire_worker(criterion: &mut Criterion) {
    // One worker is enough for the local acquisition workload and omits unrelated worker activity.
    let runtime = Runtime::builder()
        .thread_pool(ThreadPool::new().async_workers(1))
        .build()
        .expect("benchmark runtime construction succeeds");
    runtime
        .scheduler()
        .block_on(async |context| {
            black_box(context.io().context::<PrimaryContext>(|| Ok(())).expect("primary setup succeeds"));
            black_box(
                context
                    .io()
                    .context::<SecondaryContext>(|| Ok(()))
                    .expect("secondary setup succeeds"),
            );
            black_box(
                context
                    .io()
                    .context::<UnavailableContext>(unavailable_options)
                    .expect_err("unavailable setup must fail"),
            );
        })
        .expect("I/O setup task succeeds");

    let mut group = criterion.benchmark_group("arty_io/acquire_worker");
    group.bench_function("ready_primary", |bencher| {
        bencher.iter_custom(|iterations| {
            runtime
                .scheduler()
                .block_on(async |context| {
                    let start = Instant::now();
                    for _ in 0..iterations {
                        _ = black_box(context.io().context::<PrimaryContext>(|| Ok(())));
                    }
                    start.elapsed()
                })
                .expect("benchmark task succeeds")
        });
    });
    group.bench_function("ready_secondary", |bencher| {
        bencher.iter_custom(|iterations| {
            runtime
                .scheduler()
                .block_on(async |context| {
                    let start = Instant::now();
                    for _ in 0..iterations {
                        _ = black_box(context.io().context::<SecondaryContext>(|| Ok(())));
                    }
                    start.elapsed()
                })
                .expect("benchmark task succeeds")
        });
    });
    group.bench_function("unavailable", |bencher| {
        bencher.iter_custom(|iterations| {
            runtime
                .scheduler()
                .block_on(async |context| {
                    let start = Instant::now();
                    for _ in 0..iterations {
                        _ = black_box(context.io().context::<UnavailableContext>(unavailable_options));
                    }
                    start.elapsed()
                })
                .expect("benchmark task succeeds")
        });
    });
    group.finish();

    runtime.stop().expect("benchmark runtime stops cleanly");
}

/// Measures warm external access, including its synchronous dispatch round trip.
fn benchmark_acquire_external(criterion: &mut Criterion) {
    // One worker is enough for the external acquisition workload and omits unrelated worker activity.
    let runtime = Runtime::builder()
        .thread_pool(ThreadPool::new().async_workers(1))
        .build()
        .expect("benchmark runtime construction succeeds");
    let io = runtime
        .scheduler()
        .block_on(async |context| {
            black_box(context.io().context::<PrimaryContext>(|| Ok(())).expect("primary setup succeeds"));
            black_box(
                context
                    .io()
                    .context::<UnavailableContext>(unavailable_options)
                    .expect_err("unavailable setup must fail"),
            );
            context.io().clone()
        })
        .expect("I/O setup task succeeds");

    let mut group = criterion.benchmark_group("arty_io/acquire_external");
    group.bench_function("ready_primary", |bencher| {
        bencher.iter(|| {
            _ = black_box(io.context::<PrimaryContext>(|| Ok(())));
        });
    });
    group.bench_function("unavailable", |bencher| {
        bencher.iter(|| {
            _ = black_box(io.context::<UnavailableContext>(unavailable_options));
        });
    });
    group.finish();

    runtime.stop().expect("benchmark runtime stops cleanly");
}

fn benchmarks(criterion: &mut Criterion) {
    benchmark_create(criterion);
    benchmark_acquire_worker(criterion);
    benchmark_acquire_external(criterion);
}

criterion_group!(io_benchmarks, benchmarks);
criterion_main!(io_benchmarks);
