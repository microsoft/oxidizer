// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use std::any::type_name;
use std::fmt;
use std::ops::ControlFlow;

use data_privacy::simple_redactor::{SimpleRedactor, SimpleRedactorMode};
use observed::metadata::EventDescription;
use observed::processing::{EventProcessor, EventView};
use observed::{FlushError, SinkFlushError, Value};
use performables::arc::Arc;

const UNREDACTED: SimpleRedactor = SimpleRedactor::with_mode(SimpleRedactorMode::Passthrough);

/// Decides whether to send each event to the destinations and processors that
/// the sampler is added with.
///
/// Add it with [`Builder::sampled`](crate::Builder::sampled), together with a
/// pipeline that contains those destinations and processors. The other
/// destinations and processors of the sink get every event.
///
/// # Nested telemetry is not supported
///
/// Do not emit from inside [`should_sample`](Self::should_sample), including
/// to a different [`Sink`](observed::Sink).
///
/// # Testing a sampler
///
/// To test a sampler, add it with a memory destination from
/// `observed_destination_memory`, emit events, and read the log records that
/// the destination gets.
///
/// ```
/// # fn main() -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
/// use observed::{emit, event};
/// use observed_destination_memory::memory_logs;
/// use observed_otel::log;
/// use observed_otel::sampling::{EventSampler, EventSamplingContext};
/// use opentelemetry_sdk::logs::InMemoryLogExporter;
///
/// /// Drops health checks.
/// struct DropHealthChecks;
///
/// impl EventSampler for DropHealthChecks {
///     fn should_sample(&self, context: &EventSamplingContext<'_>) -> bool {
///         context.event().name() != "health.check"
///     }
/// }
///
/// #[event("health.check")]
/// #[info("Health check")]
/// struct HealthCheck;
///
/// #[event("request.completed")]
/// #[info("Request completed")]
/// struct RequestCompleted;
///
/// let logs = InMemoryLogExporter::default();
/// let sink = observed_otel::builder()
///     .sampled(DropHealthChecks, log(memory_logs(logs.clone())))
///     .build()?;
/// emit!(sink, HealthCheck);
/// emit!(sink, RequestCompleted);
///
/// let sent: Vec<_> = logs
///     .get_emitted_logs()?
///     .iter()
///     .filter_map(|log| log.record.event_name())
///     .collect();
/// assert_eq!(sent, ["request.completed"]);
/// # Ok(())
/// # }
/// ```
pub trait EventSampler: Send + Sync + 'static {
    /// Returns `true` to send the event, or `false` to drop it.
    ///
    /// This runs once for each event that at least one of the sampler's
    /// destinations and processors is interested in, after the event is
    /// built.
    fn should_sample(&self, context: &EventSamplingContext<'_>) -> bool;
}

/// An event for an [`EventSampler`] to decide on.
///
/// The field and enrichment values that it returns are not redacted. Do not
/// log or export them.
pub struct EventSamplingContext<'a> {
    event: &'a EventView<'a>,
}

impl<'a> EventSamplingContext<'a> {
    pub(crate) fn new(event: &'a EventView<'a>) -> Self {
        Self { event }
    }

    /// Returns the event.
    #[must_use]
    pub fn event(&self) -> &EventView<'a> {
        self.event
    }

    /// Returns the unredacted value of the event field with this name, or
    /// `None` if the event has no such field.
    #[must_use]
    pub fn field_value(&self, name: &str) -> Option<Value> {
        let mut found = None;
        let _ = self.event.visit_fields(&mut |descriptor, value| {
            if descriptor.field_name() == name {
                found = Some(value(&UNREDACTED));
                return ControlFlow::Break(());
            }
            ControlFlow::Continue(())
        });
        found
    }

    /// Returns the unredacted value of the enrichment entry with this key, or
    /// `None` if there is no such entry. If several entries have this key,
    /// returns the innermost one.
    #[must_use]
    pub fn enrichment_value(&self, key: &str) -> Option<Value> {
        let mut found = None;
        // Entries are visited outermost first, so the last match is the
        // innermost one.
        let _ = self.event.visit_enrichments(&mut |descriptor, value| {
            if descriptor.field_name() == key {
                found = Some(value(&UNREDACTED));
            }
            ControlFlow::Continue(())
        });
        found
    }
}

impl fmt::Debug for EventSamplingContext<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct(type_name::<Self>()).field("event", &self.event).finish()
    }
}

/// Sends each event that its sampler decides to send to the processors built
/// from the pipeline of one [`sampled`](crate::ProcessorBuilder::sampled) call.
pub(crate) struct SamplingProcessor {
    sampler: Box<dyn EventSampler>,
    processors: Box<[Arc<dyn EventProcessor>]>,
}

impl SamplingProcessor {
    pub(crate) fn new(sampler: Box<dyn EventSampler>, processors: Vec<Arc<dyn EventProcessor>>) -> Self {
        Self {
            sampler,
            processors: processors.into_boxed_slice(),
        }
    }
}

impl EventProcessor for SamplingProcessor {
    fn is_interested(&self, description: &EventDescription) -> bool {
        self.processors.iter().any(|processor| processor.is_interested(description))
    }

    fn process(&self, event: &EventView<'_>) {
        let context = EventSamplingContext::new(event);
        if !self.sampler.should_sample(&context) {
            return;
        }
        let description = event.description();
        for processor in &self.processors {
            if processor.is_interested(&description) {
                processor.process(event);
            }
        }
    }

    fn flush(&self) -> Result<(), FlushError> {
        let failures: Vec<_> = self.processors.iter().filter_map(|processor| processor.flush().err()).collect();
        if failures.is_empty() {
            Ok(())
        } else {
            Err(FlushError::new("event-sampler", SinkFlushError::from_failures(failures)))
        }
    }
}
