// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use std::ops::ControlFlow;

use observed::FlushError;
use observed::metadata::EventDescription;
use observed::processing::{EventProcessor, EventView, Interest};
use observed_destination_core::FlushableMetricsProvider;
use smallvec::SmallVec;

use crate::instrument_cache::InstrumentCache;

const DEFAULT_METER_NAME: &str = "observed_meter";

/// An [`EventProcessor`] that dispatches events as metric recordings through `OTel`.
///
/// Instruments are created lazily on first use and cached in a table that all
/// threads share. A recording finds its instrument without a lock and without
/// thread-local storage, so it also works in a thread-local destructor while
/// its thread exits.
///
/// It wants exactly the events that carry a metric and are not disabled.
/// [`interest`](EventProcessor::interest) therefore answers
/// [`Interest::Always`] for these event types and [`Interest::Never`] for all
/// others.
///
/// Retains a full [`FlushableMetricsProvider`] independently of its instrument
/// cache. [`flush`](Self::flush) delegates to the provider's `force_flush`, and
/// [`Drop`] flushes best-effort before releasing the provider and cached
/// instruments. It does not shut down a provider retained by another consumer.
/// Terminal cleanup follows the provider's own ownership and drop semantics.
///
/// Drain producers and call [`EventProcessor::flush`] while exporter/runtime
/// resources are still available to surface errors. Drop-based flushing is a
/// fallback; it cannot report failures or cover measurements recorded afterward.
pub struct MetricEventProcessor {
    instruments: InstrumentCache,
    // Rust drops fields in declaration order; retain the provider through cache cleanup.
    provider: Box<dyn FlushableMetricsProvider>,
    redaction_engine: data_privacy::RedactionEngine,
}

impl MetricEventProcessor {
    /// Creates a metric processor that retains and flushes the given provider.
    ///
    /// Works with [`SdkMeterProvider`](opentelemetry_sdk::metrics::SdkMeterProvider)
    /// and other providers implementing [`FlushableMetricsProvider`].
    /// All meters and instruments are obtained from this provider; releasing the
    /// cache is not a request to shut down the pipeline.
    #[must_use]
    pub fn new(
        provider: impl FlushableMetricsProvider + 'static,
        redaction_engine: data_privacy::RedactionEngine,
        scope_override: Option<opentelemetry::InstrumentationScope>,
    ) -> Self {
        let meter = match scope_override {
            Some(s) => provider.meter_with_scope(s),
            None => provider.meter(DEFAULT_METER_NAME),
        };

        Self {
            instruments: InstrumentCache::new(meter),
            provider: Box::new(provider),
            redaction_engine,
        }
    }
}

impl Drop for MetricEventProcessor {
    fn drop(&mut self) {
        let _ = self.provider.force_flush();
    }
}

impl std::fmt::Debug for MetricEventProcessor {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MetricEventProcessor").finish_non_exhaustive()
    }
}

impl EventProcessor for MetricEventProcessor {
    fn is_interested(&self, description: &EventDescription) -> bool {
        !description.is_disabled() && description.contains_metrics()
    }

    fn answers_interest(&self) -> bool {
        true
    }

    fn interest(&self, description: &EventDescription) -> Interest {
        // The answer depends only on the description, so it never changes.
        if self.is_interested(description) {
            Interest::Always
        } else {
            Interest::Never
        }
    }

    fn process(&self, event: &EventView<'_>) {
        // Events typically carry few instruments; reserve stack space to avoid heap alloc in the common case.
        const EXPECTED_FIELD_METRICS_COUNT: usize = 4;
        // Field and enrichment dimensions of one record share this list. Services attach about ten process
        // dimensions to every record as enrichment, so 8 entries spilled to the heap on every such record.
        // 16 entries take 16 `KeyValue`s (56 bytes each with opentelemetry 0.33) of stack while `process` runs.
        const EXPECTED_DIMENSIONS_COUNT: usize = 16;

        let engine = &self.redaction_engine;
        let description = event.description();
        let event_metric = description.metric();
        let mut field_metrics: SmallVec<[(observed::metadata::MetricDescription, f64); EXPECTED_FIELD_METRICS_COUNT]> = SmallVec::new();
        let mut dimensions: SmallVec<[opentelemetry::KeyValue; EXPECTED_DIMENSIONS_COUNT]> = SmallVec::new();

        // Visit event fields once, collecting metric values and shared dimensions.
        let _ = event.visit_fields(&mut |desc, get_value| {
            if let Some(metric) = desc.metric() {
                if let Some(instrument) = metric.instrument_description() {
                    if let Some(number) = observed_utils::metric_number_of(&get_value(engine)) {
                        field_metrics.push((*instrument, number));
                    }
                } else {
                    let value = get_value(engine);
                    dimensions.push(opentelemetry::KeyValue::new(
                        opentelemetry::Key::from(metric.key()),
                        observed_utils::otel_value_of(value),
                    ));
                }
            }

            ControlFlow::Continue(())
        });

        if field_metrics.is_empty() && event_metric.is_none() {
            return;
        }

        // Visit enrichments once, collecting any that opted in as metric
        // dimensions via `#[dimension]`.
        let _ = event.visit_enrichments(&mut |desc, get_value| {
            if let Some(metric) = desc.metric() {
                let value = get_value(engine);
                dimensions.push(opentelemetry::KeyValue::new(
                    opentelemetry::Key::from(metric.key()),
                    observed_utils::otel_value_of(value),
                ));
            }
            ControlFlow::Continue(())
        });

        for (metric, value) in field_metrics {
            self.instruments.record(&metric, value, &dimensions);
        }

        if let Some(metric) = event_metric {
            self.instruments.record(metric, 1.0, &dimensions);
        }
    }

    fn flush(&self) -> Result<(), FlushError> {
        self.provider.force_flush().map_err(|e| FlushError::new("otel-metrics", e))
    }
}
