<div align="center">
 <img src="https://media.githubusercontent.com/media/microsoft/oxidizer/refs/heads/main/crates/observed_otel/logo.png" alt="Observed Otel Logo" width="96">

# Observed Otel

[![crate.io](https://img.shields.io/crates/v/observed_otel.svg)](https://crates.io/crates/observed_otel)
[![docs.rs](https://docs.rs/observed_otel/badge.svg)](https://docs.rs/observed_otel)
[![MSRV](https://img.shields.io/crates/msrv/observed_otel)](https://crates.io/crates/observed_otel)
[![CI](https://github.com/microsoft/oxidizer/actions/workflows/anvil-pr.yml/badge.svg)](https://github.com/microsoft/oxidizer/actions/workflows/anvil-pr.yml)
[![Coverage](https://codecov.io/gh/microsoft/oxidizer/graph/badge.svg?token=FCUG0EL5TI)](https://codecov.io/gh/microsoft/oxidizer)
[![License](https://img.shields.io/badge/license-MIT-blue.svg)](https://github.com/microsoft/oxidizer/blob/main/LICENSE)
<a href="https://github.com/microsoft/oxidizer"><img src="https://raw.githubusercontent.com/microsoft/oxidizer/refs/heads/main/logo.svg" alt="This crate was developed as part of the Oxidizer project" width="20"></a>

</div>

## Observed Otel - Sink Pipeline Builders

This crate builds [`observed::Sink`][__link0] values and processor lists from log and metric destinations.
Destination implementations live in companion crates such as `observed_destination_stdout`.
Each sink gets its own `EventProcessor`s via the builder

### Quick start

Use [`observed_otel::builder`][__link1] to attach destinations and
produce an [`observed::Sink`][__link2]:

```rust
use observed_destination_stdout::{stdout_logs, stdout_metrics};

let sink = observed_otel::builder()
    .log(stdout_logs())
    .metric(stdout_metrics())
    .build()?;
// Call `.id(ID)` to set a stable identity for
// `enrich_for(ID, …)` targeting.

// ... run application, drain producers, then flush with `sink.flush()?`.
// Metric processor Drop also flushes best-effort before releasing ownership.
// Automatic log provider shutdown occurs after its last SDK handle is dropped.
```

To fan an event through multiple emitters in one `emit!`, build each
sink independently and compose them with [`observed::Sink::composite`][__link3].

Each sink owns its own enrichment slot; entries pushed on one sink
are not automatically visible on another.

### Custom meter providers

An embedding host can supply a full OpenTelemetry meter provider implementing
[`observed_destination_core::FlushableMetricsProvider`][__link4] to
[`MetricEventProcessor::new`][__link5]. The same processor handles event
metadata, metric dimensions, enrichment, and redaction regardless of the
provider. This supports providers that forward raw measurements to
another runtime without introducing an SDK aggregation pipeline in Rust.

The processor retains the provider independently of its instrument cache.
Sink flush delegates to the provider; processor Drop also flushes best-effort
before releasing its handle and cached instruments. This exports pending
metrics even if another provider clone is retained, without terminating a
pipeline that other consumers may still use. Final cleanup follows the
provider’s own ownership and Drop semantics.

Drain producers and explicitly flush while exporter/runtime resources are
still available to observe failures. Drop cannot report errors and cannot
cover measurements recorded after its flush. A forwarding provider controls
the sending side; the receiver must flush its own aggregation and exporters.

```rust
use data_privacy::RedactionEngine;
use observed::{emit, event};
use observed_otel::MetricEventProcessor;
use opentelemetry::InstrumentationScope;
use opentelemetry_sdk::metrics::SdkMeterProvider;

#[event("requests")]
#[counter]
struct Request;

// A forwarding provider can be supplied through the same contract.
let provider = SdkMeterProvider::builder().build();
let processor = MetricEventProcessor::new(
    provider,
    RedactionEngine::builder().build(),
    Some(InstrumentationScope::builder("hosted-library").build()),
);
let sink = observed_otel::builder().processor(processor).build()?;
emit!(sink, Request);
sink.flush()?; // Flushes the retained provider.
// Flushes best-effort and releases this sink's provider ownership.
drop(sink);
```

### Sampling

Sampling sends only some events to a destination, to reduce the volume of
telemetry. To sample, implement [`EventSampler`][__link6] and
add it with [`Builder::sampled`][__link7], together with a pipeline: a
[`ProcessorBuilder`][__link8] with the destinations and processors that the sampler
decides for. Build the pipeline with [`log`][__link9], [`metric`][__link10],
[`sampled`][__link11] or [`processor_builder`][__link12]. The
other destinations and processors of the sink get every event.

```rust
use observed::Severity;
use observed_destination_stdout::{stdout_logs, stdout_metrics};
use observed_otel::log;
use observed_otel::sampling::{EventSampler, EventSamplingContext, SamplingBatch};

/// Sends every warning and error, and 10% of the other events.
struct TenPercentBelowWarning;

impl EventSampler for TenPercentBelowWarning {
    fn should_sample(&self, context: EventSamplingContext<'_>) -> SamplingBatch {
        match context.event().severity() {
            Some(severity) if severity >= Severity::Warn => SamplingBatch::one(context),
            _ if fastrand::f64() < 0.1 => SamplingBatch::one(context),
            _ => SamplingBatch::empty(),
        }
    }
}

// The stdout log destination gets every warning and error, and 10% of the
// other events. The stdout metric destination gets every event.
let sink = observed_otel::builder()
    .sampled(TenPercentBelowWarning, log(stdout_logs()))
    .metric(stdout_metrics())
    .build()?;
```

Each `sampled` call adds a separate sampler. A metric destination in a
pipeline counts only the events that the pipeline’s sampler sends.

[`should_sample`][__link13] runs once for each
event that at least one of the destinations and processors in the pipeline
is interested in. It gets a [`sampling::EventSamplingContext`][__link14] with the
event and the values of its fields and enrichment entries by name. The
values are not redacted. It returns a [`sampling::SamplingBatch`][__link15] with the
events to send.

A sampler can also hold events and send them later, for example to send
debug events only if an error follows. See the “Holding events” section of
[`EventSampler`][__link16].

The pipeline uses the sink’s redaction policy and resource, together with
any that it sets itself. For a data class or resource key that both set,
the pipeline’s own setting is used.


<hr/>
<sub>
This crate was developed as part of <a href="https://github.com/microsoft/oxidizer">The Oxidizer Project</a>. Browse this crate's <a href="https://github.com/microsoft/oxidizer/tree/main/crates/observed_otel">source code</a>.
</sub>

 [__cargo_doc2readme_dependencies_info]: ggGmYW0CYXZlMC43LjNhdIQbPTp3K12xoq0biX-aGTYyb3AbSoAMzPxstf0bSr3SkQYGI9thYvRhcoQbHAxOklkU3Cwbii0aWChN5ycbLj5Vwm8H2robFslSXryabxFhZIOCaG9ic2VydmVkZjAuMzIuMoJ4GW9ic2VydmVkX2Rlc3RpbmF0aW9uX2NvcmVmMC4yOS42gm1vYnNlcnZlZF9vdGVsZTAuMS4y
 [__link0]: https://docs.rs/observed/0.32.2/observed/?search=Sink
 [__link1]: builder()
 [__link10]: metric()
 [__link11]: sampled()
 [__link12]: processor_builder()
 [__link13]: https://docs.rs/observed_otel/0.1.2/observed_otel/?search=sampling::EventSampler::should_sample
 [__link14]: https://docs.rs/observed_otel/0.1.2/observed_otel/?search=sampling::EventSamplingContext
 [__link15]: https://docs.rs/observed_otel/0.1.2/observed_otel/?search=sampling::SamplingBatch
 [__link16]: https://docs.rs/observed_otel/0.1.2/observed_otel/?search=sampling::EventSampler
 [__link2]: https://docs.rs/observed/0.32.2/observed/?search=Sink
 [__link3]: https://docs.rs/observed/0.32.2/observed/?search=Sink::composite
 [__link4]: https://docs.rs/observed_destination_core/0.29.6/observed_destination_core/?search=FlushableMetricsProvider
 [__link5]: https://docs.rs/observed_otel/0.1.2/observed_otel/?search=MetricEventProcessor::new
 [__link6]: https://docs.rs/observed_otel/0.1.2/observed_otel/?search=sampling::EventSampler
 [__link7]: https://docs.rs/observed_otel/0.1.2/observed_otel/?search=Builder::sampled
 [__link8]: https://docs.rs/observed_otel/0.1.2/observed_otel/?search=ProcessorBuilder
 [__link9]: log()
