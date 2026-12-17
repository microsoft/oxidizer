// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Tests for [`observed_delayed::DelayedEventProcessor`] buffering, replay,
//! and `OTel` pipeline integration.

use std::error::Error;
use std::sync::Mutex;
use std::sync::mpsc::{self, Receiver, Sender, SyncSender};

use data_privacy::simple_redactor::{SimpleRedactor, SimpleRedactorMode};
use data_privacy::{DataClass, RedactionEngine};
use observed::enrichment::EnrichFnExt;
use observed::metadata::{EventDescription, InstrumentKind};
use observed::processing::{EventProcessor, EventView};
use observed::{Enrichment, FlushError, Severity, Sink, SinkFlushError, SinkId, Value, emit, event};
use observed_delayed::{DelayedEventProcessor, DelayedInitSender};
use observed_destination_memory::{memory_logs, memory_metrics};
use observed_testing::{CapturedEvent, ExpectedEvent, MockProcessor};
use opentelemetry_sdk::logs::InMemoryLogExporter;
use opentelemetry_sdk::metrics::InMemoryMetricExporter;
use opentelemetry_sdk::metrics::data::{AggregatedMetrics, MetricData, ResourceMetrics, ScopeMetrics};
use performables::arc::Arc;
use performables::sync::mutex::Mutex as PerformablesMutex;

static KEY: SinkId = SinkId::new("delayed-test");

const SECRET: DataClass = DataClass::new("test", "secret");

#[event("delayed.ping")]
#[info("ping")]
struct Ping {
    #[unredacted]
    n: i64,
}

#[event("delayed.request")]
#[info("request")]
#[histogram(duration_ms, name = "delayed.request.duration")]
struct RequestEvent {
    #[unredacted]
    duration_ms: f64,
    #[unredacted]
    #[dimension(metric = "status")]
    status: i64,
}

#[event("delayed.counter")]
#[info]
#[counter]
struct CounterEvent {
    #[unredacted]
    #[dimension(metric = "region")]
    region: &'static str,
}

#[event("delayed.sign_in")]
#[info("sign in")]
#[counter]
struct SignIn {
    #[data_class(SECRET)]
    #[dimension(metric = "user")]
    user: &'static str,
}

#[derive(Enrichment)]
struct Session {
    #[dimension(log = "session.id")]
    #[data_class(SECRET)]
    session_id: &'static str,
}

fn delayed_emitter(capacity: usize) -> (Sink, Arc<dyn EventProcessor>, observed_delayed::DelayedInitSender) {
    delayed_emitter_with_engine(capacity, RedactionEngine::builder().build())
}

fn delayed_emitter_with_engine(
    capacity: usize,
    engine: RedactionEngine,
) -> (Sink, Arc<dyn EventProcessor>, observed_delayed::DelayedInitSender) {
    let (processor, init) = DelayedEventProcessor::new(capacity, engine);
    let processor = event_processor(processor);
    let sink = Sink::builder(KEY)
        .processors(vec![Arc::into_std_arc(Arc::clone(&processor))])
        .clock(tick::SimpleClock::new_frozen())
        .build();
    (sink, processor, init)
}

fn event_processor(processor: impl EventProcessor + 'static) -> Arc<dyn EventProcessor> {
    Arc::new(processor).coerce::<dyn EventProcessor>(|arc| arc)
}

/// Builds an engine that applies `mode` to `SECRET` values.
fn secret_engine(mode: SimpleRedactorMode) -> RedactionEngine {
    RedactionEngine::builder()
        .add_class_redactor(SECRET, SimpleRedactor::with_mode(mode))
        .build()
}

#[expect(clippy::panic, reason = "test helper: a missing metric is a test failure")]
fn find_metric<'a>(metrics: &'a [ResourceMetrics], name: &str) -> &'a opentelemetry_sdk::metrics::data::Metric {
    metrics
        .iter()
        .flat_map(ResourceMetrics::scope_metrics)
        .flat_map(ScopeMetrics::metrics)
        .find(|m| m.name() == name)
        .unwrap_or_else(|| panic!("expected metric {name}"))
}

/// An inner processor that pauses on its first event until the test releases
/// it, and records how many events it had processed at each flush.
struct PausingProcessor {
    events: MockProcessor,
    paused: SyncSender<()>,
    release: Mutex<Option<Receiver<()>>>,
    flushed_after: Mutex<Vec<usize>>,
}

impl PausingProcessor {
    /// Returns the processor, a receiver that signals the pause, and a sender that ends it.
    fn new() -> (Arc<Self>, Receiver<()>, Sender<()>) {
        let (paused, paused_rx) = mpsc::sync_channel(0);
        let (release_tx, release) = mpsc::channel();
        let processor = Arc::new(Self {
            events: MockProcessor::new(),
            paused,
            release: Mutex::new(Some(release)),
            flushed_after: Mutex::new(Vec::new()),
        });
        (processor, paused_rx, release_tx)
    }
}

#[expect(clippy::unwrap_used, reason = "test fixture failures use unwrap for concise backtraces")]
impl EventProcessor for PausingProcessor {
    fn is_interested(&self, _description: &EventDescription) -> bool {
        true
    }

    fn process(&self, event: &EventView<'_>) {
        self.events.process(event);
        let release = self.release.lock().unwrap().take();
        if let Some(release) = release {
            self.paused.send(()).unwrap();
            release.recv().unwrap();
        }
    }

    fn flush(&self) -> Result<(), FlushError> {
        self.flushed_after.lock().unwrap().push(self.events.len());
        Ok(())
    }
}

/// A field value whose first conversion signals the test and waits until the
/// test resumes it, so that an emitter pauses inside capture.
#[derive(Clone)]
struct PausingValue {
    capturing: SyncSender<()>,
    resume: Arc<Mutex<Option<Receiver<()>>>>,
}

#[expect(
    clippy::fallible_impl_from,
    clippy::unwrap_used,
    reason = "test fixture failures use unwrap for concise backtraces"
)]
impl From<PausingValue> for Value {
    fn from(value: PausingValue) -> Self {
        let resume = value.resume.lock().unwrap().take();
        if let Some(resume) = resume {
            value.capturing.send(()).unwrap();
            resume.recv().unwrap();
        }
        0i64.into()
    }
}

#[event("delayed.paused_capture")]
#[info("paused capture")]
struct PausedCapture {
    #[unredacted]
    value: PausingValue,
}

#[derive(Clone)]
struct InitializingValue {
    init: Arc<PerformablesMutex<Option<DelayedInitSender>>>,
    mock: MockProcessor,
}

impl From<InitializingValue> for Value {
    fn from(value: InitializingValue) -> Self {
        let init = value.init.lock().take();
        if let Some(init) = init {
            init.initialize([event_processor(value.mock)]);
        }
        42i64.into()
    }
}

#[event("delayed.init-during-capture")]
#[info]
struct InitializingEvent {
    #[unredacted]
    value: InitializingValue,
    #[data_class(SECRET)]
    user: &'static str,
}

#[test]
fn initialization_during_capture_delivers_the_live_event_once() {
    let (processor, init) = DelayedEventProcessor::new(2, RedactionEngine::builder().build());
    let sink = Sink::builder(SinkId::new("delayed-init-during-capture"))
        .processors(vec![Arc::into_std_arc(event_processor(processor))])
        .clock(tick::SimpleClock::new_frozen())
        .build();
    let mock = MockProcessor::with_redaction_engine(
        RedactionEngine::builder()
            .add_class_redactor(SECRET, SimpleRedactor::with_mode(SimpleRedactorMode::Insert("destination".into())))
            .build(),
    );

    // Capturing the value initializes the processor, so the live event takes the forwarding path.
    emit!(
        sink,
        InitializingEvent {
            value: InitializingValue {
                init: Arc::new(PerformablesMutex::new(Some(init))),
                mock: mock.clone(),
            },
            user: "alice",
        }
    );

    assert_eq!(
        mock.events(),
        [ExpectedEvent::new("delayed.init-during-capture", Severity::Info)
            .dimension("value", 42i64)
            .dimension("user", "destination")]
    );
}

#[test]
fn zero_capacity_drops_pre_init_events_without_blocking_flush() {
    let (processor, init) = DelayedEventProcessor::new(0, RedactionEngine::builder().build());
    processor.flush().unwrap();
    let sink = Sink::builder(SinkId::new("delayed-zero-capacity"))
        .processors(vec![Arc::into_std_arc(event_processor(processor))])
        .clock(tick::SimpleClock::new_frozen())
        .build();
    emit!(sink, Ping { n: 1 });

    let mock = MockProcessor::new();
    let report = init.initialize([event_processor(mock.clone())]);

    assert_eq!((report.replayed, report.dropped, mock.len()), (0, 1, 0));
}

#[test]
fn buffers_then_replays_with_exact_values() {
    let (sink, _processor, init) = delayed_emitter(8);

    emit!(sink, Ping { n: 1 });
    emit!(sink, Ping { n: 2 });
    emit!(sink, Ping { n: 3 });

    let mock = MockProcessor::new();
    let report = init.initialize(std::iter::once(event_processor(mock.clone())));
    assert_eq!(report.replayed, 3);
    assert_eq!(report.dropped, 0);

    let events = mock.events();
    assert_eq!(events.len(), 3);

    let expected = ExpectedEvent::new("delayed.ping", Severity::Info).body("ping").dimension("n", 1i64);
    assert_eq!(events[0], expected);

    assert_eq!(
        events[1],
        ExpectedEvent::new("delayed.ping", Severity::Info).body("ping").dimension("n", 2i64),
    );
    assert_eq!(
        events[2],
        ExpectedEvent::new("delayed.ping", Severity::Info).body("ping").dimension("n", 3i64),
    );
}

#[test]
fn post_init_events_forwarded_with_exact_values() {
    let (sink, _processor, init) = delayed_emitter(8);

    let mock = MockProcessor::new();
    let report = init.initialize(std::iter::once(event_processor(mock.clone())));
    assert_eq!(report.replayed, 0);
    assert_eq!(report.dropped, 0);

    emit!(sink, Ping { n: 42 });

    assert_eq!(
        mock.single_event(),
        ExpectedEvent::new("delayed.ping", Severity::Info)
            .body("ping")
            .dimension("n", 42i64),
    );
}

#[test]
fn overflow_drops_oldest_and_reports() {
    let (sink, _processor, init) = delayed_emitter(2);

    emit!(sink, Ping { n: 1 });
    emit!(sink, Ping { n: 2 });
    emit!(sink, Ping { n: 3 });

    let mock = MockProcessor::new();
    let report = init.initialize(std::iter::once(event_processor(mock.clone())));
    assert_eq!(report.replayed, 2);
    assert_eq!(report.dropped, 1);

    // Oldest event (n=1) was dropped; n=2 and n=3 survive.
    let [evt1, evt2] = <[_; 2]>::try_from(mock.events()).expect("expected 2 events");
    assert_eq!(
        evt1,
        ExpectedEvent::new("delayed.ping", Severity::Info).body("ping").dimension("n", 2i64),
    );
    assert_eq!(
        evt2,
        ExpectedEvent::new("delayed.ping", Severity::Info).body("ping").dimension("n", 3i64),
    );
}

#[test]
fn heavy_overflow_reports_all_drops() {
    let (sink, _processor, init) = delayed_emitter(1);

    for i in 0..10 {
        emit!(sink, Ping { n: i });
    }

    let mock = MockProcessor::new();
    let report = init.initialize(std::iter::once(event_processor(mock.clone())));
    assert_eq!(report.replayed, 1);
    assert_eq!(report.dropped, 9);

    // Only the last event survives.
    assert_eq!(mock.single_event().dimensions(), vec![("n".to_owned(), Value::from(9i64))],);
}

#[test]
fn metric_fields_survive_capture_replay() {
    let (sink, _processor, init) = delayed_emitter(8);

    emit!(
        sink,
        RequestEvent {
            duration_ms: 42.5,
            status: 200
        }
    );

    let mock = MockProcessor::new();
    let report = init.initialize(std::iter::once(event_processor(mock.clone())));
    assert_eq!(report.replayed, 1);

    let event = mock.single_event();
    assert_eq!(
        event,
        ExpectedEvent::new("delayed.request", Severity::Info)
            .body("request")
            .dimension("duration_ms", 42.5)
            .dimension("status", 200i64)
            .metric(),
    );

    let field_metrics = event.field_metrics();
    assert_eq!(field_metrics.len(), 1);
    assert_eq!(field_metrics[0].field_key(), "duration_ms");
    assert_eq!(field_metrics[0].metric().instrument_name(), "delayed.request.duration");
    assert_eq!(field_metrics[0].metric().kind(), InstrumentKind::Histogram);
    assert!((field_metrics[0].value() - 42.5).abs() < 1e-9);

    assert_eq!(event.dimensions(), vec![("status".to_owned(), Value::from(200i64))],);
}

#[test]
fn event_level_counter_survives_capture_replay() {
    let (sink, _processor, init) = delayed_emitter(8);

    emit!(sink, CounterEvent { region: "westus2" });

    let mock = MockProcessor::new();
    let report = init.initialize(std::iter::once(event_processor(mock.clone())));
    assert_eq!(report.replayed, 1);

    let event = mock.single_event();
    assert_eq!(
        event,
        ExpectedEvent::new("delayed.counter", Severity::Info)
            .dimension("region", "westus2")
            .metric(),
    );

    assert_eq!(event.event_metric().unwrap().kind(), InstrumentKind::Counter,);
}

#[test]
fn replay_delivers_classified_fields_redacted_at_capture() {
    // The delayed processor tags each classified value once, while it buffers the event.
    let (sink, _processor, init) = delayed_emitter_with_engine(8, secret_engine(SimpleRedactorMode::PassthroughAndTag));
    emit!(sink, SignIn { user: "alice" });

    // The inner engine replaces any value that it redacts, so a second redaction would show.
    let mock = MockProcessor::with_redaction_engine(secret_engine(SimpleRedactorMode::Insert("redacted again".into())));
    init.initialize(std::iter::once(event_processor(mock.clone())));

    // The replayed event keeps its log and metric signals and the single capture-time tag.
    assert_eq!(
        mock.single_event(),
        ExpectedEvent::new("delayed.sign_in", Severity::Info)
            .body("sign in")
            .dimension("user", "<test/secret:alice>")
            .metric()
    );
}

#[test]
fn replay_keeps_enrichment_captured_inside_its_scope() {
    let (sink, _processor, init) = delayed_emitter_with_engine(8, secret_engine(SimpleRedactorMode::PassthroughAndTag));

    // The scope ends before initialization, so replay can only use the captured enrichment.
    (|| emit!(sink, Ping { n: 1 })).enrich(&sink, Session { session_id: "s-1" })();

    let mock = MockProcessor::new();
    init.initialize(std::iter::once(event_processor(mock.clone())));

    assert_eq!(
        mock.single_event(),
        ExpectedEvent::new("delayed.ping", Severity::Info)
            .body("ping")
            .dimension("n", 1i64)
            .dimension("session.id", "<test/secret:s-1>")
    );
}

#[test]
fn multiple_processors_all_receive_replayed_and_live_events() {
    let (sink, _processor, init) = delayed_emitter(8);

    emit!(sink, Ping { n: 1 });

    let a = MockProcessor::new();
    let b = MockProcessor::new();
    let report = init.initialize([event_processor(a.clone()), event_processor(b.clone())]);
    assert_eq!(report.replayed, 1);

    emit!(sink, Ping { n: 2 });

    let [a1, a2] = <[_; 2]>::try_from(a.events()).expect("expected 2 events in a");
    let [b1, b2] = <[_; 2]>::try_from(b.events()).expect("expected 2 events in b");

    let ping1 = ExpectedEvent::new("delayed.ping", Severity::Info).body("ping").dimension("n", 1i64);
    let ping2 = ExpectedEvent::new("delayed.ping", Severity::Info).body("ping").dimension("n", 2i64);

    assert_eq!(a1, ping1);
    assert_eq!(a2, ping2);
    assert_eq!(b1, ping1);
    assert_eq!(b2, ping2);
}

#[test]
fn mixed_interest_processors_filter_replayed_and_live_events() {
    let (sink, _processor, init) = delayed_emitter(8);

    emit!(sink, Ping { n: 1 });

    let interested = MockProcessor::with_filter(EventDescription::is_log);
    let uninterested = MockProcessor::with_filter(EventDescription::contains_metrics);
    let report = init.initialize([event_processor(uninterested.clone()), event_processor(interested.clone())]);
    assert_eq!(report.replayed, 1);
    assert_eq!(report.dropped, 0);

    emit!(sink, Ping { n: 2 });

    assert_eq!(
        interested.events(),
        [
            ExpectedEvent::new("delayed.ping", Severity::Info).body("ping").dimension("n", 1i64),
            ExpectedEvent::new("delayed.ping", Severity::Info).body("ping").dimension("n", 2i64),
        ],
    );
    assert!(uninterested.is_empty());
}

#[test]
fn initialize_with_empty_buffer_and_no_processors() {
    let (_emitter, processor, init) = delayed_emitter(8);
    let description = EventDescription::new("delayed.ping", None, None, None, false, false);
    assert!(processor.is_interested(&description));

    let report = init.initialize(std::iter::empty::<Arc<dyn EventProcessor>>());
    assert_eq!(report.replayed, 0);
    assert_eq!(report.dropped, 0);
    assert!(!processor.is_interested(&description));
}

#[test]
fn flush_before_initialization_reports_buffered_events() {
    let (sink, processor, _init) = delayed_emitter(8);
    emit!(sink, Ping { n: 1 });
    emit!(sink, Ping { n: 2 });

    // Buffered events have no destination yet, so a flush cannot deliver them.
    let err = processor.flush().unwrap_err();

    assert_eq!(err.processor(), "delayed");
    assert_eq!(err.source().unwrap().to_string(), "buffered events waiting for initialization: 2");
}

#[test]
fn dropping_the_sender_without_initialization_stops_accepting_events() {
    let (processor, init) = DelayedEventProcessor::new(8, RedactionEngine::builder().build());
    let processor = Arc::new(processor);
    let sink = Sink::builder(KEY)
        .processors(vec![Arc::into_std_arc(
            Arc::clone(&processor).coerce::<dyn EventProcessor>(|arc| arc),
        )])
        .clock(tick::SimpleClock::new_frozen())
        .build();
    emit!(sink, Ping { n: 1 });

    // Without the sender, nothing can ever deliver buffered or later events.
    drop(init);

    let description = EventDescription::new("delayed.ping", None, None, None, false, false);
    assert!(!processor.is_interested(&description));
    // `Debug` is the only public view of the discarded buffer and its count.
    let state = format!("{:?}", *processor);
    assert!(state.contains("buffered: 0, capacity: 8, dropped: 1"), "{state}");
    // The discarded events no longer wait for delivery, so a flush has nothing to report.
    processor.flush().unwrap();
}

#[test]
fn replay_and_concurrent_emits_deliver_every_event_once() {
    use std::thread;

    let (sink, _processor, init) = delayed_emitter(1024);
    for n in 0..100 {
        emit!(sink, Ping { n });
    }

    let (processor, paused, release) = PausingProcessor::new();
    let inner = Arc::clone(&processor).coerce::<dyn EventProcessor>(|arc| arc);
    let replay = thread::spawn(move || init.initialize(std::iter::once(inner)));

    // The replay pauses on its first event, so these emits overlap with it.
    paused.recv().unwrap();
    for n in 100..200 {
        emit!(sink, Ping { n });
    }
    release.send(()).unwrap();
    replay.join().unwrap();

    // New events can overtake buffered ones, but each event arrives exactly once.
    let mut received: Vec<i64> = processor
        .events
        .events()
        .iter()
        .flat_map(CapturedEvent::dimensions)
        .filter_map(|(key, value)| match (key.as_str(), value) {
            ("n", Value::I64(n)) => Some(n),
            _ => None,
        })
        .collect();
    received.sort_unstable();
    assert_eq!(received, (0..200).collect::<Vec<_>>());
}

#[test]
fn flush_during_replay_waits_for_buffered_events() {
    use std::thread;
    let (sink, _processor, init) = delayed_emitter(8);
    emit!(sink, Ping { n: 1 });
    emit!(sink, Ping { n: 2 });

    let (processor, paused, release) = PausingProcessor::new();
    let inner = Arc::clone(&processor).coerce::<dyn EventProcessor>(|arc| arc);
    let replay = thread::spawn(move || init.initialize(std::iter::once(inner)));

    // The replay pauses on the first buffered event and still holds the second one.
    paused.recv().unwrap();

    // A new event skips the paused replay.
    emit!(sink, Ping { n: 3 });

    let (flush_started_tx, flush_started) = mpsc::channel();
    let (flush_done_tx, flush_done) = mpsc::channel();
    let flusher = thread::spawn(move || {
        flush_started_tx.send(()).unwrap();
        sink.flush().unwrap();
        flush_done_tx.send(()).unwrap();
    });

    flush_started.recv().unwrap();

    release.send(()).unwrap();
    replay.join().unwrap();
    flusher.join().unwrap();
    testing::recv_with_watchdog(&flush_done).unwrap();

    // The flush saw every event, including the buffered one that arrived after the new event.
    assert_eq!(*processor.flushed_after.lock().unwrap(), [3]);
    assert_eq!(
        processor.events.events(),
        [1i64, 3, 2].map(|n| ExpectedEvent::new("delayed.ping", Severity::Info).body("ping").dimension("n", n))
    );
}

#[test]
fn emit_started_before_initialization_does_not_wait_for_the_replay() {
    use std::thread;
    let (sink, _processor, init) = delayed_emitter(8);
    emit!(sink, Ping { n: 1 });

    // The emitter finds no inner processors and pauses inside capture, before it takes the buffer lock.
    let (capturing_tx, capturing) = mpsc::sync_channel(0);
    let (resume, resume_rx) = mpsc::channel();
    let value = PausingValue {
        capturing: capturing_tx,
        resume: Arc::new(Mutex::new(Some(resume_rx))),
    };
    let (emit_done_tx, emit_done) = mpsc::channel();
    let emitter = thread::spawn(move || {
        emit!(sink, PausedCapture { value });
        emit_done_tx.send(()).unwrap();
    });
    capturing.recv().unwrap();

    // The replay publishes the inner processors and pauses on the buffered event.
    let (processor, paused, release) = PausingProcessor::new();
    let inner = Arc::clone(&processor).coerce::<dyn EventProcessor>(|arc| arc);
    let replay = thread::spawn(move || init.initialize(std::iter::once(inner)));
    paused.recv().unwrap();

    // The emitter finishes while the replay is paused. An inner processor that waits
    // for an emitter during the replay would otherwise wait forever.
    resume.send(()).unwrap();
    testing::recv_with_watchdog(&emit_done).unwrap();

    release.send(()).unwrap();
    replay.join().unwrap();
    emitter.join().unwrap();

    // The emitter found the inner processors when it checked again under the lock, so it forwarded its event live.
    assert_eq!(
        processor.events.events(),
        [
            ExpectedEvent::new("delayed.ping", Severity::Info).body("ping").dimension("n", 1i64),
            ExpectedEvent::new("delayed.paused_capture", Severity::Info)
                .body("paused capture")
                .dimension("value", 0i64),
        ]
    );
}

#[test]
#[cfg_attr(
    miri,
    ignore = "opentelemetry_sdk metric aggregation reads the realtime clock, unavailable under Miri isolation; native and cargo careful runs retain this coverage"
)]
fn histogram_replays_through_otel_metric_pipeline() {
    let (sink, processor, init) = delayed_emitter(64);

    emit!(
        sink,
        RequestEvent {
            duration_ms: 42.5,
            status: 200
        }
    );
    emit!(
        sink,
        RequestEvent {
            duration_ms: 13.0,
            status: 500
        }
    );

    let exporter = InMemoryMetricExporter::default();
    let processors = observed_otel::processor_builder()
        .metric(memory_metrics(exporter.clone()))
        .build()
        .unwrap();

    let report = init.initialize(processors);
    assert_eq!(report.replayed, 2);
    assert_eq!(report.dropped, 0);

    processor.flush().unwrap();
    let metrics = exporter.get_finished_metrics().unwrap();
    let histogram = find_metric(&metrics, "delayed.request.duration");

    let AggregatedMetrics::F64(MetricData::Histogram(h)) = histogram.data() else {
        panic!("expected f64 histogram, got: {histogram:?}");
    };
    assert_eq!(h.data_points().count(), 2);
}

#[test]
#[cfg_attr(
    miri,
    ignore = "opentelemetry_sdk metric aggregation reads the realtime clock, unavailable under Miri isolation; native and cargo careful runs retain this coverage"
)]
fn counter_replays_through_otel_metric_pipeline() {
    let (sink, processor, init) = delayed_emitter(64);

    emit!(sink, CounterEvent { region: "eastus" });
    emit!(sink, CounterEvent { region: "eastus" });
    emit!(sink, CounterEvent { region: "westus2" });

    let exporter = InMemoryMetricExporter::default();
    let processors = observed_otel::processor_builder()
        .metric(memory_metrics(exporter.clone()))
        .build()
        .unwrap();

    let report = init.initialize(processors);
    assert_eq!(report.replayed, 3);
    assert_eq!(report.dropped, 0);

    processor.flush().unwrap();
    let metrics = exporter.get_finished_metrics().unwrap();
    let counter = find_metric(&metrics, "delayed.counter");

    let AggregatedMetrics::F64(MetricData::Sum(sum)) = counter.data() else {
        panic!("expected f64 sum, got: {counter:?}");
    };
    let points: Vec<_> = sum.data_points().collect();
    assert_eq!(points.len(), 2);

    let eastus = points
        .iter()
        .find(|dp| dp.attributes().any(|a| a.key.as_str() == "region" && a.value.as_str() == "eastus"))
        .expect("expected data point for region=eastus");
    assert!((eastus.value() - 2.0).abs() < 1e-9);
}

#[test]
#[cfg_attr(
    miri,
    ignore = "opentelemetry_sdk metric aggregation reads the realtime clock, unavailable under Miri isolation; native and cargo careful runs retain this coverage"
)]
fn post_init_events_flow_through_otel_pipeline() {
    let (sink, processor, init) = delayed_emitter(64);

    let exporter = InMemoryMetricExporter::default();
    let processors = observed_otel::processor_builder()
        .metric(memory_metrics(exporter.clone()))
        .build()
        .unwrap();

    let report = init.initialize(processors);
    assert_eq!(report.replayed, 0);

    emit!(
        sink,
        RequestEvent {
            duration_ms: 99.0,
            status: 200
        }
    );
    processor.flush().unwrap();

    let metrics = exporter.get_finished_metrics().unwrap();
    let histogram = find_metric(&metrics, "delayed.request.duration");

    let AggregatedMetrics::F64(MetricData::Histogram(h)) = histogram.data() else {
        panic!("expected f64 histogram, got: {histogram:?}");
    };
    let dp = h.data_points().next().expect("expected one data point");
    assert!((dp.sum() - 99.0).abs() < 1e-9);
}

#[test]
#[cfg_attr(
    miri,
    ignore = "opentelemetry_sdk log emission reads the realtime clock, unavailable under Miri isolation; native and cargo careful runs retain this coverage"
)]
fn logs_replay_through_otel_pipeline() {
    let (sink, processor, init) = delayed_emitter(64);

    emit!(sink, Ping { n: 7 });

    let exporter = InMemoryLogExporter::default();
    let processors = observed_otel::processor_builder()
        .log(memory_logs(exporter.clone()))
        .build()
        .unwrap();

    let report = init.initialize(processors);
    assert_eq!(report.replayed, 1);

    processor.flush().unwrap();
    assert_eq!(exporter.get_emitted_logs().unwrap().len(), 1);
}

#[test]
#[cfg_attr(
    miri,
    ignore = "opentelemetry_sdk metric aggregation reads the realtime clock, unavailable under Miri isolation; native and cargo careful runs retain this coverage"
)]
fn mixed_buffered_and_live_events_reach_otel() {
    let (sink, processor, init) = delayed_emitter(64);

    emit!(sink, CounterEvent { region: "buffered" });
    emit!(sink, CounterEvent { region: "buffered" });

    let exporter = InMemoryMetricExporter::default();
    let processors = observed_otel::processor_builder()
        .metric(memory_metrics(exporter.clone()))
        .build()
        .unwrap();

    let report = init.initialize(processors);
    assert_eq!(report.replayed, 2);

    emit!(sink, CounterEvent { region: "live" });
    processor.flush().unwrap();

    let metrics = exporter.get_finished_metrics().unwrap();
    let counter = find_metric(&metrics, "delayed.counter");

    let AggregatedMetrics::F64(MetricData::Sum(sum)) = counter.data() else {
        panic!("expected f64 sum, got: {counter:?}");
    };
    let points: Vec<_> = sum.data_points().collect();
    assert_eq!(points.len(), 2);

    let buffered = points
        .iter()
        .find(|dp| {
            dp.attributes()
                .any(|a| a.key.as_str() == "region" && a.value.as_str() == "buffered")
        })
        .expect("expected data point for region=buffered");
    assert!((buffered.value() - 2.0).abs() < 1e-9);

    let live = points
        .iter()
        .find(|dp| dp.attributes().any(|a| a.key.as_str() == "region" && a.value.as_str() == "live"))
        .expect("expected data point for region=live");
    assert!((live.value() - 1.0).abs() < 1e-9);
}

/// The aggregation branch in `DelayedEventProcessor::flush`: every inner
/// failure is reported, not just the first, and the aggregate is reachable as
/// `FlushError("delayed")` -> `SinkFlushError` -> `failures()`.
#[test]
fn flush_reports_every_inner_processor_failure() {
    let (_sink, processor, init) = delayed_emitter(8);

    let inner: Vec<Arc<dyn EventProcessor>> = vec![
        event_processor(MockProcessor::with_flush_error("alpha", "alpha unreachable")),
        event_processor(MockProcessor::with_flush_error("beta", "beta unreachable")),
    ];
    init.initialize(inner);

    let err = processor.flush().expect_err("both inner processors fail to flush");
    assert_eq!(err.processor(), "delayed");

    let aggregate = err
        .source()
        .and_then(<dyn Error + 'static>::downcast_ref::<SinkFlushError>)
        .expect("the aggregate of the inner failures is the cause");

    let names: Vec<_> = aggregate.failures().iter().map(FlushError::processor).collect();
    assert_eq!(names, ["alpha", "beta"]);
}

/// A processor that flushes cleanly contributes no failure, so only the
/// failing one is reported.
#[test]
fn flush_reports_only_the_failing_inner_processor() {
    let (_sink, processor, init) = delayed_emitter(8);

    let inner: Vec<Arc<dyn EventProcessor>> = vec![
        event_processor(MockProcessor::new()),
        event_processor(MockProcessor::with_flush_error("beta", "beta unreachable")),
    ];
    init.initialize(inner);

    let err = processor.flush().expect_err("one inner processor fails to flush");

    let aggregate = err
        .source()
        .and_then(<dyn Error + 'static>::downcast_ref::<SinkFlushError>)
        .expect("the aggregate of the inner failures is the cause");

    let names: Vec<_> = aggregate.failures().iter().map(FlushError::processor).collect();
    assert_eq!(names, ["beta"]);
}

/// Every inner processor flushing cleanly is `Ok`, so the aggregation branch
/// never builds an empty `SinkFlushError`.
#[test]
fn flush_succeeds_when_every_inner_processor_succeeds() {
    let (_sink, processor, init) = delayed_emitter(8);

    let inner: Vec<Arc<dyn EventProcessor>> = vec![event_processor(MockProcessor::new()), event_processor(MockProcessor::new())];
    init.initialize(inner);

    processor.flush().unwrap();
}
