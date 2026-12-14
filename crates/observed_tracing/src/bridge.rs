// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use std::any::type_name;
use std::borrow::Cow;
use std::fmt;
use std::ops::ControlFlow;

use observed::interop::{DynEvent, emit_dyn_event};
use observed::metadata::{EventDescription, FieldDescriptor, LogDescription};
use observed::processing::FieldVisitorFn;
use observed::{Severity, Sink, Value};
use performables::arc::Arc;
use smallvec::SmallVec;
use tracing::{Event, Level, Metadata, Subscriber};
use tracing_subscriber::filter::dynamic_filter_fn;
use tracing_subscriber::layer::{Context, Filter, SubscriberExt};
use tracing_subscriber::registry::LookupSpan;
use tracing_subscriber::{Layer, registry};

/// A filter predicate for the tracing bridge.
pub type TracingFilterFn = Box<dyn Fn(&Metadata<'_>) -> bool + Send + Sync>;

const MESSAGE_FIELD_NAME: &str = "message";

type TracingFields = SmallVec<[(&'static str, Value); 1]>;

/// Builder for an enrichment-aware tracing bridge that dispatches through emit.
///
/// Converts tracing events to [`DynEvent`] instances and dispatches them
/// through [`emit_dyn_event`] using the provided
/// [`Sink`].
///
/// Prefer [`build_subscriber`](Self::build_subscriber) when this sink is the
/// only tracing consumer. It rejects events before caller field expressions
/// run. Both the custom predicate and the sink's current interest must accept
/// an event, so there is still a metadata-check cost per emission.
///
/// Use [`build`](Self::build) for advanced composition with independent
/// consumers. Its filtering is layer-local: it skips this bridge's recording,
/// formatting and dispatch, but does not promise to skip caller expressions.
///
/// # Examples
///
/// ```
/// # use observed::Sink;
/// # use observed_tracing::EnrichedTracingBridge;
///
/// # let sink = Sink::noop();
/// let subscriber = EnrichedTracingBridge::new(&sink)
///     .with_filter(|meta| !meta.target().starts_with("h2::"))
///     .build_subscriber();
/// tracing::subscriber::with_default(subscriber, || {
///     tracing::info!("request received");
/// });
/// ```
pub struct EnrichedTracingBridge {
    filter: Option<TracingFilterFn>,
    sink: Sink,
}

impl fmt::Debug for EnrichedTracingBridge {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct(type_name::<Self>()).finish_non_exhaustive()
    }
}

impl EnrichedTracingBridge {
    /// Creates a new enrichment-aware tracing bridge.
    #[must_use]
    pub fn new(sink: &Sink) -> Self {
        Self {
            filter: None,
            sink: sink.clone(),
        }
    }

    /// Adds a metadata predicate checked before event fields are recorded.
    ///
    /// The predicate can change its answer between emissions. It is checked
    /// before sink interest and is not checked again during event dispatch.
    /// Spans bypass both checks.
    ///
    /// With [`build_subscriber`](Self::build_subscriber), rejection applies to
    /// the whole subscriber. With [`build`](Self::build), rejection applies only
    /// to this bridge, preserving independent consumers.
    #[must_use]
    pub fn with_filter(mut self, filter: impl Fn(&Metadata<'_>) -> bool + Send + Sync + 'static) -> Self {
        self.filter = Some(Box::new(filter));
        self
    }

    /// Builds a complete subscriber that rejects events before field evaluation.
    ///
    /// Prefer this when the sink is the only tracing consumer. This method
    /// constructs an owned subscriber but does not install it. Rejected tracing
    /// events skip caller field expressions as well as bridge recording,
    /// formatting and dispatch. An independent `tracing` `log-always` route can
    /// still require those expressions.
    ///
    /// The custom predicate and current sink interest are checked on each
    /// emission. This is not a cached static level filter: it retains the cost
    /// of metadata admission so initialization and changing predicates take
    /// effect without rebuilding the subscriber. Accepted events pay for this
    /// admission in addition to the downstream routing checks in observed.
    ///
    /// Spans remain enabled independently of event interest. The returned type
    /// does not expose [`LookupSpan`] for composing span-aware layers; use
    /// [`build`](Self::build) for that. Any compatible layers added to this
    /// subscriber remain subject to its observed-based global admission.
    /// Independent consumers that must receive events this sink rejects also
    /// require [`build`](Self::build).
    #[must_use]
    pub fn build_subscriber(self) -> impl Subscriber + Send + Sync + fmt::Debug + 'static {
        let filter = TracingInterestFilter {
            filter: self.filter,
            sink: self.sink.clone(),
        };
        // Global admission is intentional for the complete consumer stack.
        // A dynamic filter observes initialization without caching stale interest.
        registry()
            .with(EnrichedTracingBridgeLayer { sink: self.sink })
            .with(dynamic_filter_fn(move |meta, _cx| filter.is_enabled(meta)))
    }

    /// Builds a layer for advanced composition with independent consumers.
    ///
    /// The subscriber must implement [`LookupSpan`], as
    /// [`tracing_subscriber::registry()`] does. The returned layer checks current
    /// interest for each event rather than caching mutable filtering decisions.
    /// Rejection skips only this bridge's recording, formatting and dispatch.
    /// Caller field expressions can still run, even when every layer rejects
    /// an event. Other layers remain free to receive it.
    ///
    /// This composability trades away the caller-side work avoidance provided
    /// by [`build_subscriber`](Self::build_subscriber). Prefer that method unless
    /// independent consumers need their own admission decisions.
    ///
    /// # Examples
    ///
    /// ```
    /// use observed_tracing::EnrichedTracingBridge;
    /// use tracing_subscriber::prelude::*;
    /// # use observed::Sink;
    /// # let application_sink = Sink::noop();
    /// # let diagnostic_sink = Sink::noop();
    ///
    /// // The diagnostic consumer must receive events independently of the
    /// // application's predicate. Caller fields may therefore still be built.
    /// let subscriber = tracing_subscriber::registry()
    ///     .with(EnrichedTracingBridge::new(&application_sink)
    ///         .with_filter(|meta| !meta.target().starts_with("h2::"))
    ///         .build())
    ///     .with(EnrichedTracingBridge::new(&diagnostic_sink).build());
    /// tracing::subscriber::with_default(subscriber, || {
    ///     tracing::debug!(target: "h2::connection", "connection opened");
    /// });
    /// ```
    #[must_use]
    pub fn build<S>(self) -> impl Layer<S> + fmt::Debug
    where
        S: Subscriber + for<'span> LookupSpan<'span>,
    {
        let filter = TracingInterestFilter {
            filter: self.filter,
            sink: self.sink.clone(),
        };
        EnrichedTracingBridgeLayer { sink: self.sink }.with_filter(filter)
    }
}

/// A tracing subscriber layer that converts tracing events to
/// [`DynEvent`] and dispatches them through
/// [`emit_dyn_event`].
///
/// The builder combines this conversion layer with metadata admission.
/// Prefer [`EnrichedTracingBridge::build_subscriber`] for a complete consumer
/// stack, or [`EnrichedTracingBridge::build`] for independent layered consumers.
pub struct EnrichedTracingBridgeLayer {
    sink: Sink,
}

impl fmt::Debug for EnrichedTracingBridgeLayer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct(type_name::<Self>()).finish_non_exhaustive()
    }
}

impl<S> Layer<S> for EnrichedTracingBridgeLayer
where
    S: Subscriber,
{
    fn on_event(&self, event: &Event<'_>, _ctx: Context<'_, S>) {
        let meta = event.metadata();

        let mut visitor = TracingFieldVisitor::new(meta.fields());
        event.record(&mut visitor);

        let dyn_event = TracingDynEvent {
            metadata: meta,
            body: visitor.message,
            fields: visitor.fields,
        };

        emit_dyn_event(&self.sink, &dyn_event);
    }
}

/// Shares current metadata admission across complete and layered subscribers.
struct TracingInterestFilter {
    filter: Option<TracingFilterFn>,
    sink: Sink,
}

impl fmt::Debug for TracingInterestFilter {
    // #[gamma::skip(fn_value.ok_default, reason = "Private Debug formatting is not a tracing admission contract.")]
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct(type_name::<Self>()).finish_non_exhaustive()
    }
}

impl TracingInterestFilter {
    fn is_enabled(&self, meta: &Metadata<'_>) -> bool {
        meta.is_span() || (self.filter.as_ref().is_none_or(|filter| filter(meta)) && self.sink.is_interested(&event_description(meta)))
    }
}

impl<S> Filter<S> for TracingInterestFilter {
    fn enabled(&self, _meta: &Metadata<'_>, _cx: &Context<'_, S>) -> bool {
        // Field expressions can nest tracing and overwrite Filtered's admission
        // bitmap. Decide after expressions, before bridge recording instead.
        true
    }

    fn event_enabled(&self, event: &Event<'_>, _cx: &Context<'_, S>) -> bool {
        self.is_enabled(event.metadata())
    }

    // Keep the defaults: sometimes interest and no maximum-level hint. Processor
    // initialization and custom predicates can change without cache invalidation.
}

/// A tracing event wrapped as a [`DynEvent`] for dispatch through emit.
struct TracingDynEvent {
    metadata: &'static Metadata<'static>,
    body: Option<String>,
    fields: TracingFields,
}

impl DynEvent for TracingDynEvent {
    fn name(&self) -> &'static str {
        self.metadata.name()
    }

    fn body(&self) -> Option<Cow<'static, str>> {
        // FIXME: avoid allocations
        self.body.as_ref().map(|s| Cow::Owned(s.clone()))
    }

    fn source_file(&self) -> Option<Cow<'static, str>> {
        self.metadata.file().map(Cow::Borrowed)
    }

    fn source_line(&self) -> Option<u32> {
        self.metadata.line()
    }

    fn source_crate(&self) -> Option<Cow<'static, str>> {
        self.metadata
            .module_path()
            .and_then(|path| path.split("::").next())
            .map(Cow::Borrowed)
    }

    fn visit_fields(&self, visitor: &mut FieldVisitorFn<'_>) -> ControlFlow<()> {
        for &(key, ref value) in &self.fields {
            // Dynamic events are log-only.
            let desc = FieldDescriptor::log_only(key);
            let value_ref = value;
            visitor(&desc, &|_engine| value_ref.clone())?;
        }
        ControlFlow::Continue(())
    }

    fn description(&self) -> EventDescription {
        event_description(self.metadata)
    }
}

/// Shares the allocation-free log-only mapping between filtering and dispatch.
fn event_description(metadata: &Metadata<'_>) -> EventDescription {
    EventDescription::new(
        metadata.name(),
        None,
        Some(LogDescription::new(
            metadata.name(),
            tracing_level_to_severity(*metadata.level()),
            None,
        )),
        None,
        false,
        false,
    )
}

/// Maps a `tracing::Level` to the corresponding emit [`Severity`].
fn tracing_level_to_severity(level: Level) -> Severity {
    match level {
        Level::TRACE => Severity::Trace,
        Level::DEBUG => Severity::Debug,
        Level::INFO => Severity::Info,
        Level::WARN => Severity::Warn,
        Level::ERROR => Severity::Error,
    }
}

/// Visitor that collects tracing fields into `(String, Value)` pairs,
/// extracting the `message` field separately as the log body.
struct TracingFieldVisitor {
    message: Option<String>,
    fields: TracingFields,
}

impl TracingFieldVisitor {
    fn new(fields: &tracing::field::FieldSet) -> Self {
        // A text `message` becomes the body and needs no slot, but a numeric one can grow the storage.
        let retained = fields.len() - usize::from(fields.field(MESSAGE_FIELD_NAME).is_some());
        Self {
            message: None,
            fields: SmallVec::with_capacity(retained),
        }
    }

    fn push_field(&mut self, field: &tracing::field::Field, value: Value) {
        self.fields.push((field.name(), value));
    }
}

impl tracing::field::Visit for TracingFieldVisitor {
    fn record_str(&mut self, field: &tracing::field::Field, value: &str) {
        if field.name() == MESSAGE_FIELD_NAME {
            self.message = Some(value.to_owned());
        } else {
            // `tracing` hands out a borrowed `&str` with no lifetime guarantee,
            // so the value has to be copied into a shared string.
            self.push_field(field, Value::from(Arc::into_std_arc(Arc::<str>::from(value))));
        }
    }

    fn record_bool(&mut self, field: &tracing::field::Field, value: bool) {
        self.push_field(field, Value::from(value));
    }

    fn record_i64(&mut self, field: &tracing::field::Field, value: i64) {
        self.push_field(field, Value::from(value));
    }

    fn record_u64(&mut self, field: &tracing::field::Field, value: u64) {
        self.push_field(field, Value::from(value));
    }

    fn record_f64(&mut self, field: &tracing::field::Field, value: f64) {
        self.push_field(field, Value::from(value));
    }

    fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn fmt::Debug) {
        let formatted = format!("{value:?}");
        if field.name() == MESSAGE_FIELD_NAME {
            self.message = Some(formatted);
        } else {
            self.push_field(field, Value::from(formatted));
        }
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;
    use std::sync::Arc as StdArc;

    use observed::metadata::EventDescription;
    use observed::processing::{EventProcessor, EventView};
    use observed::{Sink, SinkId};
    use performables::arc::Arc;
    use performables::sync::mutex::Mutex;
    use tick::SimpleClock;
    use tracing::callsite::Callsite;
    use tracing::metadata::Kind;
    use tracing::{Subscriber, callsite};
    use tracing_subscriber::Registry;
    use tracing_subscriber::layer::Filter;
    use tracing_subscriber::prelude::*;

    use crate::EnrichedTracingBridge;
    use crate::bridge::{TracingFieldVisitor, TracingInterestFilter};

    #[test]
    fn bridge_builder_debug_identifies_type() {
        let bridge = EnrichedTracingBridge::new(&Sink::noop());

        assert!(format!("{bridge:?}").contains("EnrichedTracingBridge"));
    }

    #[test]
    fn bridge_layer_debug_identifies_type() {
        let layer = EnrichedTracingBridge::new(&Sink::noop()).build::<tracing_subscriber::Registry>();

        assert!(format!("{layer:?}").contains("EnrichedTracingBridgeLayer"));
    }

    #[test]
    fn filter_does_not_cache_current_interest_or_cap_the_maximum_level() {
        let callsite = callsite! {
            name: "filter.contract",
            kind: Kind::EVENT,
            fields:
        };
        let filter = TracingInterestFilter {
            filter: Some(Box::new(|_| panic!("registration queried mutable interest"))),
            sink: Sink::noop(),
        };

        // Direct checks cannot be masked by another test's live dispatcher.
        assert!(Filter::<Registry>::callsite_enabled(&filter, callsite.metadata()).is_sometimes());
        assert!(Filter::<Registry>::max_level_hint(&filter).is_none());

        let subscriber = EnrichedTracingBridge::new(&Sink::noop())
            .with_filter(|_| panic!("registration queried mutable interest"))
            .build_subscriber();
        assert!(subscriber.register_callsite(callsite.metadata()).is_sometimes());
        assert!(subscriber.max_level_hint().is_none());
    }

    /// Captured source location: (crate, file, line).
    type CapturedLocation = (Option<String>, Option<String>, Option<u32>);

    /// Records the source location of the first event it sees.
    struct CapturingProcessor {
        captured: Arc<Mutex<Option<CapturedLocation>>>,
    }

    impl EventProcessor for CapturingProcessor {
        fn is_interested(&self, _description: &EventDescription) -> bool {
            true
        }

        fn process(&self, event: &EventView<'_>) {
            assert!(!event.name().is_empty());
            *self.captured.lock() = Some((
                event.source_crate().map(std::borrow::Cow::into_owned),
                event.source_file().map(std::borrow::Cow::into_owned),
                event.source_line(),
            ));
        }

        fn flush(&self) -> Result<(), observed::FlushError> {
            Ok(())
        }
    }

    #[test]
    fn tracing_event_carries_source_location() {
        let captured = Arc::new(Mutex::<_>::new(None));
        let processor = StdArc::new(CapturingProcessor {
            captured: Arc::clone(&captured),
        });

        let sink = Sink::builder(SinkId::new("tracing-bridge-test"))
            .processors(vec![processor])
            .clock(SimpleClock::new_frozen())
            .build();

        let subscriber = tracing_subscriber::registry().with(EnrichedTracingBridge::new(&sink).build());

        let mut expected_line = 0u32;
        tracing::subscriber::with_default(subscriber, || {
            expected_line = line!() + 1;
            tracing::info!("hello from tracing");
        });

        let captured = captured.lock();
        let (source_crate, source_file, source_line) = captured.as_ref().expect("event was processed");

        assert_eq!(source_crate.as_deref(), Some("observed_tracing"));
        assert!(
            source_file
                .as_deref()
                .is_some_and(|f| f.ends_with(&PathBuf::from_iter(&["observed_tracing", "src", "bridge.rs"]).display().to_string())),
            "unexpected source file: {source_file:?}"
        );
        assert_eq!(*source_line, Some(expected_line));
    }

    #[test]
    fn tracing_field_storage_does_not_grow_during_recording() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        struct CapacityProbe(StdArc<AtomicUsize>);

        impl<S: tracing::Subscriber> tracing_subscriber::Layer<S> for CapacityProbe {
            fn on_event(&self, event: &tracing::Event<'_>, _: tracing_subscriber::layer::Context<'_, S>) {
                let mut visitor = TracingFieldVisitor::new(event.metadata().fields());
                let capacity = visitor.fields.capacity();
                let address = visitor.fields.as_ptr();
                assert!(capacity >= event.metadata().fields().iter().filter(|field| field.name() != "message").count());
                event.record(&mut visitor);

                assert_eq!(visitor.fields.capacity(), capacity);
                assert_eq!(visitor.fields.as_ptr(), address);
                if visitor.fields.is_empty() {
                    assert!(!visitor.fields.spilled());
                    assert_eq!(visitor.message.as_deref(), Some("message only"));
                } else {
                    assert_eq!(visitor.fields.first().unwrap().0, "first");
                    assert_eq!(visitor.fields.len(), 9);
                }
                self.0.fetch_add(1, Ordering::Relaxed);
            }
        }

        let calls = StdArc::new(AtomicUsize::new(0));
        let subscriber = tracing_subscriber::registry().with(CapacityProbe(StdArc::clone(&calls)));
        tracing::subscriber::with_default(subscriber, || {
            tracing::info!("message only");
            tracing::info!(
                first = 1_u64,
                second = -2_i64,
                third = true,
                fourth = 4.0,
                fifth = "five",
                sixth = ?6,
                seventh = 7,
                eighth = 8,
                ninth = 9,
                "message with fields"
            );
            tracing::info!(
                first = 1,
                second = 2,
                third = 3,
                fourth = 4,
                fifth = 5,
                sixth = 6,
                seventh = 7,
                eighth = 8,
                ninth = 9
            );
        });
        assert_eq!(calls.load(Ordering::Relaxed), 3);
    }

    #[test]
    fn numeric_message_field_remains_a_regular_field() {
        struct NumericMessageProbe;

        impl<S: tracing::Subscriber> tracing_subscriber::Layer<S> for NumericMessageProbe {
            fn on_event(&self, event: &tracing::Event<'_>, _: tracing_subscriber::layer::Context<'_, S>) {
                let mut visitor = TracingFieldVisitor::new(event.metadata().fields());
                let capacity = visitor.fields.capacity();
                let address = visitor.fields.as_ptr();
                event.record(&mut visitor);

                assert_eq!(visitor.fields.capacity(), capacity);
                assert_eq!(visitor.fields.as_ptr(), address);
                assert!(!visitor.fields.spilled());
                assert!(visitor.message.is_none());
                assert_eq!(visitor.fields.len(), 1);
                assert_eq!(visitor.fields.first().unwrap().0, "message");
            }
        }

        let subscriber = tracing_subscriber::registry().with(NumericMessageProbe);
        tracing::subscriber::with_default(subscriber, || tracing::info!(message = 42_i64));
    }

    #[test]
    fn text_message_does_not_take_a_field_slot() {
        struct InlineProbe;

        impl<S: tracing::Subscriber> tracing_subscriber::Layer<S> for InlineProbe {
            fn on_event(&self, event: &tracing::Event<'_>, _: tracing_subscriber::layer::Context<'_, S>) {
                let mut visitor = TracingFieldVisitor::new(event.metadata().fields());
                event.record(&mut visitor);

                // The message becomes the body, so the one remaining field fits the inline slot.
                assert!(!visitor.fields.spilled());
                assert_eq!(visitor.message.as_deref(), Some("received"));
                assert_eq!(visitor.fields.len(), 1);
            }
        }

        let subscriber = tracing_subscriber::registry().with(InlineProbe);
        tracing::subscriber::with_default(subscriber, || tracing::info!(request_id = 42, "received"));
    }
}
