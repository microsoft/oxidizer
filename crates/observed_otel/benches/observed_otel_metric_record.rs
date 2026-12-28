// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Records metric events with few and with many dimensions through a
//! `MetricEventProcessor`, and reports time and allocations per record.
//!
//! Run with `cargo bench -p observed_otel --bench observed_otel_metric_record`.

#![allow(missing_docs, reason = "Benchmarks don't require documentation")]

use std::sync::Arc;
use std::time::Duration;

use alloc_tracker::{Allocator, Session};
use benchmarking::time_sample;
use criterion::{Criterion, criterion_group, criterion_main};
use data_privacy::RedactionEngine;
use observed::enrichment::EnrichFnExt;
use observed::{Enrichment, Sink, emit, event};
use observed_otel::MetricEventProcessor;
use opentelemetry_sdk::metrics::{InMemoryMetricExporter, PeriodicReader, SdkMeterProvider};
use tick::SimpleClock;

#[global_allocator]
static ALLOCATOR: Allocator<std::alloc::System> = Allocator::system();

/// Dimensions that a service attaches to every record of a process.
#[derive(Enrichment)]
struct ProcessDimensions {
    #[unredacted]
    #[dimension(metric = "service")]
    service: &'static str,
    #[unredacted]
    #[dimension(metric = "version")]
    version: &'static str,
    #[unredacted]
    #[dimension(metric = "region")]
    region: &'static str,
    #[unredacted]
    #[dimension(metric = "cluster")]
    cluster: &'static str,
    #[unredacted]
    #[dimension(metric = "node")]
    node: &'static str,
    #[unredacted]
    #[dimension(metric = "role")]
    role: &'static str,
    #[unredacted]
    #[dimension(metric = "environment")]
    environment: &'static str,
    #[unredacted]
    #[dimension(metric = "instance")]
    instance: i64,
}

fn process_dimensions() -> ProcessDimensions {
    ProcessDimensions {
        service: "store",
        version: "1.2.3",
        region: "westeurope",
        cluster: "c7",
        node: "n42",
        role: "reader",
        environment: "production",
        instance: 3,
    }
}

#[event("observed_otel_metric_record.request")]
#[counter(name = "observed_otel_metric_record.requests")]
struct Request {
    #[unredacted]
    #[dimension(metric = "status")]
    status: i64,
    #[unredacted]
    #[dimension(metric = "method")]
    method: &'static str,
    #[unredacted]
    #[dimension(metric = "route")]
    route: &'static str,
}

/// A reader that exports only when its provider flushes or shuts down.
fn reader() -> PeriodicReader<InMemoryMetricExporter> {
    PeriodicReader::builder(InMemoryMetricExporter::default())
        .with_interval(Duration::MAX)
        .build()
}

fn sink() -> Sink {
    let provider = SdkMeterProvider::builder().with_reader(reader()).build();
    let processor = MetricEventProcessor::new(provider, RedactionEngine::builder().build(), None);
    Sink::builder("observed_otel_metric_record")
        .clock(SimpleClock::new_frozen())
        .processors(vec![Arc::new(processor)])
        .build()
}

fn emit_request(sink: &Sink) {
    emit!(
        sink,
        Request {
            status: 200,
            method: "GET",
            route: "/items",
        }
    );
}

fn entry(c: &mut Criterion) {
    let mut group = c.benchmark_group("observed_otel_metric_record/record");
    let session = Session::new();
    let sink = sink();

    let operation = session.operation("dimensions_3");
    group.bench_function("dimensions_3", |b| {
        b.iter_custom(|iters| {
            let _span = operation.measure_thread().iterations(iters);
            time_sample(iters, || emit_request(&sink))
        });
    });

    // The event's 3 dimensions and the 8 dimensions of the process.
    let operation = session.operation("dimensions_11");
    group.bench_function("dimensions_11", |b| {
        b.iter_custom(|iters| {
            (|| {
                let _span = operation.measure_thread().iterations(iters);
                time_sample(iters, || emit_request(&sink))
            })
            .enrich(&sink, process_dimensions())()
        });
    });

    group.finish();
}

criterion_group!(benches, entry);
criterion_main!(benches);
