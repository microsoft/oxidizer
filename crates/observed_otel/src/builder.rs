// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Destination-aware builder for an [`observed::Sink`].
//!
//! [`Builder`] wraps a [`ProcessorBuilder`] and adds sink-level knobs
//! (`id`, `isolated_enrichment`, `event_sampler`). Use when the goal is a
//! ready-to-use [`Sink`]. Construct via [`builder`].
//!
//! Internally, [`Builder::build`] runs [`ProcessorBuilder::build`] to get
//! the processor list, then constructs the [`Sink`] via
//! [`Sink::builder`]. Each per-destination processor owns its `OTel` provider
//! and flushes it on demand. See each processor's documentation for shutdown.

use observed::processing::EventProcessor;
use observed::{EventSampler, Sink, SinkId};
use observed_destination_core::DestinationResult;
use opentelemetry_sdk::Resource;
use opentelemetry_sdk::logs::SdkLoggerProvider;
use opentelemetry_sdk::metrics::{Instrument, SdkMeterProvider, Stream};
use performables::arc::Arc;
use tick::SimpleClock;

use crate::processor_builder::AssembledProcessors;
use crate::sampling::LogSampler;
use crate::{
    ErasedLogDestination, ErasedMetricDestination, IntoInstrumentationScope, ProcessorBuilder, RedactionPolicy, processor_builder,
};

/// The id of every sink built without [`Builder::id`].
const FALLBACK_SINK_ID: SinkId = SinkId::new("empty.service.name");

/// Creates a destination-aware [`Builder`] for an [`observed::Sink`].
pub fn builder() -> Builder {
    Builder {
        pipeline: processor_builder(),
        id: None,
        isolated_enrichment: false,
        clock: None,
        event_sampler: None,
    }
}

/// Destination-aware builder for an [`observed::Sink`].
///
/// Wraps a [`ProcessorBuilder`] and adds sink-level knobs ([`id`](Self::id),
/// [`isolated_enrichment`](Self::isolated_enrichment), and
/// [`event_sampler`](Self::event_sampler)). All
/// pipeline-configuration methods (`log`, `metric`, `processor`, `processors`,
/// `redaction`, `resource`) are forwarded to the inner pipeline builder.
///
/// The sink's optional [`SinkId`] is an identity token used by
/// `enrich_for(ID, …)` to target enrichments.
///
/// Severity filtering is **per-destination** (via each destination's
/// `.level(...)` method) or **per-event** (via the `disabled` attribute in
/// `#[event("...", disabled)]`) — there is no sink-wide severity knob.
///
/// Configure the timestamp source via [`clock`](Self::clock) (optional;
/// defaults to the system clock when unset), then terminate with `build`,
/// which returns a [`DestinationResult<Sink>`].
///
/// Use [`observed::Sink::composite`] to fan one `emit!` out to multiple
/// emitters.
#[must_use]
pub struct Builder {
    pipeline: ProcessorBuilder,
    id: Option<SinkId>,
    isolated_enrichment: bool,
    clock: Option<SimpleClock>,
    event_sampler: Option<Box<dyn EventSampler>>,
}

impl std::fmt::Debug for Builder {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct(std::any::type_name::<Self>())
            .field("pipeline", &self.pipeline)
            .field("id", &self.id)
            .field("isolated_enrichment", &self.isolated_enrichment)
            .finish_non_exhaustive()
    }
}

impl Builder {
    /// Sets the sink's [`SinkId`] — the identity token used by
    /// `enrich_for(ID, …)` to target this sink.
    ///
    /// Accepts either an [`SinkId`] (typically a `static` for use with
    /// `enrich_for`) or a `&'static str` (string literal). Sinks built without
    /// an id share one id, so `enrich_for` cannot select only one of them.
    pub fn id(mut self, id: impl Into<SinkId>) -> Self {
        self.id = Some(id.into());
        self
    }

    /// Configures the assembled sink to ignore untargeted (global)
    /// enrichments. Targeted entries (via `enrich_for(ID, …)`) still reach it.
    pub fn isolated_enrichment(mut self) -> Self {
        self.isolated_enrichment = true;
        self
    }

    /// Adds a raw processor (forwards to
    /// [`ProcessorBuilder::processor`](ProcessorBuilder::processor)).
    pub fn processor(mut self, processor: impl EventProcessor + 'static) -> Self {
        self.pipeline = self.pipeline.processor(processor);
        self
    }

    /// Adds multiple raw processors (forwards to
    /// [`ProcessorBuilder::processors`](ProcessorBuilder::processors)).
    pub fn processors(mut self, processors: impl IntoIterator<Item = impl Into<Arc<dyn EventProcessor>>>) -> Self {
        self.pipeline = self.pipeline.processors(processors);
        self
    }

    /// Adds a log destination (forwards to
    /// [`ProcessorBuilder::log`](ProcessorBuilder::log)).
    pub fn log(mut self, destination: impl Into<ErasedLogDestination> + 'static) -> Self {
        self.pipeline = self.pipeline.log(destination.into());
        self
    }

    /// Sets the [`LogSampler`] applied to log records before emission
    /// (forwards to [`ProcessorBuilder::log_sampler`](ProcessorBuilder::log_sampler)).
    pub fn log_sampler(mut self, sampler: impl LogSampler) -> Self {
        self.pipeline = self.pipeline.log_sampler(sampler);
        self
    }

    /// Adds a metric destination (forwards to
    /// [`ProcessorBuilder::metric`](ProcessorBuilder::metric)).
    pub fn metric(mut self, destination: impl Into<ErasedMetricDestination> + 'static) -> Self {
        self.pipeline = self.pipeline.metric(destination.into());
        self
    }

    /// Sets the `OTel` [`opentelemetry::InstrumentationScope`] used by the
    /// sink's [`MetricEventProcessor`](crate::MetricEventProcessor) (forwards
    /// to [`ProcessorBuilder::metric_scope`](ProcessorBuilder::metric_scope)).
    pub fn metric_scope(mut self, scope: impl IntoInstrumentationScope) -> Self {
        self.pipeline = self.pipeline.metric_scope(scope);
        self
    }

    /// Adds an OpenTelemetry metric view (forwards to
    /// [`ProcessorBuilder::metric_view`](ProcessorBuilder::metric_view)).
    pub fn metric_view<T>(mut self, view: T) -> Self
    where
        T: Fn(&Instrument) -> Option<Stream> + Send + Sync + 'static,
    {
        self.pipeline = self.pipeline.metric_view(view);
        self
    }

    /// Sets the sink's [`RedactionPolicy`] (forwards to
    /// [`ProcessorBuilder::redaction`](ProcessorBuilder::redaction)).
    pub fn redaction(mut self, redaction: RedactionPolicy) -> Self {
        self.pipeline = self.pipeline.redaction(redaction);
        self
    }

    /// Sets the `OTel` [`Resource`] (forwards to
    /// [`ProcessorBuilder::resource`](ProcessorBuilder::resource)).
    pub fn resource(mut self, resource: Resource) -> Self {
        self.pipeline = self.pipeline.resource(resource);
        self
    }

    /// Sets the clock the sink uses to stamp event timestamps.
    ///
    /// Optional: when not called, the sink uses the system clock
    /// ([`tick::SimpleClock::new_system`]). Accepts anything that is
    /// `AsRef<SimpleClock>` — both [`tick::SimpleClock`] and [`tick::Clock`].
    /// Pass a frozen clock (`SimpleClock::new_frozen()`) in tests for
    /// deterministic, Miri-safe timestamps.
    pub fn clock(mut self, clock: impl AsRef<SimpleClock>) -> Self {
        self.clock = Some(clock.as_ref().clone());
        self
    }

    /// Sets the [`EventSampler`] that decides which events reach the sink's
    /// processors (attached with [`observed::SinkBuilder::event_sampler`]).
    pub fn event_sampler(mut self, sampler: impl EventSampler) -> Self {
        self.event_sampler = Some(Box::new(sampler));
        self
    }

    /// Builds the processor list via [`ProcessorBuilder::build`] and
    /// constructs the [`Sink`]. If a [`clock`](Self::clock) was set it is
    /// used to stamp event timestamps; otherwise the system clock is used.
    /// Applies [`isolated_enrichment`](Self::isolated_enrichment) and
    /// [`event_sampler`](Self::event_sampler) to the [`Sink::builder`] when
    /// requested.
    ///
    /// Use [`build_with_providers`](Self::build_with_providers) when callers
    /// also need access to the underlying OpenTelemetry SDK providers.
    ///
    /// # Errors
    ///
    /// Returns an error when destination setup fails, for example when a file
    /// cannot be opened or an ETW provider cannot be connected.
    ///
    /// # Panics
    ///
    /// Panics if the assembled sink contains more than 64 processors.
    pub fn build(self) -> DestinationResult<Sink> {
        self.build_with_providers().map(SinkWithProviders::into_sink)
    }

    /// Builds the [`Sink`] and returns it alongside cloned handles to the
    /// OpenTelemetry SDK providers created for registered destinations.
    ///
    /// All destinations registered via [`metric`](Self::metric) share a single
    /// [`SdkMeterProvider`], and all destinations registered via
    /// [`log`](Self::log) share a single [`SdkLoggerProvider`]. Each provider
    /// is `Some` when at least one destination for that pillar was registered
    /// and `None` otherwise. Callers can share these providers with other
    /// telemetry consumers without constructing duplicate pipelines or
    /// exporters.
    ///
    /// # Redaction and sampling
    ///
    /// Telemetry recorded directly through the returned raw
    /// [`SdkMeterProvider`] or [`SdkLoggerProvider`] **bypasses `observed`'s
    /// processors** — [`RedactionPolicy`], [`EventSampler`], and
    /// [`sampling::LogSampler`](crate::sampling::LogSampler) do **not** run on
    /// direct OpenTelemetry emissions. Callers must ensure sensitive or
    /// classified data is not passed directly to raw OpenTelemetry instruments
    /// or log records; emit through the [`Sink`] for redacted and sampled
    /// application telemetry.
    ///
    /// # Errors
    ///
    /// Returns an error when destination setup fails, for example when a file
    /// cannot be opened or an ETW provider cannot be connected.
    ///
    /// # Panics
    ///
    /// Panics if the assembled sink contains more than 64 processors.
    pub fn build_with_providers(self) -> DestinationResult<SinkWithProviders> {
        let Self {
            pipeline,
            id,
            isolated_enrichment,
            clock,
            event_sampler,
        } = self;
        let AssembledProcessors {
            processors,
            meter_provider,
            logger_provider,
        } = pipeline.build_with_providers()?;
        let processors = processors.into_iter().map(Arc::into_std_arc).collect();
        let id = id.unwrap_or(FALLBACK_SINK_ID);
        let clock = clock.unwrap_or_else(SimpleClock::new_system);
        let mut builder = Sink::builder(id).processors(processors).clock(clock);
        if isolated_enrichment {
            builder = builder.isolated_enrichment();
        }
        let sink = match event_sampler {
            Some(sampler) => builder.event_sampler(sampler).build(),
            None => builder.build(),
        };
        Ok(SinkWithProviders {
            sink,
            meter_provider,
            logger_provider,
        })
    }
}

/// The [`Sink`] and OpenTelemetry SDK providers assembled by
/// [`Builder::build_with_providers`].
///
/// All destinations registered via [`Builder::metric`] share a single
/// [`SdkMeterProvider`], and all destinations registered via [`Builder::log`]
/// share a single [`SdkLoggerProvider`]. Raw processors added via
/// [`Builder::processor`] or [`Builder::processors`] do not produce providers.
///
/// The returned providers are cloned handles to the exact same OpenTelemetry
/// SDK pipelines owned by the sink's processors:
///
/// - Metrics and logs recorded through these providers flow to every
///   registered exporter and reader for that pillar, alongside events emitted
///   through the [`Sink`].
/// - Calling [`Sink::flush`] flushes both sink events and telemetry recorded
///   directly through these providers.
/// - Dropping the [`Sink`] does not shut down a provider while another handle
///   is still retained; OpenTelemetry shuts down a provider when its last
///   handle is dropped.
///
/// # Redaction and sampling
///
/// Direct emissions through [`meter_provider`](Self::meter_provider) or
/// [`logger_provider`](Self::logger_provider) **bypass `observed`'s
/// [`LogEventProcessor`](crate::LogEventProcessor) and
/// [`MetricEventProcessor`](crate::MetricEventProcessor)**. Consequently,
/// [`RedactionPolicy`], [`EventSampler`], and
/// [`sampling::LogSampler`](crate::sampling::LogSampler) are **not** applied
/// to telemetry recorded directly against these raw providers. Callers must
/// ensure sensitive attributes or payloads are never passed directly to raw
/// OpenTelemetry instruments or loggers; use the [`Sink`] for redacted and
/// sampled application telemetry.
#[derive(Clone, Debug)]
pub struct SinkWithProviders {
    sink: Sink,
    meter_provider: Option<SdkMeterProvider>,
    logger_provider: Option<SdkLoggerProvider>,
}

impl SinkWithProviders {
    /// Returns a reference to the built [`Sink`].
    #[must_use]
    pub fn sink(&self) -> &Sink {
        &self.sink
    }

    /// Returns the shared [`SdkMeterProvider`] created for registered metric
    /// destinations, or `None` if no metric destinations were registered.
    #[must_use]
    pub fn meter_provider(&self) -> Option<&SdkMeterProvider> {
        self.meter_provider.as_ref()
    }

    /// Returns the shared [`SdkLoggerProvider`] created for registered log
    /// destinations, or `None` if no log destinations were registered.
    #[must_use]
    pub fn logger_provider(&self) -> Option<&SdkLoggerProvider> {
        self.logger_provider.as_ref()
    }

    /// Consumes this bundle and returns only the [`Sink`].
    #[must_use]
    pub fn into_sink(self) -> Sink {
        self.sink
    }

    /// Consumes this bundle and returns `(sink, meter_provider, logger_provider)`.
    #[must_use]
    pub fn into_parts(self) -> (Sink, Option<SdkMeterProvider>, Option<SdkLoggerProvider>) {
        (self.sink, self.meter_provider, self.logger_provider)
    }
}

#[cfg(test)]
mod tests {
    use observed::FlushError;
    use observed::metadata::EventDescription;
    use observed::processing::{EventProcessor, EventView};
    use observed_destination_memory::{memory_logs, memory_metrics};
    use opentelemetry_sdk::logs::InMemoryLogExporter;
    use opentelemetry_sdk::metrics::InMemoryMetricExporter;

    struct NoopProcessor;

    impl EventProcessor for NoopProcessor {
        fn is_interested(&self, _description: &EventDescription) -> bool {
            false
        }

        fn process(&self, _event: &EventView<'_>) {}

        fn flush(&self) -> Result<(), FlushError> {
            Ok(())
        }
    }

    /// Without `.id(...)`, the resulting sink gets this crate's fallback id.
    #[test]
    fn build_without_id_uses_placeholder() {
        let sink = crate::builder()
            .log(memory_logs(InMemoryLogExporter::default()))
            .metric(memory_metrics(InMemoryMetricExporter::default()))
            .clock(tick::SimpleClock::new_frozen())
            .build()
            .expect("build");

        assert_eq!(sink.id().label(), "empty.service.name");
    }

    /// `.id(...)` propagates onto the resulting sink's id.
    #[test]
    fn id_propagates_to_emitter() {
        let sink = crate::builder()
            .id("custom")
            .log(memory_logs(InMemoryLogExporter::default()))
            .clock(tick::SimpleClock::new_frozen())
            .build()
            .expect("build");

        assert_eq!(sink.id().label(), "custom");
    }

    #[test]
    fn processor_limit_accepts_64_and_rejects_65() {
        let with_processors = |count| (0..count).fold(crate::builder(), |builder, _| builder.processor(NoopProcessor));

        with_processors(64).build().unwrap();
        assert!(
            std::panic::catch_unwind(|| with_processors(65).build()).is_err(),
            "a sink with more than 64 processors must be rejected"
        );
    }
}
