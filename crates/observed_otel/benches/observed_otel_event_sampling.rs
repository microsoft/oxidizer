// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Overhead of event sampling.
//!
//! Each case emits one event to a processor that does nothing:
//!
//! - `no_sampler`: the processor gets the event directly.
//! - `probabilistic`: a sampler sends 10% of the events to the processor.
//! - `property_based`: a sampler reads the `status` field and sends the
//!   events with a server error status. The event has status 503, so the
//!   sampler sends it.
//! - `hold`: a sampler holds the event and drops the event that it held
//!   before.
//!
//! Run with:
//! `cargo bench -p observed_otel --bench observed_otel_event_sampling`.

use std::hint::black_box;

use criterion::{BenchmarkId, Criterion};
use observed::metadata::EventDescription;
use observed::processing::{EventProcessor, EventView};
use observed::{FlushError, Sink, Value, emit, event};
use observed_otel::sampling::{EventSampler, EventSamplingContext, SamplingBatch};
use observed_otel::{builder, processor_builder};
use performables::sync::mutex::Mutex;
use tick::SimpleClock;

const SAMPLER_GROUP: &str = "observed_otel_event_sampling/sampler";

/// Seed of the random numbers of the probabilistic sampler, so that each run
/// makes the same decisions.
const RANDOM_SEED: u64 = 7;

#[event("bench.request")]
#[info("Request")]
struct RequestCompleted {
    #[unredacted]
    status: i64,
}

/// Wants every event and does nothing with it.
struct NoopProcessor;

impl EventProcessor for NoopProcessor {
    fn is_interested(&self, _description: &EventDescription) -> bool {
        true
    }

    fn process(&self, event: &EventView<'_>) {
        black_box(event);
    }

    fn flush(&self) -> Result<(), FlushError> {
        Ok(())
    }
}

/// Sends 10% of the events.
struct TenPercent;

impl EventSampler for TenPercent {
    fn should_sample(&self, context: EventSamplingContext<'_>) -> SamplingBatch {
        if fastrand::f64() < 0.1 {
            SamplingBatch::one(context)
        } else {
            SamplingBatch::empty()
        }
    }
}

/// Sends only the events with a server error status.
struct ServerErrorsOnly;

impl EventSampler for ServerErrorsOnly {
    fn should_sample(&self, context: EventSamplingContext<'_>) -> SamplingBatch {
        match context.field_value("status") {
            Some(Value::I64(status)) if status >= 500 => SamplingBatch::one(context),
            _ => SamplingBatch::empty(),
        }
    }
}

/// Holds only the last event.
#[derive(Default)]
struct HoldLast(Mutex<SamplingBatch>);

impl EventSampler for HoldLast {
    fn should_sample(&self, context: EventSamplingContext<'_>) -> SamplingBatch {
        *self.0.lock() = SamplingBatch::one(context);
        SamplingBatch::empty()
    }
}

fn no_sampler() -> Sink {
    builder()
        .processor(NoopProcessor)
        .clock(SimpleClock::new_frozen())
        .build()
        .expect("a sink with processors and no destinations has nothing to set up that can fail")
}

fn probabilistic() -> Sink {
    fastrand::seed(RANDOM_SEED);
    builder()
        .sampled(TenPercent, processor_builder().processor(NoopProcessor))
        .clock(SimpleClock::new_frozen())
        .build()
        .expect("a sink with processors and no destinations has nothing to set up that can fail")
}

fn property_based() -> Sink {
    builder()
        .sampled(ServerErrorsOnly, processor_builder().processor(NoopProcessor))
        .clock(SimpleClock::new_frozen())
        .build()
        .expect("a sink with processors and no destinations has nothing to set up that can fail")
}

fn hold() -> Sink {
    builder()
        .sampled(HoldLast::default(), processor_builder().processor(NoopProcessor))
        .clock(SimpleClock::new_frozen())
        .build()
        .expect("a sink with processors and no destinations has nothing to set up that can fail")
}

#[metabench::benchmark(EMIT_ONE_EVENT, SAMPLER_GROUP, "emit_one_event")]
#[bench::no_sampler(Box::new(no_sampler()))]
#[bench::probabilistic(Box::new(probabilistic()))]
#[bench::property_based(Box::new(property_based()))]
#[bench::hold(Box::new(hold()))]
fn emit_one_event<S: std::borrow::Borrow<Sink>>(owned_input: S) -> ((), S) {
    {
        let sink = owned_input.borrow();
        emit!(sink, RequestCompleted { status: 503 });
    }
    ((), owned_input)
}

fn criterion_benchmarks(criterion: &mut Criterion) {
    let mut group = criterion.benchmark_group(SAMPLER_GROUP);
    for (case, sink) in [
        ("no_sampler", no_sampler()),
        ("probabilistic", probabilistic()),
        ("property_based", property_based()),
        ("hold", hold()),
    ] {
        group.bench_function(BenchmarkId::new(EMIT_ONE_EVENT.benchmark_name(), case), |bencher| {
            bencher.iter(|| emit_one_event(black_box(&sink)).0);
        });
    }
    group.finish();
}

metabench::main!(criterion = criterion_benchmarks, benchmarks = [EMIT_ONE_EVENT]);
