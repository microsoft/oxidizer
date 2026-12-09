// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Callgrind benchmarks for the telemetry overhead of the retry middleware in
//! the `seatbelt` crate.
//!
//! Paired with `observability.rs`, which covers the same happy-path operations
//! under wall-clock measurement, comparing a retry pipeline without telemetry
//! with one whose events a processor reads. Each service is type-erased into a
//! `DynamicService` in the unmeasured `setup` step so the concrete (unnameable)
//! service type can be handed to the benchmark function. The dynamic dispatch
//! adds a constant per-call cost to every scenario, so it cancels out in the
//! no-telemetry-vs-telemetry delta that these benchmarks exist to surface.

#![allow(missing_docs, reason = "no need for API documentation on benchmark code")]
#![allow(
    clippy::needless_pass_by_value,
    reason = "gungraun benchmark inputs are passed and returned by value by the framework"
)]
#![cfg_attr(
    target_os = "linux",
    expect(
        clippy::exit,
        clippy::missing_docs_in_private_items,
        unused_qualifications,
        reason = "Triggered by Gungraun macro expansion. Upstream tracking issues are pending."
    )
)]

#[cfg(not(target_os = "linux"))]
fn main() {
    // Gungraun requires Valgrind, which is Linux-only.
}

#[cfg(target_os = "linux")]
mod linux {
    use std::hint::black_box;
    use std::ops::ControlFlow;
    use std::sync::Arc;
    use std::time::Duration;

    use data_privacy::RedactionEngine;
    use futures::executor::block_on;
    use gungraun::{library_benchmark, library_benchmark_group};
    use layered::{DynamicService, DynamicServiceExt, Execute, Service, Stack};
    use observed::metadata::{EventDescription, FieldDescriptor};
    use observed::processing::{EventProcessor, EventView, FieldValueFn};
    use observed::{FlushError, Sink};
    use seatbelt::retry::Retry;
    use seatbelt::{RecoveryInfo, ResilienceContext};
    use tick::{Clock, SimpleClock};

    #[derive(Debug, Clone)]
    pub(super) struct Input;

    #[derive(Debug, Clone)]
    pub(super) struct Output;

    impl From<Input> for Output {
        fn from(_input: Input) -> Self {
            Self
        }
    }

    /// Reads each field of every event, and keeps nothing. Thus the measurements do not include
    /// the work of keeping the events.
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

    // Builds a retry pipeline over the given context. The context selects whether
    // a processor reads the resilience events.
    fn retry_service(context: ResilienceContext<Input, Output>) -> DynamicService<Input, Output> {
        (
            Retry::layer("bench", &context)
                .clone_input()
                .base_delay(Duration::ZERO)
                .recovery_with(|_, _| RecoveryInfo::retry()),
            Execute::new(|v: Input| async move { Output::from(v) }),
        )
            .into_service()
            .into_dynamic()
    }

    // Baseline: retry with no telemetry sink configured.
    fn service_no_telemetry() -> DynamicService<Input, Output> {
        retry_service(ResilienceContext::new(Clock::new_frozen()))
    }

    // Retry emitting events that a processor reads and does not keep.
    fn service_observed() -> DynamicService<Input, Output> {
        let sink = Sink::builder("bench")
            .clock(SimpleClock::new_frozen())
            .processors(vec![Arc::new(ReadAll(RedactionEngine::builder().build()))])
            .build();
        retry_service(ResilienceContext::new(Clock::new_frozen()).observed(sink))
    }

    #[library_benchmark]
    #[bench::retry_no_telemetry(service_no_telemetry())]
    #[bench::retry_observed(service_observed())]
    fn execute(service: DynamicService<Input, Output>) -> DynamicService<Input, Output> {
        black_box(block_on(service.execute(black_box(Input))));
        service
    }

    library_benchmark_group!(
        name = observability;
        benchmarks = execute
    );
}

#[cfg(target_os = "linux")]
use gungraun::{Callgrind, LibraryBenchmarkConfig};
#[cfg(target_os = "linux")]
pub use linux::observability;

#[cfg(target_os = "linux")]
gungraun::main!(
    config = LibraryBenchmarkConfig::default()
        .tool(Callgrind::with_args(["--branch-sim=yes"]));
    library_benchmark_groups = observability
);
