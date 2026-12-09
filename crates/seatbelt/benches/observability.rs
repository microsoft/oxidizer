// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.
#![expect(missing_docs, reason = "benchmark code")]
use std::hint::black_box;
use std::ops::ControlFlow;
use std::sync::Arc;
use std::time::Duration;

use alloc_tracker::{Allocator, Session};
use benchmarking::time_sample;
use criterion::{Criterion, criterion_group, criterion_main};
use data_privacy::RedactionEngine;
use futures::executor::block_on;
use layered::{Execute, Service, Stack};
use observed::metadata::{EventDescription, FieldDescriptor};
use observed::processing::{EventProcessor, EventView, FieldValueFn};
use observed::{FlushError, Sink};
use seatbelt::retry::Retry;
use seatbelt::{RecoveryInfo, ResilienceContext};
use tick::{Clock, SimpleClock};

#[global_allocator]
static ALLOCATOR: Allocator<std::alloc::System> = Allocator::system();

fn entry(c: &mut Criterion) {
    let mut group = c.benchmark_group("observability");
    let session = Session::new();

    // No telemetry
    let context = ResilienceContext::new(Clock::new_frozen());
    let service = (
        Retry::layer("bench", &context)
            .clone_input()
            .base_delay(Duration::ZERO)
            .recovery_with(|_, _| RecoveryInfo::retry()),
        Execute::new(|v: Input| async move { Output::from(v) }),
    )
        .into_service();
    let operation = session.operation("retry-no-telemetry");
    group.bench_function("retry-no-telemetry", |b| {
        b.iter_custom(|iters| {
            let _span = operation.measure_thread().iterations(iters);
            time_sample(iters, || block_on(service.execute(Input)))
        });
    });

    // Events that a processor reads
    let sink = Sink::builder("bench")
        .clock(SimpleClock::new_frozen())
        .processors(vec![Arc::new(ReadAll(RedactionEngine::builder().build()))])
        .build();
    let context = ResilienceContext::new(Clock::new_frozen()).observed(sink);
    let service = (
        Retry::layer("bench", &context)
            .clone_input()
            .base_delay(Duration::ZERO)
            .recovery_with(|_, _| RecoveryInfo::retry()),
        Execute::new(|v: Input| async move { Output::from(v) }),
    )
        .into_service();
    let operation = session.operation("retry-observed");
    group.bench_function("retry-observed", |b| {
        b.iter_custom(|iters| {
            let _span = operation.measure_thread().iterations(iters);
            time_sample(iters, || block_on(service.execute(Input)))
        });
    });

    group.finish();
}

criterion_group!(benches, entry);
criterion_main!(benches);

#[derive(Debug, Clone)]
struct Input;

#[derive(Debug, Clone)]
struct Output;

impl From<Input> for Output {
    fn from(_input: Input) -> Self {
        Self
    }
}

/// Reads each field of every event, and keeps nothing. Thus the measurements do not include the work
/// of keeping the events.
struct ReadAll(RedactionEngine);

impl EventProcessor for ReadAll {
    fn is_interested(&self, _: &EventDescription) -> bool {
        true
    }

    fn process(&self, event: &EventView<'_>) {
        let _ = event.visit_fields(&mut |_: &FieldDescriptor, value: &FieldValueFn<'_>| {
            black_box(value(&self.0));
            ControlFlow::Continue(())
        });
    }

    fn flush(&self) -> Result<(), FlushError> {
        Ok(())
    }
}
