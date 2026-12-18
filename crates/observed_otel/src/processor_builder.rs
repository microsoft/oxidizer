// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use std::sync::Arc as StdArc;

use observed::processing::EventProcessor;
use observed_destination_core::{DestinationResult, IntoLogDestination, IntoMetricDestination, LogDestination, MetricDestination};
use opentelemetry_sdk::Resource;
use opentelemetry_sdk::logs::{LoggerProviderBuilder, SdkLoggerProvider};
use opentelemetry_sdk::metrics::{Aggregation, Instrument, InstrumentKind, MeterProviderBuilder, SdkMeterProvider, Stream};
use performables::arc::Arc;

use crate::redaction_policy::engine_from_layers;
use crate::sampling::LogSampler;
use crate::{DestinationOverlay, LogEventProcessor, MetricEventProcessor, RedactionPolicy};

/// Type-erased OpenTelemetry metric view shared across metric destinations.
type MetricView = StdArc<dyn Fn(&Instrument) -> Option<Stream> + Send + Sync + 'static>;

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
/// standard "give me an sink" path, use [`builder`](crate::builder()) instead.
pub fn processor_builder() -> ProcessorBuilder {
    ProcessorBuilder {
        processors: Vec::new(),
        log_destinations: Vec::new(),
        metric_destinations: Vec::new(),
        metric_views: Vec::new(),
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
/// companion methods ([`metric_view`](Self::metric_view),
/// [`redaction`](Self::redaction), [`resource`](Self::resource)) and/or
/// register raw processors via [`processor`](Self::processor) /
/// [`processors`](Self::processors).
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

    /// Adds a log destination.
    pub fn log(mut self, destination: impl Into<ErasedLogDestination>) -> Self {
        self.log_destinations.push(destination.into());
        self
    }

    /// Adds a metric destination.
    pub fn metric(mut self, destination: impl Into<ErasedMetricDestination>) -> Self {
        self.metric_destinations.push(destination.into());
        self
    }

    /// Adds an OpenTelemetry metric view applied to every registered metric
    /// destination's [`SdkMeterProvider`].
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
        self.metric_views.push(StdArc::new(view));
        self
    }

    /// Sets the sink-level baseline [`RedactionPolicy`].
    ///
    /// Each destination's [`RedactionEngine`](data_privacy::RedactionEngine)
    /// is built from this baseline plus the destination's own overlay (set
    /// via methods of [`crate::MetricDestinationExt`] / [`crate::LogDestinationExt`]
    /// extension traits). Overlay entries win on `DataClass` conflict; destinations
    /// without an overlay use an engine built from the baseline alone.
    ///
    /// Defaults to [`RedactionPolicy::new()`] (empty — every class falls
    /// through to the upstream default fallback redactor) when not set.
    pub fn redaction(mut self, redaction: RedactionPolicy) -> Self {
        self.redaction = Some(redaction);
        self
    }

    /// Sets the `OTel` [`Resource`] attached to the logger and meter providers
    /// assembled from the registered destinations.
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
    /// - **Meters**: use the per-destination scope set through
    ///   [`crate::MetricDestinationExt::with_scope`], passed to
    ///   `provider.meter_with_scope(...)`. Without an override, they use
    ///   the `observed_meter` instrumentation scope.
    ///
    /// # Errors
    ///
    /// Returns an error when destination setup fails, for example when a file
    /// cannot be opened or an ETW provider cannot be connected.
    pub fn build(self) -> DestinationResult<Vec<Arc<dyn EventProcessor>>> {
        Ok(self.build_with_providers()?.processors)
    }

    /// Assembles the processors alongside cloned handles to the `OTel`
    /// providers created for each registered log and metric destination.
    pub(crate) fn build_with_providers(self) -> DestinationResult<AssembledProcessors> {
        let Self {
            mut processors,
            log_destinations,
            metric_destinations,
            metric_views,
            redaction,
            resource,
        } = self;
        let assembled = assemble_processors(log_destinations, metric_destinations, &metric_views, redaction, resource.as_ref())?;
        processors.extend(assembled.processors);
        Ok(AssembledProcessors {
            processors,
            meter_providers: assembled.meter_providers,
            logger_providers: assembled.logger_providers,
        })
    }
}

/// Processors and destination-created `OTel` providers assembled by
/// [`ProcessorBuilder::build_with_providers`].
pub(crate) struct AssembledProcessors {
    pub(crate) processors: Vec<Arc<dyn EventProcessor>>,
    pub(crate) meter_providers: Vec<SdkMeterProvider>,
    pub(crate) logger_providers: Vec<SdkLoggerProvider>,
}

/// Assembles the `OTel`-backed event processors from the registered log and
/// metric destinations. Called from [`ProcessorBuilder::build_with_providers`].
fn assemble_processors(
    log_destinations: Vec<ErasedLogDestination>,
    metric_destinations: Vec<ErasedMetricDestination>,
    metric_views: &[MetricView],
    redaction: Option<RedactionPolicy>,
    resource: Option<&Resource>,
) -> DestinationResult<AssembledProcessors> {
    let baseline = redaction.unwrap_or_default();
    let mut processors: Vec<Arc<dyn EventProcessor>> = Vec::new();
    let mut logger_providers = Vec::with_capacity(log_destinations.len());
    let mut meter_providers = Vec::with_capacity(metric_destinations.len());

    // One `SdkLoggerProvider` + one `LogEventProcessor` per log
    // destination, so per-destination `Resource` / `RedactionPolicy`
    // overlays apply to exactly that destination.
    for dest in log_destinations {
        let dest_engine = engine_from_layers(&baseline, dest.redaction_overlay.as_ref());

        // `LoggerProviderBuilder::with_resource` is additive: each call
        // merges the provided resource with what's already set. Apply the
        // sink-level baseline first, then the destination's overlay
        // (overlay wins on key conflicts, via OTel's internal
        // `Resource::merge`).
        let mut builder = SdkLoggerProvider::builder();
        if let Some(r) = resource {
            builder = builder.with_resource(r.clone());
        }
        if let Some(r) = dest.resource_overlay {
            builder = builder.with_resource(r);
        }
        builder = (dest.apply)(builder)?;
        let provider = builder.build();
        logger_providers.push(provider.clone());

        processors.push(Arc::new(LogEventProcessor::new(provider, dest_engine, dest.sampler)).coerce::<dyn EventProcessor>(|arc| arc));
    }

    // Same per-destination treatment for metric destinations, plus
    // optional per-destination `InstrumentationScope` (set by the user via
    // `MetricDestinationExt::with_scope`).
    for dest in metric_destinations {
        let dest_engine = engine_from_layers(&baseline, dest.redaction_overlay.as_ref());

        let mut builder = SdkMeterProvider::builder();
        if let Some(r) = resource {
            builder = builder.with_resource(r.clone());
        }
        if let Some(r) = dest.resource_overlay {
            builder = builder.with_resource(r);
        }
        builder = (dest.apply)(builder)?;
        let caller_views = metric_views.to_vec();
        builder = builder.with_view(move |inst: &Instrument| {
            caller_views
                .iter()
                .find_map(|view| view(inst))
                .or_else(|| default_seconds_histogram_view(inst))
        });
        let provider = builder.build();
        meter_providers.push(provider.clone());

        processors
            .push(Arc::new(MetricEventProcessor::new(provider, dest_engine, dest.scope_override)).coerce::<dyn EventProcessor>(|arc| arc));
    }

    Ok(AssembledProcessors {
        processors,
        meter_providers,
        logger_providers,
    })
}

/// Type-erased log destination captured at insertion time.
pub struct ErasedLogDestination {
    resource_overlay: Option<Resource>,
    redaction_overlay: Option<RedactionPolicy>,
    sampler: Option<Box<dyn LogSampler>>,
    apply: Box<dyn FnOnce(LoggerProviderBuilder) -> DestinationResult<LoggerProviderBuilder>>,
}

impl std::fmt::Debug for ErasedLogDestination {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct(std::any::type_name::<Self>())
            .field("resource_overlay", &self.resource_overlay)
            .field("redaction_overlay", &self.redaction_overlay)
            .field("sampler", &self.sampler.is_some())
            .finish_non_exhaustive()
    }
}

impl<D: IntoLogDestination> From<DestinationOverlay<D>> for ErasedLogDestination {
    fn from(overlay: DestinationOverlay<D>) -> Self {
        let log_destination = overlay.inner.into_log_destination();
        Self {
            resource_overlay: overlay.resource,
            redaction_overlay: overlay.redaction,
            sampler: overlay.sampler,
            apply: Box::new(|builder| log_destination.register(builder)),
        }
    }
}

impl<T: IntoLogDestination> From<T> for ErasedLogDestination {
    fn from(destination: T) -> Self {
        let log_destination = destination.into_log_destination();
        Self {
            resource_overlay: None,
            // #[gamma::skip(option.none_to_some, tag = "equivalent", reason = "An empty overlay merges onto the baseline policy without changing it.")]
            redaction_overlay: None,
            sampler: None,
            apply: Box::new(|builder| log_destination.register(builder)),
        }
    }
}

/// Type-erased metric destination captured at insertion time.
pub struct ErasedMetricDestination {
    resource_overlay: Option<Resource>,
    redaction_overlay: Option<RedactionPolicy>,
    scope_override: Option<opentelemetry::InstrumentationScope>,
    apply: Box<dyn FnOnce(MeterProviderBuilder) -> DestinationResult<MeterProviderBuilder>>,
}

impl std::fmt::Debug for ErasedMetricDestination {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct(std::any::type_name::<Self>())
            .field("resource_overlay", &self.resource_overlay)
            .field("redaction_overlay", &self.redaction_overlay)
            .field("scope_override", &self.scope_override)
            .finish_non_exhaustive()
    }
}

impl<T: IntoMetricDestination> From<T> for ErasedMetricDestination {
    fn from(destination: T) -> Self {
        let metric_destination = destination.into_metric_destination();
        Self {
            resource_overlay: None,
            // #[gamma::skip(option.none_to_some, tag = "equivalent", reason = "An empty overlay merges onto the baseline policy without changing it.")]
            redaction_overlay: None,
            scope_override: None,
            apply: Box::new(|builder| metric_destination.register(builder)),
        }
    }
}

impl<D: IntoMetricDestination> From<DestinationOverlay<D>> for ErasedMetricDestination {
    fn from(overlay: DestinationOverlay<D>) -> Self {
        let metric_destination = overlay.inner.into_metric_destination();
        Self {
            resource_overlay: overlay.resource,
            redaction_overlay: overlay.redaction,
            scope_override: overlay.scope,
            apply: Box::new(|builder| metric_destination.register(builder)),
        }
    }
}
