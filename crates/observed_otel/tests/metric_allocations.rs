// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Allocations of steady-state metric records.

#![cfg(not(miri))]

use std::sync::Arc;
use std::time::Duration;

use alloc_tracker::{Allocator, Session};
use data_privacy::RedactionEngine;
use observed::enrichment::EnrichFnExt;
use observed::{Enrichment, Sink, emit, event};
use observed_otel::MetricEventProcessor;
use opentelemetry_sdk::metrics::{InMemoryMetricExporter, PeriodicReader, SdkMeterProvider};
use tick::SimpleClock;

#[global_allocator]
static ALLOCATOR: Allocator<std::alloc::System> = Allocator::system();

/// Eight dimensions that a service attaches to every record of a process.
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

/// Eight dimensions of its own, so that a record carries 16 dimensions.
#[event("metric_allocations.request")]
#[counter(name = "metric_allocations.requests")]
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
    #[unredacted]
    #[dimension(metric = "attempt")]
    attempt: i64,
    #[unredacted]
    #[dimension(metric = "tenant")]
    tenant: &'static str,
    #[unredacted]
    #[dimension(metric = "shard")]
    shard: i64,
    #[unredacted]
    #[dimension(metric = "client")]
    client: &'static str,
    #[unredacted]
    #[dimension(metric = "protocol")]
    protocol: &'static str,
}

fn emit_request(sink: &Sink) {
    emit!(
        sink,
        Request {
            status: 200,
            method: "GET",
            route: "/items",
            attempt: 1,
            tenant: "contoso",
            shard: 9,
            client: "web",
            protocol: "h2",
        }
    );
}

#[expect(clippy::unwrap_used, reason = "a missing allocation measurement is a test harness failure")]
fn allocations(operation: impl FnOnce()) -> u64 {
    let session = Session::new().no_stdout().no_file();
    let measurement = session.operation("record");
    {
        let _span = measurement.measure_thread().iterations(1);
        operation();
    }
    session.to_report().operations().next().unwrap().1.total_allocations_count()
}

/// A reader that exports only when its provider flushes or shuts down.
fn reader() -> PeriodicReader<InMemoryMetricExporter> {
    PeriodicReader::builder(InMemoryMetricExporter::default())
        .with_interval(Duration::MAX)
        .build()
}

#[test]
fn a_steady_state_record_with_16_dimensions_does_not_allocate() {
    let provider = SdkMeterProvider::builder().with_reader(reader()).build();
    let processor = MetricEventProcessor::new(provider, RedactionEngine::builder().build(), None);
    let sink = Sink::builder("metric_allocations")
        .clock(SimpleClock::new_frozen())
        .processors(vec![Arc::new(processor)])
        .build();
    let dimensions = ProcessDimensions {
        service: "store",
        version: "1.2.3",
        region: "westeurope",
        cluster: "c7",
        node: "n42",
        role: "reader",
        environment: "production",
        instance: 3,
    };

    let steady = (|| {
        // The first records create the instrument and its attribute set.
        emit_request(&sink);
        emit_request(&sink);
        allocations(|| emit_request(&sink))
    })
    .enrich(&sink, dimensions)();

    assert_eq!(steady, 0);
}
