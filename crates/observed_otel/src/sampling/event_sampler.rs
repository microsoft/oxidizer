// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use std::any::type_name;
use std::ops::ControlFlow;
use std::sync::atomic::{AtomicU64, Ordering};
use std::{fmt, iter};

use data_privacy::RedactionEngine;
use data_privacy::simple_redactor::{SimpleRedactor, SimpleRedactorMode};
use observed::metadata::EventDescription;
use observed::processing::{EventProcessor, EventView};
use observed::{FlushError, SinkFlushError, Value};
use opentelemetry::Context;
use opentelemetry::trace::TraceContextExt;
use performables::arc::Arc;

use crate::sampling::SamplingBatch;
use crate::sampling::batch::{BatchedEvent, HeldEvent};
use crate::sampling::captured_event::CapturedEvent;

const UNREDACTED: SimpleRedactor = SimpleRedactor::with_mode(SimpleRedactorMode::Passthrough);

/// Decides which events to send to the destinations and processors that the
/// sampler is added with, and when.
///
/// Add it with [`Builder::sampled`](crate::Builder::sampled), together with a
/// pipeline that contains those destinations and processors. The other
/// destinations and processors of the sink get every event.
///
/// # Nested telemetry is not supported
///
/// Do not emit from inside [`should_sample`](Self::should_sample) or
/// [`flush`](Self::flush), including to a different [`Sink`](observed::Sink).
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
/// use observed_otel::sampling::{EventSampler, EventSamplingContext, SamplingBatch};
/// use opentelemetry_sdk::logs::InMemoryLogExporter;
///
/// /// Drops health checks.
/// struct DropHealthChecks;
///
/// impl EventSampler for DropHealthChecks {
///     fn should_sample(&self, context: EventSamplingContext<'_>) -> SamplingBatch {
///         if context.event().name() == "health.check" {
///             SamplingBatch::empty()
///         } else {
///             SamplingBatch::one(context)
///         }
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
///
/// # Holding events
///
/// A sampler can hold events and send them later. To hold an event, store it in
/// a [`SamplingBatch`]. To send the event, return that batch from a later call.
///
/// - Limit the number of events that the sampler holds. Nothing else limits it.
/// - Return an event only from the sampler that held it. Otherwise, the call
///   that emits or flushes panics.
/// - Return the held events from [`flush`](Self::flush) to send them when the
///   sink flushes. Events that the sampler still holds when the sink is dropped
///   are not sent.
///
/// A held event is a copy. It keeps the time and the OpenTelemetry context of
/// the event. Its values are redacted when it is held: for each destination
/// with the redaction policy of the destination, and for the other processors
/// with the redaction policy of the pipeline. Metrics count it when it is sent.
///
/// ```
/// use std::collections::VecDeque;
///
/// use observed::Severity;
/// use observed_otel::sampling::{EventSampler, EventSamplingContext, SamplingBatch};
/// use performables::sync::mutex::Mutex;
///
/// /// Holds the last 100 debug events, and sends them before the next error.
/// #[derive(Default)]
/// struct DebugBeforeError {
///     held: Mutex<VecDeque<SamplingBatch>>,
/// }
///
/// impl EventSampler for DebugBeforeError {
///     fn should_sample(&self, context: EventSamplingContext<'_>) -> SamplingBatch {
///         match context.event().severity() {
///             Some(Severity::Debug) => {
///                 let mut held = self.held.lock();
///                 held.push_back(SamplingBatch::one(context));
///                 if held.len() > 100 {
///                     held.pop_front();
///                 }
///                 SamplingBatch::empty()
///             }
///             Some(Severity::Error) => {
///                 let mut batch: SamplingBatch = self.held.lock().drain(..).collect();
///                 batch.push(context);
///                 batch
///             }
///             _ => SamplingBatch::one(context),
///         }
///     }
/// }
/// ```
pub trait EventSampler: Send + Sync + 'static {
    /// Returns the events to send now, in order.
    ///
    /// To send the event, return [`SamplingBatch::one`] with `context`. To drop
    /// it, return [`SamplingBatch::empty`]. To send it later, see
    /// [Holding events](Self#holding-events).
    ///
    /// This runs once for each event that at least one of the sampler's
    /// destinations and processors is interested in, after the event is
    /// built.
    fn should_sample(&self, context: EventSamplingContext<'_>) -> SamplingBatch;

    /// Returns the held events to send when the sink flushes.
    ///
    /// By default, returns no events, and the sampler continues to hold them.
    // #[gamma::skip(fn_value.default, reason = "SamplingBatch::empty calls SamplingBatch::default")]
    fn flush(&self) -> SamplingBatch {
        SamplingBatch::empty()
    }
}

/// An event for an [`EventSampler`] to decide on.
///
/// Put it into a [`SamplingBatch`] to send or hold the event.
///
/// The field and enrichment values that it returns are not redacted. Do not
/// log or export them. They are redacted only if this sampler is in the
/// pipeline of another sampler, and that sampler held the event.
pub struct EventSamplingContext<'a> {
    event: &'a EventView<'a>,
    // The copy that `event` shows, if another sampler held the event.
    copy: Option<&'a CapturedEvent>,
    // Set when the sampler puts the event into a batch.
    batched_event: &'a mut Option<Arc<BatchedEvent>>,
}

impl<'a> EventSamplingContext<'a> {
    pub(super) fn into_batched_event(self) -> Arc<BatchedEvent> {
        Arc::clone(self.batched_event.insert(BatchedEvent::take_unused()))
    }

    /// Returns the event.
    #[must_use]
    #[inline]
    pub fn event(&self) -> &EventView<'a> {
        self.event
    }

    /// Returns the unredacted value of the event field with this name, or
    /// `None` if the event has no such field.
    #[must_use]
    pub fn field_value(&self, name: &str) -> Option<Value> {
        if let Some(copy) = self.copy {
            return copy.field_value(name);
        }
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
        if let Some(copy) = self.copy {
            return copy.enrichment_value(key);
        }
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

/// An event that a sampling processor gives to its sampler and sends to its
/// processors.
#[derive(Clone, Copy)]
enum EmittedOrHeld<'a> {
    /// The event that the sink emits now. Each processor redacts it.
    Emitted(&'a EventView<'a>),
    /// The copies of a held event, one for each of the sampling processor's
    /// `engines`, in the same order.
    Held(&'a [CapturedEvent]),
}

/// A processor that [`ProcessorBuilder`](crate::ProcessorBuilder) builds.
pub(crate) enum BuiltProcessor {
    /// A processor, with the engine of its own redaction policy if it has one.
    Plain(Arc<dyn EventProcessor>, Option<RedactionEngine>),
    /// The processor of one [`sampled`](crate::ProcessorBuilder::sampled) call.
    Sampling(SamplingProcessor),
}

impl BuiltProcessor {
    pub(crate) fn into_processor(self) -> Arc<dyn EventProcessor> {
        match self {
            Self::Plain(processor, _) => processor,
            Self::Sampling(processor) => Arc::new(processor).coerce::<dyn EventProcessor>(|arc| arc),
        }
    }

    fn as_processor(&self) -> &dyn EventProcessor {
        match self {
            Self::Plain(processor, _) => &**processor,
            Self::Sampling(processor) => processor,
        }
    }

    /// Returns the engines that redact this processor's own copies of a held
    /// event. If there are none, the processor gets the copy of the pipeline.
    fn own_engines(&self) -> &[RedactionEngine] {
        match self {
            Self::Plain(_, engine) => engine.as_slice(),
            Self::Sampling(processor) => &processor.engines,
        }
    }
}

/// Sends the events that its sampler returns to the processors of the pipeline
/// of one [`sampled`](crate::ProcessorBuilder::sampled) call.
pub(crate) struct SamplingProcessor {
    sampler: Box<dyn EventSampler>,
    processors: Box<[BuiltProcessor]>,
    // The engines that redact the copies of a held event: the engine of the
    // pipeline, and then the own engines of each processor, in order.
    engines: Box<[RedactionEngine]>,
    // Different for each sampling processor.
    id: u64,
}

/// The next `SamplingProcessor::id`.
static NEXT_ID: AtomicU64 = AtomicU64::new(0);

impl SamplingProcessor {
    /// `engine` is the engine of the redaction policy of the pipeline.
    pub(crate) fn new(sampler: Box<dyn EventSampler>, processors: Vec<BuiltProcessor>, engine: RedactionEngine) -> Self {
        let own_engines = processors.iter().flat_map(BuiltProcessor::own_engines).cloned();
        Self {
            sampler,
            engines: iter::once(engine).chain(own_engines).collect(),
            processors: processors.into_boxed_slice(),
            // Relaxed is enough: the IDs only have to differ.
            // #[gamma::skip(literal.int_increment, reason = "The IDs only have to differ, so a step of two works as well.")]
            id: NEXT_ID.fetch_add(1, Ordering::Relaxed),
        }
    }

    /// Asks the sampler about the event, and sends the events that the sampler
    /// returns.
    fn sample(&self, event: EmittedOrHeld<'_>) {
        let mut current = None;
        let batch = match event {
            EmittedOrHeld::Emitted(event) => self.sampler.should_sample(EventSamplingContext {
                event,
                copy: None,
                batched_event: &mut current,
            }),
            EmittedOrHeld::Held(copies) => self.sampler.should_sample(EventSamplingContext {
                event: &copies[0].as_view(),
                copy: Some(&copies[0]),
                batched_event: &mut current,
            }),
        };
        for returned in batch.events {
            if let Some(current) = current.take_if(|current| Arc::ptr_eq(current, &returned)) {
                drop(returned);
                BatchedEvent::reuse(current);
                self.send(event);
            } else {
                self.send_held(&returned);
            }
        }
        if let Some(current) = current {
            self.drop_or_hold(current, event);
        }
    }

    /// Copies an event that the sampler stored, or drops an event that it did
    /// not store.
    fn drop_or_hold(&self, mut current: Arc<BatchedEvent>, event: EmittedOrHeld<'_>) {
        // As soon as the sampler stores the event, another call can return it.
        // If the event has no copy yet, that call cannot send it, so this one
        // does.
        let returned_by_another_call = if let Some(unused) = Arc::get_mut(&mut current) {
            let returned = unused.clear();
            BatchedEvent::reuse(current);
            returned
        } else {
            !current.hold(self.copy(event))
        };
        if returned_by_another_call {
            self.send(event);
        }
    }

    fn copy(&self, event: EmittedOrHeld<'_>) -> HeldEvent {
        HeldEvent {
            redacted_copies: match event {
                EmittedOrHeld::Emitted(event) => self.engines.iter().map(|engine| CapturedEvent::capture(event, engine)).collect(),
                EmittedOrHeld::Held(copies) => copies.into(),
            },
            otel_context: Context::map_current(without_span),
            held_by: self.id,
        }
    }

    /// Sends the event to the processors that are interested in it.
    fn send(&self, event: EmittedOrHeld<'_>) {
        match event {
            EmittedOrHeld::Emitted(event) => {
                let description = event.description();
                for processor in &self.processors {
                    if processor.as_processor().is_interested(&description) {
                        processor.as_processor().process(event);
                    }
                }
            }
            EmittedOrHeld::Held(copies) => self.send_copies(copies),
        }
    }

    /// Sends each processor its own copies of a held event, or the copy of the
    /// pipeline if it has no own copies.
    fn send_copies(&self, copies: &[CapturedEvent]) {
        let pipeline_copy = copies[0].as_view();
        let description = pipeline_copy.description();
        let mut own_copies = &copies[1..];
        for processor in &self.processors {
            let (copies, rest) = own_copies.split_at(processor.own_engines().len());
            own_copies = rest;
            if !processor.as_processor().is_interested(&description) {
                continue;
            }
            match (processor, copies) {
                (BuiltProcessor::Sampling(processor), copies) => processor.sample(EmittedOrHeld::Held(copies)),
                (BuiltProcessor::Plain(processor, _), [own_copy]) => processor.process(&own_copy.as_view()),
                (BuiltProcessor::Plain(processor, _), _) => processor.process(&pipeline_copy),
            }
        }
    }

    /// Sends an event that the sampler stored in an earlier call.
    fn send_held(&self, returned: &BatchedEvent) {
        let Some(held) = returned.held_or_mark_returned() else {
            return;
        };
        assert!(held.held_by == self.id, "a held event must be returned by the sampler that held it");
        let _otel_context = held.otel_context.clone().attach();
        self.send_copies(&held.redacted_copies);
    }
}

impl EventProcessor for SamplingProcessor {
    fn is_interested(&self, description: &EventDescription) -> bool {
        self.processors
            .iter()
            .any(|processor| processor.as_processor().is_interested(description))
    }

    fn process(&self, event: &EventView<'_>) {
        self.sample(EmittedOrHeld::Emitted(event));
    }

    fn flush(&self) -> Result<(), FlushError> {
        for returned in self.sampler.flush().events {
            self.send_held(&returned);
        }
        let failures: Vec<_> = self
            .processors
            .iter()
            .filter_map(|processor| processor.as_processor().flush().err())
            .collect();
        if failures.is_empty() {
            Ok(())
        } else {
            Err(FlushError::new("event-sampler", SinkFlushError::from_failures(failures)))
        }
    }
}

/// Returns the context with only the IDs of its span, because a context that
/// has a span keeps it open.
fn without_span(context: &Context) -> Context {
    if context.has_active_span() {
        context.with_remote_span_context(context.span().span_context().clone())
    } else {
        context.clone()
    }
}
