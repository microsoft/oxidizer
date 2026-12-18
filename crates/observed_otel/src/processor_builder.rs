// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use observed::processing::EventProcessor;
use observed_destination_core::{DestinationResult, IntoLogDestination, IntoMetricDestination, LogDestination, MetricDestination};
use opentelemetry_sdk::Resource;
use opentelemetry_sdk::logs::{LoggerProviderBuilder, SdkLoggerProvider};
use opentelemetry_sdk::metrics::{Aggregation, Instrument, InstrumentKind, MeterProviderBuilder, SdkMeterProvider, Stream};
use performables::arc::Arc;

use crate::sampling::LogSampler;
use crate::{IntoInstrumentationScope, LogEventProcessor, MetricEventProcessor, RedactionPolicy};

/// Type-erased OpenTelemetry metric view registered on the assembled
/// [`SdkMeterProvider`].
type MetricView = Box<dyn Fn(&Instrument) -> Option<Stream> + Send + Sync + 'static>;

/// Default explicit bucket boundaries (in seconds) applied to histogram
/// instruments with unit `"s"`, following the OpenTelemetry HTTP semantic
/// conventions.
const DEFAULT_SECONDS_HISTOGRAM_BOUNDARIES: &[f64] = &[0.005, 0.01, 0.025, 0.05, 0.075, 0.1, 0.25, 0.5, 0.75, 1.0, 2.5, 5.0, 7.5, 10.0];

fn default_seconds_histogram_view(inst: &Instrument) -> Option<Stream> {
    if inst.kind() == InstrumentKind::Histogram && inst.unit() == "s" {
        Stream::builder()
            .with_aggregation(Aggregation::ExplicitBucketHistogram {
                boundaries: DEFAULT_SECONDS_HISTOGRAM_BOUNDARIES.to_vec(),
                record_min_max: true,
            })
            .build()
            .ok()
    } else {
        None
    }
}

/// Creates a [`ProcessorBuilder`] for the pipeline-only path.
///
/// Use this when the resulting processor list is wired into something other
/// than a freshly-built [`Sink`](observed::Sink) — e.g., a deferred-init harness. For the
/// standard "give me a sink" path, use [`builder`](crate::builder()) instead.
pub fn processor_builder() -> ProcessorBuilder {
    ProcessorBuilder {
        processors: Vec::new(),
        log_destinations: Vec::new(),
        metric_destinations: Vec::new(),
        metric_views: Vec::new(),
        metric_scope: None,
        log_sampler: None,
        // #[gamma::skip(option.none_to_some, tag = "equivalent", reason = "Building resolves an absent baseline to the same empty default policy.")]
        redaction: None,
        resource: None,
    }
}

/// Builds a `Vec<Arc<dyn EventProcessor>>` from log/metric destinations and
/// optional raw processors. Does **not** carry sink-level knobs (`id`,
/// `isolated_enrichment`) — those live on [`crate::Builder`].
///
/// Configure via [`log`](Self::log) / [`metric`](Self::metric) plus their
/// companion methods ([`log_sampler`](Self::log_sampler),
/// [`metric_scope`](Self::metric_scope), [`metric_view`](Self::metric_view),
/// [`redaction`](Self::redaction), [`resource`](Self::resource)) and/or
/// register raw processors via [`processor`](Self::processor) /
/// [`processors`](Self::processors).
///
/// All registered log destinations share a single [`SdkLoggerProvider`] and
/// [`LogEventProcessor`]; all registered metric destinations share a single
/// [`SdkMeterProvider`] and [`MetricEventProcessor`]. To isolate resources,
/// redaction policies, scopes, or samplers across destinations, build separate
/// sinks and compose them with [`observed::Sink::composite`].
///
/// Terminate with [`build`](Self::build), which returns a
/// [`DestinationResult<Vec<Arc<dyn EventProcessor>>>`] because destination
/// setup (opening a file, connecting an ETW provider, etc.) can fail.
#[must_use]
pub struct ProcessorBuilder {
    processors: Vec<Arc<dyn EventProcessor>>,
    log_destinations: Vec<ErasedLogDestination>,
    metric_destinations: Vec<ErasedMetricDestination>,
    metric_views: Vec<MetricView>,
    metric_scope: Option<opentelemetry::InstrumentationScope>,
    log_sampler: Option<Box<dyn LogSampler>>,
    redaction: Option<RedactionPolicy>,
    resource: Option<Resource>,
}

impl std::fmt::Debug for ProcessorBuilder {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ProcessorBuilder")
            .field("processors", &self.processors.len())
            .field("log_destinations", &self.log_destinations.len())
            .field("metric_destinations", &self.metric_destinations.len())
            .field("metric_views", &self.metric_views.len())
            .field("metric_scope", &self.metric_scope)
            .field("log_sampler", &self.log_sampler.is_some())
            .finish_non_exhaustive()
    }
}

impl ProcessorBuilder {
    /// Adds a raw processor. Included in the output of [`build`](Self::build)
    /// alongside any destination-derived processors.
    pub fn processor(mut self, processor: impl EventProcessor + 'static) -> Self {
        self.processors.push(Arc::new(processor).coerce::<dyn EventProcessor>(|arc| arc));
        self
    }

    /// Adds multiple raw processors. Included in the output of
    /// [`build`](Self::build) alongside any destination-derived processors.
    pub fn processors(mut self, processors: impl IntoIterator<Item = impl Into<Arc<dyn EventProcessor>>>) -> Self {
        self.processors.extend(processors.into_iter().map(Into::into));
        self
    }

    /// Adds a log destination to the sink's shared [`SdkLoggerProvider`].
    pub fn log(mut self, destination: impl Into<ErasedLogDestination>) -> Self {
        self.log_destinations.push(destination.into());
        self
    }

    /// Sets the [`LogSampler`] applied to enriched and redacted log records
    /// before they are emitted to the sink's [`SdkLoggerProvider`].
    ///
    /// Calling `log_sampler` again replaces the previous sampler; samplers are
    /// never chained. Ignored when no log destinations are registered.
    pub fn log_sampler(mut self, sampler: impl LogSampler) -> Self {
        self.log_sampler = Some(Box::new(sampler));
        self
    }

    /// Adds a metric destination to the sink's shared [`SdkMeterProvider`].
    pub fn metric(mut self, destination: impl Into<ErasedMetricDestination>) -> Self {
        self.metric_destinations.push(destination.into());
        self
    }

    /// Sets the `OTel` [`opentelemetry::InstrumentationScope`] used by the
    /// sink's [`MetricEventProcessor`].
    ///
    /// Forwarded to [`opentelemetry::metrics::MeterProvider::meter_with_scope`]
    /// when the meter is constructed at [`build`](Self::build) time. Calling
    /// `metric_scope` again replaces the previous scope. Without an override,
    /// the processor uses the `observed_meter` instrumentation scope.
    pub fn metric_scope(mut self, scope: impl IntoInstrumentationScope) -> Self {
        self.metric_scope = Some(scope.into_instrumentation_scope());
        self
    }

    /// Adds an OpenTelemetry metric view applied to the assembled
    /// [`SdkMeterProvider`].
    ///
    /// Views are evaluated in registration order (first matching view wins,
    /// with each callback invoked at most once per instrument). By default,
    /// `observed_otel` also applies a fallback view with the OpenTelemetry
    /// HTTP semantic convention bucket boundaries
    /// (`[0.005, 0.01, 0.025, 0.05, 0.075, 0.1, 0.25, 0.5, 0.75, 1.0, 2.5, 5.0, 7.5, 10.0]`)
    /// to any [`InstrumentKind::Histogram`] instrument with unit `"s"` when no
    /// caller-registered view matches.
    ///
    /// # Per-instrument boundary advice
    ///
    /// Because [`opentelemetry_sdk::metrics::Instrument`] does not expose
    /// per-instrument histogram boundary advice, the default `"s"` fallback
    /// view overrides explicit boundaries set on individual `"s"` histograms
    /// (such as `#[histogram(..., boundaries = ...)]` or
    /// `HistogramBuilder::with_boundaries`). To use custom boundaries for a
    /// specific `"s"` histogram, register a matching view via `metric_view`.
    pub fn metric_view<T>(mut self, view: T) -> Self
    where
        T: Fn(&Instrument) -> Option<Stream> + Send + Sync + 'static,
    {
        self.metric_views.push(Box::new(view));
        self
    }

    /// Sets the sink's [`RedactionPolicy`].
    ///
    /// Defaults to [`RedactionPolicy::new()`] (empty — every class falls
    /// through to the upstream default fallback redactor) when not set.
    pub fn redaction(mut self, redaction: RedactionPolicy) -> Self {
        self.redaction = Some(redaction);
        self
    }

    /// Sets the `OTel` [`Resource`] attached to the assembled logger and meter
    /// providers.
    pub fn resource(mut self, resource: Resource) -> Self {
        self.resource = Some(resource);
        self
    }

    /// Assembles the `OTel` providers from any registered destinations, wraps
    /// them in the corresponding processors, and returns the full processor
    /// list (raw processors first, then destination-derived ones).
    ///
    /// Each assembled processor owns its provider. [`EventProcessor::flush`]
    /// sends buffered telemetry without shutting the provider down.
    /// See [`LogEventProcessor`] and [`MetricEventProcessor`] for shutdown behavior.
    ///
    /// # Instrumentation scope
    ///
    /// - **Loggers**: always use the `observed_logger` instrumentation scope.
    /// - **Meters**: use the scope set through [`metric_scope`](Self::metric_scope),
    ///   passed to `provider.meter_with_scope(...)`. Without an override, they
    ///   use the `observed_meter` instrumentation scope.
    ///
    /// # Errors
    ///
    /// Returns an error when destination setup fails, for example when a file
    /// cannot be opened or an ETW provider cannot be connected.
    pub fn build(self) -> DestinationResult<Vec<Arc<dyn EventProcessor>>> {
        Ok(self.build_with_providers()?.processors)
    }

    /// Assembles the processors alongside cloned handles to the `OTel`
    /// providers created for registered log and metric destinations.
    pub(crate) fn build_with_providers(self) -> DestinationResult<AssembledProcessors> {
        let Self {
            mut processors,
            log_destinations,
            metric_destinations,
            metric_views,
            metric_scope,
            log_sampler,
            redaction,
            resource,
        } = self;
        let baseline = redaction.unwrap_or_default();

        let logger_provider = if log_destinations.is_empty() {
            None
        } else {
            let mut builder = SdkLoggerProvider::builder();
            if let Some(r) = resource.as_ref() {
                builder = builder.with_resource(r.clone());
            }
            for dest in log_destinations {
                builder = (dest.apply)(builder)?;
            }
            let provider = builder.build();
            processors.push(
                Arc::new(LogEventProcessor::new(provider.clone(), baseline.build(), log_sampler)).coerce::<dyn EventProcessor>(|arc| arc),
            );
            Some(provider)
        };

        let meter_provider = if metric_destinations.is_empty() {
            None
        } else {
            let mut builder = SdkMeterProvider::builder();
            if let Some(r) = resource.as_ref() {
                builder = builder.with_resource(r.clone());
            }
            for dest in metric_destinations {
                builder = (dest.apply)(builder)?;
            }
            builder = builder.with_view(move |inst: &Instrument| {
                metric_views
                    .iter()
                    .find_map(|view| view(inst))
                    .or_else(|| default_seconds_histogram_view(inst))
            });
            let provider = builder.build();
            processors.push(
                Arc::new(MetricEventProcessor::new(provider.clone(), baseline.build(), metric_scope))
                    .coerce::<dyn EventProcessor>(|arc| arc),
            );
            Some(provider)
        };

        Ok(AssembledProcessors {
            processors,
            meter_provider,
            logger_provider,
        })
    }
}

/// Processors and destination-created `OTel` providers assembled by
/// [`ProcessorBuilder::build_with_providers`].
pub(crate) struct AssembledProcessors {
    pub(crate) processors: Vec<Arc<dyn EventProcessor>>,
    pub(crate) meter_provider: Option<SdkMeterProvider>,
    pub(crate) logger_provider: Option<SdkLoggerProvider>,
}

/// Type-erased log destination captured at insertion time.
pub struct ErasedLogDestination {
    apply: Box<dyn FnOnce(LoggerProviderBuilder) -> DestinationResult<LoggerProviderBuilder>>,
}

impl std::fmt::Debug for ErasedLogDestination {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct(std::any::type_name::<Self>()).finish_non_exhaustive()
    }
}

impl<T: IntoLogDestination> From<T> for ErasedLogDestination {
    fn from(destination: T) -> Self {
        let log_destination = destination.into_log_destination();
        Self {
            apply: Box::new(|builder| log_destination.register(builder)),
        }
    }
}

/// Type-erased metric destination captured at insertion time.
pub struct ErasedMetricDestination {
    apply: Box<dyn FnOnce(MeterProviderBuilder) -> DestinationResult<MeterProviderBuilder>>,
}

impl std::fmt::Debug for ErasedMetricDestination {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct(std::any::type_name::<Self>()).finish_non_exhaustive()
    }
}

impl<T: IntoMetricDestination> From<T> for ErasedMetricDestination {
    fn from(destination: T) -> Self {
        let metric_destination = destination.into_metric_destination();
        Self {
            apply: Box::new(|builder| metric_destination.register(builder)),
        }
    }
}
