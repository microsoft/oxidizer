// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

#![cfg_attr(all(coverage_nightly, test), feature(coverage_attribute))]
#![cfg_attr(docsrs, feature(doc_cfg))]
#![doc(html_logo_url = "https://media.githubusercontent.com/media/microsoft/oxidizer/refs/heads/main/crates/observed_tracing/logo.png")]
#![doc(
    html_favicon_url = "https://media.githubusercontent.com/media/microsoft/oxidizer/refs/heads/main/crates/observed_tracing/favicon.ico"
)]

//! Tracing bridge - redirects `tracing` log output through emit pipelines.
//!
//! [`EnrichedTracingBridge`] converts `tracing` events to
//! [`DynEvent`](observed::interop::DynEvent) instances and dispatches them
//! through [`emit_dyn_event`](observed::interop::emit_dyn_event). This means
//! tracing events carry the same enrichment context as `emit!()` events
//! (e.g. `request.id`, `tenant`) and route through the same sink pipelines.
//!
//! # Recommended: a complete subscriber
//!
//! When observed is the only tracing consumer, use
//! [`build_subscriber`](EnrichedTracingBridge::build_subscriber). It rejects
//! unwanted events before evaluating caller field expressions, avoiding their
//! computation as well as the bridge's recording, formatting and dispatch.
//!
//! ```
//! use observed_tracing::EnrichedTracingBridge;
//! # use observed::Sink;
//! # let sink = Sink::noop();
//!
//! let subscriber = EnrichedTracingBridge::new(&sink).build_subscriber();
//! tracing::subscriber::with_default(subscriber, || {
//!     tracing::info!(request_id = 42, "request received");
//! });
//! ```
//!
//! This is dynamic filtering, not zero-cost logging or a cached static level
//! filter. Each emission still checks the optional custom metadata predicate
//! and the sink's current interest. Accepted events pay for this admission in
//! addition to the normal downstream routing checks in observed.
//! [`Sink::is_interested`](observed::Sink::is_interested) aggregates its
//! processors' interest in the event description without constructing fields.
//! This independent probe does not sample the event or reserve recipients.
//! Normal emission makes its own sampling and interest decisions.
//!
//! # Advanced: independent consumers
//!
//! Use [`build`](EnrichedTracingBridge::build) when composing independent
//! consumers on a [`tracing_subscriber::registry()`]-compatible subscriber.
//! Rejection then skips only this bridge's recording, formatting and dispatch;
//! caller field expressions can still execute, even if every layer rejects the
//! event. Other layers can receive events this bridge rejects.
//!
//! The complete subscriber does not expose span lookup for composing span-aware
//! layers. Any compatible layers added to it remain subject to its
//! observed-based global gate; adding a layer does **not** make admission
//! independent. Choose the layered API for consumer composition.
//!
//! # Context and initialization
//!
//! Interest is rechecked for each emission so processor initialization and
//! changing predicates take effect without rebuilding the subscriber.
//! Spans remain enabled independently of event interest; the bridge does not
//! export spans or turn their fields into enrichment.
//!
//! # Privacy
//!
//! The bridge exports tracing messages and field values without redaction.
//! Tracing values carry no data class, so the redaction engine of a processor
//! does not change them. This also applies to values that a message
//! interpolates, such as `tracing::info!("token={token}")`.
//!
//! Treat each tracing event that reaches the bridge as trusted input. Do not
//! put secrets or personal data into these events. To export such data, emit
//! an observed event and classify the sensitive fields.
//!
//! # Known upstream bug
//!
//! A bug in `tracing-core` can cause a deadlock when a
//! [scoped](tracing::subscriber::set_default) subscriber of this bridge holds
//! the last [`Sink`](observed::Sink) clone and is dropped. This requires a
//! processor destructor that emits a tracing event, as OpenTelemetry SDK
//! providers do with the default `internal-logs` feature of
//! `opentelemetry_sdk`. A thread then waits forever, other threads can block in
//! `tracing`, and the process can fail to exit. See tracing issues
//! [#3269](https://github.com/tokio-rs/tracing/issues/3269) and
//! [#3644](https://github.com/tokio-rs/tracing/issues/3644).

#[cfg(test)]
testing_aids::init_tracing!();

pub use bridge::{EnrichedTracingBridge, EnrichedTracingBridgeLayer, TracingFilterFn};

mod bridge;
