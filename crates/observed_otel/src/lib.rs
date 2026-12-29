// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

#![cfg_attr(all(coverage_nightly, test), feature(coverage_attribute))]
#![doc(html_logo_url = "https://media.githubusercontent.com/media/microsoft/oxidizer/refs/heads/main/crates/observed_otel/logo.png")]
#![doc(html_favicon_url = "https://media.githubusercontent.com/media/microsoft/oxidizer/refs/heads/main/crates/observed_otel/favicon.ico")]
// TODO(doc-coverage): remove once `missing_docs` is promoted to [workspace.lints.rust].
#![deny(missing_docs)]

//! # Observed Otel - Sink Pipeline Builders
//!
//! This crate builds [`observed::Sink`] values and processor lists from log and metric destinations.
//! Destination implementations live in companion crates such as `observed_destination_stdout`.
//! Each sink gets its own `EventProcessor`s via the builder
//!
//! ## Quick start
//!
//! Use [`observed_otel::builder`](builder()) to attach destinations and
//! produce an [`observed::Sink`]:
//!
//! ```rust
//! # fn main() -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
//! use observed_destination_stdout::{stdout_logs, stdout_metrics};
//!
//! let sink = observed_otel::builder()
//!     .log(stdout_logs())
//!     .metric(stdout_metrics())
//!     .build()?;
//! // Call `.id(ID)` to set a stable identity for
//! // `enrich_for(ID, …)` targeting.
//!
//! // ... run application, drain producers, then flush with `sink.flush()?`.
//! // Metric processor Drop also flushes best-effort before releasing ownership.
//! // Automatic log provider shutdown occurs after its last SDK handle is dropped.
//! # Ok(())
//! # }
//! ```
//!
//! To fan an event through multiple emitters in one `emit!`, build each
//! sink independently and compose them with [`observed::Sink::composite`].
//!
//! Each sink owns its own enrichment slot; entries pushed on one sink
//! are not automatically visible on another.
//!
//! ## Custom meter providers
//!
//! An embedding host can supply a full OpenTelemetry meter provider implementing
//! [`observed_destination_core::FlushableMetricsProvider`] to
//! [`MetricEventProcessor::new`]. The same processor handles event
//! metadata, metric dimensions, enrichment, and redaction regardless of the
//! provider. This supports providers that forward raw measurements to
//! another runtime without introducing an SDK aggregation pipeline in Rust.
//!
//! The processor retains the provider independently of its instrument cache.
//! Sink flush delegates to the provider; processor Drop also flushes best-effort
//! before releasing its handle and cached instruments. This exports pending
//! metrics even if another provider clone is retained, without terminating a
//! pipeline that other consumers may still use. Final cleanup follows the
//! provider's own ownership and Drop semantics.
//!
//! Drain producers and explicitly flush while exporter/runtime resources are
//! still available to observe failures. Drop cannot report errors and cannot
//! cover measurements recorded after its flush. A forwarding provider controls
//! the sending side; the receiver must flush its own aggregation and exporters.
//!
//! ```
//! use data_privacy::RedactionEngine;
//! use observed::{emit, event};
//! use observed_otel::MetricEventProcessor;
//! use opentelemetry::InstrumentationScope;
//! use opentelemetry_sdk::metrics::SdkMeterProvider;
//!
//! #[event("requests")]
//! #[counter]
//! struct Request;
//!
//! # fn main() -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
//! // A forwarding provider can be supplied through the same contract.
//! let provider = SdkMeterProvider::builder().build();
//! let processor = MetricEventProcessor::new(
//!     provider,
//!     RedactionEngine::builder().build(),
//!     Some(InstrumentationScope::builder("hosted-library").build()),
//! );
//! let sink = observed_otel::builder().processor(processor).build()?;
//! emit!(sink, Request);
//! sink.flush()?; // Flushes the retained provider.
//! // Flushes best-effort and releases this sink's provider ownership.
//! drop(sink);
//! # Ok(())
//! # }
//! ```
//!
//! ## Sampling
//!
//! Sampling sends only some events to a destination, to reduce the volume of
//! telemetry. To sample, implement [`EventSampler`](sampling::EventSampler) and
//! add it with [`Builder::sampled`], together with a pipeline: a
//! [`ProcessorBuilder`] with the destinations and processors that the sampler
//! decides for. Build the pipeline with [`log`](log()), [`metric`](metric()),
//! [`sampled`](sampled()) or [`processor_builder`](processor_builder()). The
//! other destinations and processors of the sink get every event.
//!
//! ```rust
//! # fn main() -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
//! use observed::Severity;
//! use observed_destination_stdout::{stdout_logs, stdout_metrics};
//! use observed_otel::log;
//! use observed_otel::sampling::{EventSampler, EventSamplingContext, SamplingBatch};
//!
//! /// Sends every warning and error, and 10% of the other events.
//! struct TenPercentBelowWarning;
//!
//! impl EventSampler for TenPercentBelowWarning {
//!     fn should_sample(&self, context: EventSamplingContext<'_>) -> SamplingBatch {
//!         match context.event().severity() {
//!             Some(severity) if severity >= Severity::Warn => SamplingBatch::one(context),
//!             _ if fastrand::f64() < 0.1 => SamplingBatch::one(context),
//!             _ => SamplingBatch::empty(),
//!         }
//!     }
//! }
//!
//! // The stdout log destination gets every warning and error, and 10% of the
//! // other events. The stdout metric destination gets every event.
//! let sink = observed_otel::builder()
//!     .sampled(TenPercentBelowWarning, log(stdout_logs()))
//!     .metric(stdout_metrics())
//!     .build()?;
//! # Ok(())
//! # }
//! ```
//!
//! Each `sampled` call adds a separate sampler. A metric destination in a
//! pipeline counts only the events that the pipeline's sampler sends.
//!
//! [`should_sample`](sampling::EventSampler::should_sample) runs once for each
//! event that at least one of the destinations and processors in the pipeline
//! is interested in. It gets a [`sampling::EventSamplingContext`] with the
//! event and the values of its fields and enrichment entries by name. The
//! values are not redacted. It returns a [`sampling::SamplingBatch`] with the
//! events to send.
//!
//! A sampler can also hold events and send them later, for example to send
//! debug events only if an error follows. See the "Holding events" section of
//! [`EventSampler`](sampling::EventSampler).
//!
//! The pipeline uses the sink's redaction policy and resource, together with
//! any that it sets itself. For a data class or resource key that both set,
//! the pipeline's own setting is used.

mod builder;
mod destination_ext;
mod destination_overlay;
mod inst_scope_helpers;
mod instrument_cache;
mod log_event_processor;
mod metric_event_processor;
mod processor_builder;
mod redaction_policy;

pub mod sampling;

pub use builder::{Builder, builder};
pub use destination_ext::{LogDestinationExt, MetricDestinationExt};
pub use destination_overlay::DestinationOverlay;
pub use inst_scope_helpers::IntoInstrumentationScope;
pub use log_event_processor::LogEventProcessor;
pub use metric_event_processor::MetricEventProcessor;
pub use processor_builder::{ErasedLogDestination, ErasedMetricDestination, ProcessorBuilder, log, metric, processor_builder, sampled};
pub use redaction_policy::RedactionPolicy;
