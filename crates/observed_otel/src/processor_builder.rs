// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use data_privacy::RedactionEngine;
use observed::processing::EventProcessor;
use observed_destination_core::{DestinationResult, IntoLogDestination, IntoMetricDestination, LogDestination, MetricDestination};
use opentelemetry_sdk::Resource;
use opentelemetry_sdk::logs::{LoggerProviderBuilder, SdkLoggerProvider};
use opentelemetry_sdk::metrics::{MeterProviderBuilder, SdkMeterProvider};
use performables::arc::Arc;

use crate::redaction_policy::engine_from_layers;
use crate::sampling::{BuiltProcessor, EventSampler, SamplingProcessor};
use crate::{DestinationOverlay, LogEventProcessor, MetricEventProcessor, RedactionPolicy};

/// The arguments of one [`ProcessorBuilder::sampled`] call.
struct SampledPipeline {
    sampler: Box<dyn EventSampler>,
    pipeline: ProcessorBuilder,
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
        sampled_pipelines: Vec::new(),
        // #[gamma::skip(option.none_to_some, tag = "equivalent", reason = "Building resolves an absent baseline to the same empty default policy.")]
        redaction: None,
        resource: None,
    }
}

/// Creates a [`ProcessorBuilder`] with one log destination.
///
/// Use it for the pipeline passed to
/// [`Builder::sampled`](crate::Builder::sampled).
pub fn log(destination: impl Into<ErasedLogDestination>) -> ProcessorBuilder {
    processor_builder().log(destination)
}

/// Creates a [`ProcessorBuilder`] with one metric destination.
///
/// Use it for the pipeline passed to
/// [`Builder::sampled`](crate::Builder::sampled).
pub fn metric(destination: impl Into<ErasedMetricDestination>) -> ProcessorBuilder {
    processor_builder().metric(destination)
}

/// Creates a [`ProcessorBuilder`] with `pipeline`, whose destinations and
/// processors get an event only if `sampler` decides to send it.
///
/// Use it to put one sampler inside the pipeline of another.
pub fn sampled(sampler: impl EventSampler, pipeline: ProcessorBuilder) -> ProcessorBuilder {
    processor_builder().sampled(sampler, pipeline)
}

/// Builds a `Vec<Arc<dyn EventProcessor>>` from log/metric destinations and
/// optional raw processors. Does **not** carry sink-level knobs (`id`,
/// `isolated_enrichment`) — those live on [`crate::Builder`].
///
/// Configure via [`log`](Self::log) / [`metric`](Self::metric) plus their
/// companion methods ([`redaction`](Self::redaction),
/// [`resource`](Self::resource)), register raw processors via
/// [`processor`](Self::processor) / [`processors`](Self::processors), and/or
/// add a pipeline with an event sampler via [`sampled`](Self::sampled).
///
/// Terminate with [`build`](Self::build), which returns a
/// [`DestinationResult<Vec<Arc<dyn EventProcessor>>>`] because destination
/// setup (opening a file, connecting an ETW provider, etc.) can fail.
#[must_use]
pub struct ProcessorBuilder {
    processors: Vec<Arc<dyn EventProcessor>>,
    log_destinations: Vec<ErasedLogDestination>,
    metric_destinations: Vec<ErasedMetricDestination>,
    sampled_pipelines: Vec<SampledPipeline>,
    redaction: Option<RedactionPolicy>,
    resource: Option<Resource>,
}

impl std::fmt::Debug for ProcessorBuilder {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ProcessorBuilder")
            .field("processors", &self.processors.len())
            .field("log_destinations", &self.log_destinations.len())
            .field("metric_destinations", &self.metric_destinations.len())
            .field("sampled_pipelines", &self.sampled_pipelines.len())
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

    /// Adds `pipeline`, whose destinations and processors get an event only if
    /// `sampler` decides to send it. Each call adds a separate sampler.
    ///
    /// The other destinations and processors of this builder get every event.
    /// `pipeline` uses this builder's redaction policy and resource, together
    /// with any that it sets itself. For a data class or resource key that both
    /// set, the setting of `pipeline` is used.
    pub fn sampled(mut self, sampler: impl EventSampler, pipeline: Self) -> Self {
        self.sampled_pipelines.push(SampledPipeline {
            sampler: Box::new(sampler),
            pipeline,
        });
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
    ///
    /// When this builder is passed to [`sampled`](Self::sampled), this policy
    /// is added to the policy of the builder that it is passed to. For a data
    /// class that both policies set, the redactor from this policy is used.
    /// When not set, this builder uses that policy.
    pub fn redaction(mut self, redaction: RedactionPolicy) -> Self {
        self.redaction = Some(redaction);
        self
    }

    /// Sets the `OTel` [`Resource`] attached to the logger and meter providers
    /// assembled from the registered destinations.
    ///
    /// When this builder is passed to [`sampled`](Self::sampled), this
    /// resource is added to the resource of the builder that it is passed to.
    /// For a key that both resources set, the value from this resource is used.
    pub fn resource(mut self, resource: Resource) -> Self {
        self.resource = Some(resource);
        self
    }

    /// Assembles the `OTel` providers from any registered destinations, wraps
    /// them in the corresponding processors, and returns the full processor
    /// list (raw processors first, then destination-derived ones, then one
    /// processor per [`sampled`](Self::sampled) call).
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
        let (processors, _) = self.build_processors(None, &[])?;
        Ok(processors.into_iter().map(BuiltProcessor::into_processor).collect())
    }

    /// Builds the processors on top of the settings of the builders that this
    /// one is passed to: `parent_redaction` is their redaction policy and
    /// `parent_resources` are their resources, outermost first. This builder's
    /// own redaction policy and resource are added to them. For a data class
    /// or resource key that both set, this builder's setting is used.
    ///
    /// Also returns the engine of the resulting redaction policy.
    fn build_processors(
        self,
        parent_redaction: Option<&RedactionPolicy>,
        parent_resources: &[Resource],
    ) -> DestinationResult<(Vec<BuiltProcessor>, RedactionEngine)> {
        let Self {
            processors,
            log_destinations,
            metric_destinations,
            sampled_pipelines,
            redaction,
            resource,
        } = self;
        let redaction = match (parent_redaction, redaction) {
            (Some(parent), Some(own)) => Some(parent.merge(&own)),
            (Some(parent), None) => Some(parent.clone()),
            (None, own) => own,
        };
        let resources: Vec<Resource> = parent_resources.iter().cloned().chain(resource).collect();
        let dest_processors = assemble_processors(log_destinations, metric_destinations, redaction.clone(), &resources)?;
        let raw_processors = processors.into_iter().map(|processor| BuiltProcessor::Plain(processor, None));
        let mut processors: Vec<_> = raw_processors.chain(dest_processors).collect();
        for SampledPipeline { sampler, pipeline } in sampled_pipelines {
            let (pipeline_processors, engine) = pipeline.build_processors(redaction.as_ref(), &resources)?;
            let processor = SamplingProcessor::new(sampler, pipeline_processors, engine);
            processors.push(BuiltProcessor::Sampling(processor));
        }
        Ok((processors, redaction.unwrap_or_default().build()))
    }
}

/// Assembles the `OTel`-backed event processors from the registered log and
/// metric destinations. Called from [`ProcessorBuilder::build_processors`].
fn assemble_processors(
    log_destinations: Vec<ErasedLogDestination>,
    metric_destinations: Vec<ErasedMetricDestination>,
    redaction: Option<RedactionPolicy>,
    resources: &[Resource],
) -> DestinationResult<Vec<BuiltProcessor>> {
    let baseline = redaction.unwrap_or_default();
    let mut processors: Vec<BuiltProcessor> = Vec::new();

    // One `SdkLoggerProvider` + one `LogEventProcessor` per log
    // destination, so per-destination `Resource` / `RedactionPolicy`
    // overlays apply to exactly that destination.
    for dest in log_destinations {
        let dest_engine = engine_from_layers(&baseline, dest.redaction_overlay.as_ref());

        // `LoggerProviderBuilder::with_resource` is additive: each call
        // merges the provided resource with what's already set. Apply the
        // builders' resources first, outermost first, then the destination's
        // overlay. For a key set more than once, OTel's internal
        // `Resource::merge` keeps the value from the last call.
        let mut builder = SdkLoggerProvider::builder();
        for r in resources {
            builder = builder.with_resource(r.clone());
        }
        if let Some(r) = dest.resource_overlay {
            builder = builder.with_resource(r);
        }
        builder = (dest.apply)(builder)?;
        let provider = builder.build();

        let own_engine = dest.redaction_overlay.is_some().then(|| dest_engine.clone());
        let processor = Arc::new(LogEventProcessor::new(provider, dest_engine)).coerce::<dyn EventProcessor>(|arc| arc);
        processors.push(BuiltProcessor::Plain(processor, own_engine));
    }

    // Same per-destination treatment for metric destinations, plus
    // optional per-destination `InstrumentationScope` (set by the user via
    // `MetricDestinationExt::with_scope`).
    for dest in metric_destinations {
        let dest_engine = engine_from_layers(&baseline, dest.redaction_overlay.as_ref());

        let mut builder = SdkMeterProvider::builder();
        for r in resources {
            builder = builder.with_resource(r.clone());
        }
        if let Some(r) = dest.resource_overlay {
            builder = builder.with_resource(r);
        }
        builder = (dest.apply)(builder)?;
        let provider = builder.build();

        let own_engine = dest.redaction_overlay.is_some().then(|| dest_engine.clone());
        let processor =
            Arc::new(MetricEventProcessor::new(provider, dest_engine, dest.scope_override)).coerce::<dyn EventProcessor>(|arc| arc);
        processors.push(BuiltProcessor::Plain(processor, own_engine));
    }

    Ok(processors)
}

/// Type-erased log destination captured at insertion time.
pub struct ErasedLogDestination {
    resource_overlay: Option<Resource>,
    redaction_overlay: Option<RedactionPolicy>,
    apply: Box<dyn FnOnce(LoggerProviderBuilder) -> DestinationResult<LoggerProviderBuilder>>,
}

impl std::fmt::Debug for ErasedLogDestination {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct(std::any::type_name::<Self>())
            .field("resource_overlay", &self.resource_overlay)
            .field("redaction_overlay", &self.redaction_overlay)
            .finish_non_exhaustive()
    }
}

impl<D: IntoLogDestination> From<DestinationOverlay<D>> for ErasedLogDestination {
    fn from(overlay: DestinationOverlay<D>) -> Self {
        let log_destination = overlay.inner.into_log_destination();
        Self {
            resource_overlay: overlay.resource,
            redaction_overlay: overlay.redaction,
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
