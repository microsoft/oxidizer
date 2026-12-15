// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Warm bridge overhead shared by metabench's measurement engines.
//!
//! Subscriber construction, callsite warm-up and teardown are outside the measured
//! workload. A numeric inline field and synthetic processor isolate bridge costs
//! from exporter I/O and formatting. Use `--gungraun --allocations` on Linux for
//! instruction and allocation counts, or `--criterion` for wall-clock measurements.
//! Use `--allocations --test` for a one-invocation allocation smoke run.

use std::borrow::Borrow;
use std::hint::black_box;
use std::sync::Arc;

use criterion::{BenchmarkId, Criterion};
#[cfg(target_os = "linux")]
use gungraun::{Callgrind, CallgrindMetrics, LibraryBenchmarkConfig};
use metabench::{benchmark, main};
use observed::metadata::EventDescription;
use observed::processing::{EventProcessor, EventView};
use observed::{FlushError, Severity, Sink, SinkId};
use observed_tracing::EnrichedTracingBridge;
use tick::SimpleClock;
use tracing::Subscriber;
use tracing::subscriber::{self, DefaultGuard};
use tracing_subscriber::prelude::*;
use tracing_subscriber::registry;

/// Isolates bridge costs from downstream formatting, allocation and exporter I/O.
struct InfoProcessor;

impl EventProcessor for InfoProcessor {
    fn is_interested(&self, description: &EventDescription) -> bool {
        description.log().is_some_and(|log| log.severity() >= Severity::Info)
    }

    fn process(&self, event: &EventView<'_>) {
        black_box(event.name());
    }

    fn flush(&self) -> Result<(), FlushError> {
        Ok(())
    }
}

fn emit_trace() {
    tracing::trace!(value = black_box(1_i64));
}

fn emit_info() {
    tracing::info!(value = black_box(1_i64));
}

#[benchmark(REJECTED_TRACE, "observed_tracing_early_filter/emit", "rejected_trace")]
#[bench::complete(Box::new(complete()))]
#[bench::layered(Box::new(layered()))]
fn rejected_trace<G: Borrow<DefaultGuard>>(guard: G) -> ((), G) {
    emit_trace();
    ((), guard)
}

#[benchmark(ACCEPTED_INFO, "observed_tracing_early_filter/emit", "accepted_info")]
#[bench::complete(Box::new(complete()))]
#[bench::layered(Box::new(layered()))]
fn accepted_info<G: Borrow<DefaultGuard>>(guard: G) -> ((), G) {
    emit_info();
    ((), guard)
}

fn sink() -> Sink {
    Sink::builder(SinkId::new("bridge-benchmark"))
        .processors(vec![Arc::new(InfoProcessor)])
        .clock(SimpleClock::new_frozen())
        .build()
}

fn warm(subscriber: impl Subscriber + Send + Sync + 'static) -> DefaultGuard {
    let guard = subscriber::set_default(subscriber);
    emit_trace();
    emit_info();
    guard
}

fn complete() -> DefaultGuard {
    warm(EnrichedTracingBridge::new(&sink()).build_subscriber())
}

fn layered() -> DefaultGuard {
    warm(registry().with(EnrichedTracingBridge::new(&sink()).build()))
}

fn criterion_benchmarks(criterion: &mut Criterion) {
    let mut group = criterion.benchmark_group(REJECTED_TRACE.group_name());
    for (case, prepare) in [
        ("complete", complete as fn() -> DefaultGuard),
        ("layered", layered as fn() -> DefaultGuard),
    ] {
        let guard = prepare();
        group.bench_function(BenchmarkId::new(REJECTED_TRACE.benchmark_name(), case), |bencher| {
            bencher.iter(|| rejected_trace(&guard).0);
        });
        group.bench_function(BenchmarkId::new(ACCEPTED_INFO.benchmark_name(), case), |bencher| {
            bencher.iter(|| accepted_info(&guard).0);
        });
    }
    group.finish();
}

#[cfg(target_os = "linux")]
main!(
    criterion = criterion_benchmarks,
    gungraun = {
        config = LibraryBenchmarkConfig::default().tool(
            Callgrind::default()
                .args(["--branch-sim=yes"])
                .format([CallgrindMetrics::Default, CallgrindMetrics::BranchSim]),
        );
    },
    benchmarks = [REJECTED_TRACE, ACCEPTED_INFO],
);

#[cfg(not(target_os = "linux"))]
main!(criterion = criterion_benchmarks, benchmarks = [REJECTED_TRACE, ACCEPTED_INFO],);
