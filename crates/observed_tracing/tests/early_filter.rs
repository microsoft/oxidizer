// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

#![allow(
    clippy::unwrap_used,
    reason = "Non-production code uses unwrap to fail immediately when a test cannot proceed"
)]

//! Filtering contracts at the caller, bridge, and destination boundaries.

testing_aids::init_tracing!();

use std::cell::Cell;
use std::fmt;
use std::panic::{AssertUnwindSafe, catch_unwind, resume_unwind};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{self, Sender};
use std::sync::{Arc, Mutex, OnceLock};

use data_privacy::RedactionEngine;
use log::LevelFilter;
use observed::metadata::EventDescription;
use observed::processing::{EventProcessor, EventView};
use observed::{EventSampler, EventSamplingContext, EventSamplingDecision, FlushError, Severity, Sink, SinkId};
use observed_delayed::DelayedEventProcessor;
use observed_destination_memory::memory_logs;
use observed_otel::{MetricEventProcessor, RedactionPolicy, processor_builder};
use observed_tracing::EnrichedTracingBridge;
use opentelemetry_sdk::Resource;
use opentelemetry_sdk::logs::InMemoryLogExporter;
use opentelemetry_sdk::metrics::SdkMeterProvider;
use performables::arc::Arc as PerformableArc;
use tick::SimpleClock;
use tracing::{Dispatch, Event, Level, Subscriber, dispatcher, event, subscriber};
use tracing_subscriber::layer::Context;
use tracing_subscriber::prelude::*;
use tracing_subscriber::{Layer, registry};

/// Separates caller field evaluation from the bridge's eager formatting.
#[derive(Default)]
struct WorkProbe {
    expressions: Cell<usize>,
    formatting: Cell<usize>,
}

impl WorkProbe {
    fn value(&self) -> DebugProbe<'_> {
        self.expressions.set(self.expressions.get() + 1);
        DebugProbe(&self.formatting)
    }

    fn assert_counts(&self, expressions: usize, formatting: usize) {
        assert_eq!((self.expressions.get(), self.formatting.get()), (expressions, formatting));
    }
}

/// Counts only actual formatting, not construction of a tracing field value.
struct DebugProbe<'a>(&'a Cell<usize>);

impl fmt::Debug for DebugProbe<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.set(self.0.get() + 1);
        f.write_str("detail")
    }
}

/// Shares captured metadata with assertions outside subscriber scopes.
type RecordedEvents = Arc<Mutex<Vec<EventDescription>>>;

/// Records accepted metadata while allowing interest to vary independently.
struct ProbeProcessor {
    interest: Box<dyn Fn(&EventDescription) -> bool + Send + Sync>,
    events: RecordedEvents,
}

impl EventProcessor for ProbeProcessor {
    fn is_interested(&self, description: &EventDescription) -> bool {
        (self.interest)(description)
    }

    fn process(&self, event: &EventView<'_>) {
        self.events.lock().unwrap().push(event.description());
    }

    fn flush(&self) -> Result<(), FlushError> {
        Ok(())
    }
}

/// Exercises real destination interest without the SDK's delivery-time clock.
struct RecordingLogProcessor {
    processor: PerformableArc<dyn EventProcessor>,
    events: RecordedEvents,
}

impl EventProcessor for RecordingLogProcessor {
    fn is_interested(&self, description: &EventDescription) -> bool {
        self.processor.is_interested(description)
    }

    fn process(&self, event: &EventView<'_>) {
        // Replay sends buffered events to every processor, including destinations
        // that reject them. Use their real interest query at the recording boundary.
        let description = event.description();
        if self.is_interested(&description) {
            self.events.lock().unwrap().push(description);
        }
    }

    fn flush(&self) -> Result<(), FlushError> {
        self.processor.flush()
    }
}

/// Returns SDK ownership to the test instead of dropping it under tracing locks.
struct ScopedSdkProcessor {
    processor: Option<PerformableArc<dyn EventProcessor>>,
    release: Sender<PerformableArc<dyn EventProcessor>>,
}

impl EventProcessor for ScopedSdkProcessor {
    fn is_interested(&self, description: &EventDescription) -> bool {
        self.processor.as_ref().unwrap().is_interested(description)
    }

    fn process(&self, event: &EventView<'_>) {
        self.processor.as_ref().unwrap().process(event);
    }

    fn flush(&self) -> Result<(), FlushError> {
        self.processor.as_ref().unwrap().flush()
    }
}

impl Drop for ScopedSdkProcessor {
    fn drop(&mut self) {
        // The receiving scope remains alive through every wrapper's destruction.
        // Sending is nonblocking, so a registry rebuild never waits for the test.
        self.release.send(self.processor.take().unwrap()).unwrap();
    }
}

/// Runs SDK destructors on the test thread after all scoped owners release them.
fn with_sdk_processors(processors: Vec<PerformableArc<dyn EventProcessor>>, test: impl FnOnce(Vec<PerformableArc<dyn EventProcessor>>)) {
    let expected = processors.len();
    let (release, released) = mpsc::channel();
    let processors = processors
        .into_iter()
        .map(|processor| {
            PerformableArc::new(ScopedSdkProcessor {
                processor: Some(processor),
                release: release.clone(),
            })
            .coerce::<dyn EventProcessor>(|processor| processor)
        })
        .collect();
    drop(release);

    // Unwind the callback's sinks and subscribers before receiving, even when an
    // assertion fails. A tracing registry temporary may release its owner later.
    // No receiver disappears early, and no SDK destructor runs on that registry.
    let outcome = catch_unwind(AssertUnwindSafe(|| test(processors)));
    let released = released.into_iter().map(drop).count();
    assert_eq!(released, expected);
    if let Err(panic) = outcome {
        resume_unwind(panic);
    }
}

fn sink(processors: Vec<Arc<dyn EventProcessor>>) -> Sink {
    Sink::builder(SinkId::new("early-filter"))
        .processors(processors)
        .clock(SimpleClock::new_frozen())
        .build()
}

fn probe_sink(interest: impl Fn(&EventDescription) -> bool + Send + Sync + 'static) -> (Sink, RecordedEvents) {
    let events = Arc::new(Mutex::new(Vec::new()));
    let sink = sink(vec![Arc::new(ProbeProcessor {
        interest: Box::new(interest),
        events: Arc::clone(&events),
    })]);
    (sink, events)
}

/// Gives each test real destination interest with scoped SDK teardown.
fn with_log_processors(level: LevelFilter, test: impl FnOnce(Vec<PerformableArc<dyn EventProcessor>>, RecordedEvents)) {
    let processors = processor_builder()
        .log(memory_logs(InMemoryLogExporter::default()).level(level))
        .redaction(RedactionPolicy::new())
        .resource(Resource::builder_empty().build())
        .build()
        .unwrap();
    let events = Arc::new(Mutex::new(Vec::new()));
    with_sdk_processors(processors, |processors| {
        let processors = processors
            .into_iter()
            .map(|processor| {
                PerformableArc::new(RecordingLogProcessor {
                    processor,
                    events: Arc::clone(&events),
                })
                .coerce::<dyn EventProcessor>(|processor| processor)
            })
            .collect();
        test(processors, events);
    });
}

fn emit_trace(work: &WorkProbe) {
    // Shared callsite deliberately exercises cached tracing registration.
    event!(name: "early.trace", Level::TRACE, detail = ?work.value());
}

fn emit_info(work: &WorkProbe) {
    event!(name: "early.info", Level::INFO, detail = ?work.value());
}

fn bridge_dispatch(bridge: EnrichedTracingBridge, complete: bool) -> Dispatch {
    if complete {
        Dispatch::new(bridge.build_subscriber())
    } else {
        Dispatch::new(registry().with(bridge.build()))
    }
}

#[test]
fn destination_interest_rejects_before_materialization() {
    with_log_processors(LevelFilter::Info, |processors, events| {
        let sink = sink(processors.into_iter().map(PerformableArc::into_std_arc).collect());
        let work = WorkProbe::default();
        subscriber::with_default(EnrichedTracingBridge::new(&sink).build_subscriber(), || {
            emit_trace(&work);
            emit_trace(&work);
            work.assert_counts(0, 0);
            emit_info(&work);
            work.assert_counts(1, 1);
        });
        let events = events.lock().unwrap();
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].log().unwrap().name(), "early.info");
        assert_eq!(events[0].log().unwrap().severity(), Severity::Info);
    });
}

#[test]
fn sinks_without_log_interest_skip_field_work() {
    // Meter-provider teardown also emits diagnostics, so use scoped SDK ownership.
    let metric_processor = PerformableArc::new(MetricEventProcessor::new(
        SdkMeterProvider::builder().with_resource(Resource::builder_empty().build()).build(),
        RedactionEngine::builder().build(),
        None,
    ))
    .coerce::<dyn EventProcessor>(|processor| processor);
    with_sdk_processors(vec![metric_processor], |processors| {
        let (uninterested, events) = probe_sink(|_| false);
        for sink in [
            Sink::noop(),
            uninterested,
            sink(processors.into_iter().map(PerformableArc::into_std_arc).collect()),
        ] {
            let work = WorkProbe::default();
            subscriber::with_default(EnrichedTracingBridge::new(&sink).build_subscriber(), || {
                emit_trace(&work);
                emit_info(&work);
            });
            work.assert_counts(0, 0);
        }
        assert!(events.lock().unwrap().is_empty());
    });
}

#[test]
fn custom_predicate_is_early_dynamic_and_not_repeated_during_dispatch() {
    let (sink, events) = probe_sink(|_| true);
    let enabled = Arc::new(AtomicBool::new(false));
    let calls = Arc::new(AtomicUsize::new(0));
    let bridge = EnrichedTracingBridge::new(&sink)
        .with_filter({
            let enabled = Arc::clone(&enabled);
            let calls = Arc::clone(&calls);
            move |_| {
                // Same-thread observations; these counters do not publish data.
                calls.fetch_add(1, Ordering::Relaxed);
                enabled.load(Ordering::Relaxed)
            }
        })
        .build_subscriber();
    let work = WorkProbe::default();
    subscriber::with_default(bridge, || {
        for (accept, count) in [(false, 0), (true, 1), (false, 1)] {
            // Same-thread flag, independent of synchronization in the subscriber.
            enabled.store(accept, Ordering::Relaxed);
            emit_trace(&work);
            work.assert_counts(count, count);
        }
    });
    // One metadata check per emission, including the accepted event.
    assert_eq!(calls.load(Ordering::Relaxed), 3);
    assert_eq!(events.lock().unwrap().len(), 1);
}

#[test]
fn custom_predicate_rejection_does_not_query_sink_interest() {
    for complete in [true, false] {
        let (sink, _) = probe_sink(|_| panic!("custom-rejected event queried sink interest"));
        let dispatch = bridge_dispatch(EnrichedTracingBridge::new(&sink).with_filter(|_| false), complete);
        dispatcher::with_default(&dispatch, || {
            tracing::trace!("rejected by custom predicate");
        });
    }
}

/// Confirms that bridge admission leaves sampling to the normal emission.
struct SkipFirstEvent(Arc<AtomicUsize>);

impl EventSampler for SkipFirstEvent {
    fn sample(&self, _context: &EventSamplingContext<'_>) -> EventSamplingDecision {
        // Same-thread call count; no data is published through this atomic.
        if self.0.fetch_add(1, Ordering::Relaxed) == 0 {
            EventSamplingDecision::Drop
        } else {
            EventSamplingDecision::Continue
        }
    }
}

#[test]
fn interest_admission_does_not_sample_or_bypass_emission_sampling() {
    for complete in [true, false] {
        let events = Arc::new(Mutex::new(Vec::new()));
        let sampled = Arc::new(AtomicUsize::new(0));
        let sink = Sink::builder("sampled-bridge")
            .processors(vec![Arc::new(ProbeProcessor {
                interest: Box::new(|description| description.log().unwrap().severity() >= Severity::Info),
                events: Arc::clone(&events),
            })])
            .clock(SimpleClock::new_frozen())
            .event_sampler(SkipFirstEvent(Arc::clone(&sampled)))
            .build();
        let dispatch = bridge_dispatch(EnrichedTracingBridge::new(&sink), complete);
        let work = WorkProbe::default();
        dispatcher::with_default(&dispatch, || {
            emit_trace(&work);
            assert_eq!(work.formatting.get(), 0);
            assert_eq!(sampled.load(Ordering::Relaxed), 0);

            emit_info(&work);
            assert_eq!(sampled.load(Ordering::Relaxed), 1);
            assert!(events.lock().unwrap().is_empty());

            emit_info(&work);
            assert_eq!(sampled.load(Ordering::Relaxed), 2);
            assert_eq!(work.formatting.get(), 2);
        });
        assert_eq!(events.lock().unwrap().len(), 1);
    }
}

#[test]
fn once_initialized_processor_can_start_accepting_a_registered_callsite() {
    let initialized = Arc::new(OnceLock::new());
    let (sink, events) = probe_sink({
        let initialized = Arc::clone(&initialized);
        move |_| initialized.get().is_some()
    });
    let work = WorkProbe::default();
    subscriber::with_default(EnrichedTracingBridge::new(&sink).build_subscriber(), || {
        emit_trace(&work);
        work.assert_counts(0, 0);
        initialized.set(()).unwrap();
        emit_trace(&work);
        work.assert_counts(1, 1);
    });
    assert_eq!(events.lock().unwrap().len(), 1);
}

#[test]
fn delayed_processor_buffers_then_uses_current_destination_interest() {
    with_log_processors(LevelFilter::Info, |processors, events| {
        // One buffered event is sufficient to exercise replay and live forwarding.
        let (delayed, initialize) = DelayedEventProcessor::new(1, RedactionEngine::builder().build());
        let sink = sink(vec![Arc::new(delayed)]);
        let work = WorkProbe::default();
        subscriber::with_default(EnrichedTracingBridge::new(&sink).build_subscriber(), || {
            emit_trace(&work);
            work.assert_counts(1, 1);
            let report = initialize.initialize(processors);
            assert_eq!(report.replayed, 1);
            assert_eq!(report.dropped, 0);
            assert!(events.lock().unwrap().is_empty());
            emit_trace(&work);
            work.assert_counts(1, 1);
            emit_info(&work);
            work.assert_counts(2, 2);
        });
        let events = events.lock().unwrap();
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].log().unwrap().name(), "early.info");
        assert_eq!(events[0].log().unwrap().severity(), Severity::Info);
    });
}

#[test]
fn trace_destination_preserves_buffered_and_live_events() {
    with_log_processors(LevelFilter::Info, |mut processors, info_events| {
        with_log_processors(LevelFilter::Trace, |trace_processors, trace_events| {
            let (delayed, initialize) = DelayedEventProcessor::new(1, RedactionEngine::builder().build());
            let sink = sink(vec![Arc::new(delayed)]);
            processors.extend(trace_processors);
            let work = WorkProbe::default();
            subscriber::with_default(EnrichedTracingBridge::new(&sink).build_subscriber(), || {
                emit_trace(&work);
                let report = initialize.initialize(processors);
                assert_eq!(report.replayed, 1);
                assert!(info_events.lock().unwrap().is_empty());
                assert_eq!(trace_events.lock().unwrap().len(), 1);
                emit_trace(&work);
                emit_info(&work);
                work.assert_counts(3, 3);
            });
            let info_events = info_events.lock().unwrap();
            assert_eq!(info_events.len(), 1);
            assert_eq!(info_events[0].log().unwrap().name(), "early.info");
            let trace_events = trace_events.lock().unwrap();
            assert_eq!(
                trace_events.iter().map(|event| event.log().unwrap().name()).collect::<Vec<_>>(),
                ["early.trace", "early.trace", "early.info"]
            );
        });
    });
}

#[test]
fn scoped_sdk_ownership_releases_processors_even_when_assertions_unwind() {
    for should_panic in [false, true] {
        let processor = Arc::new(ProbeProcessor {
            interest: Box::new(|_| false),
            events: Arc::new(Mutex::new(Vec::new())),
        });
        let lifetime = Arc::downgrade(&processor);
        let processor = PerformableArc::from_std(processor).coerce::<dyn EventProcessor>(|processor| processor);
        let outcome = catch_unwind(AssertUnwindSafe(|| {
            with_sdk_processors(vec![processor], |processors| {
                let sink = sink(processors.into_iter().map(PerformableArc::into_std_arc).collect());
                let _dispatch = Dispatch::new(EnrichedTracingBridge::new(&sink).build_subscriber());
                assert!(!should_panic, "exercise fixture cleanup on assertion failure");
            });
        }));
        assert_eq!(outcome.is_err(), should_panic);
        assert!(lifetime.upgrade().is_none());
    }
}

/// Receives tracing events without recording their fields.
struct SiblingLayer(Arc<AtomicUsize>);

impl<S: Subscriber> Layer<S> for SiblingLayer {
    fn on_event(&self, _: &Event<'_>, _: Context<'_, S>) {
        // Counts only; no other data is published through this atomic.
        self.0.fetch_add(1, Ordering::Relaxed);
    }
}

#[test]
fn rejection_does_not_suppress_an_interested_sibling_layer() {
    let (sink, events) = probe_sink(|_| false);
    let received = Arc::new(AtomicUsize::new(0));
    let work = WorkProbe::default();
    let subscriber = registry()
        .with(EnrichedTracingBridge::new(&sink).build())
        .with(SiblingLayer(Arc::clone(&received)));
    subscriber::with_default(subscriber, || emit_trace(&work));
    // Tracing builds fields for the sibling, but the bridge must not format them.
    work.assert_counts(1, 0);
    assert_eq!(received.load(Ordering::Relaxed), 1);
    assert!(events.lock().unwrap().is_empty());

    let subscriber = registry()
        .with(SiblingLayer(Arc::clone(&received)))
        .with(EnrichedTracingBridge::new(&sink).build());
    subscriber::with_default(subscriber, || emit_trace(&work));
    work.assert_counts(2, 0);
    assert_eq!(received.load(Ordering::Relaxed), 2);
}

#[test]
fn nested_span_in_field_cannot_bypass_layered_rejection() {
    for (predicate_accepts, sink_accepts) in [(false, true), (true, false)] {
        for sibling_first in [true, false] {
            let (sink, events) = probe_sink(move |_| sink_accepts);
            let calls = Arc::new(AtomicUsize::new(0));
            let bridge = EnrichedTracingBridge::new(&sink).with_filter({
                let calls = Arc::clone(&calls);
                move |_| {
                    // Same-thread observations; this counter publishes no data.
                    calls.fetch_add(1, Ordering::Relaxed);
                    predicate_accepts
                }
            });
            let received = Arc::new(AtomicUsize::new(0));
            let sibling = SiblingLayer(Arc::clone(&received));
            let dispatch = if sibling_first {
                Dispatch::new(registry().with(sibling).with(bridge.build()))
            } else {
                Dispatch::new(registry().with(bridge.build()).with(sibling))
            };
            let work = WorkProbe::default();
            dispatcher::with_default(&dispatch, || {
                tracing::info!(detail = ?{
                    let _span = tracing::info_span!("field_work");
                    work.value()
                });
            });
            work.assert_counts(1, 0);
            assert_eq!(calls.load(Ordering::Relaxed), 1);
            assert_eq!(received.load(Ordering::Relaxed), 1);
            assert!(events.lock().unwrap().is_empty());
        }
    }
}

#[test]
fn sibling_bridges_filter_independently() {
    let (uninterested, rejected) = probe_sink(|_| false);
    let (interested, accepted) = probe_sink(|_| true);
    let work = WorkProbe::default();
    let subscriber = registry()
        .with(EnrichedTracingBridge::new(&uninterested).build())
        .with(EnrichedTracingBridge::new(&interested).build());
    subscriber::with_default(subscriber, || emit_trace(&work));
    work.assert_counts(1, 1);
    assert!(rejected.lock().unwrap().is_empty());
    assert_eq!(accepted.lock().unwrap().len(), 1);
}

#[test]
fn layered_bridge_observes_dynamic_interest_without_formatting_rejected_events() {
    let initialized = Arc::new(OnceLock::new());
    let (sink, events) = probe_sink({
        let initialized = Arc::clone(&initialized);
        move |_| initialized.get().is_some()
    });
    let enabled = Arc::new(AtomicBool::new(true));
    let calls = Arc::new(AtomicUsize::new(0));
    let bridge = EnrichedTracingBridge::new(&sink).with_filter({
        let enabled = Arc::clone(&enabled);
        let calls = Arc::clone(&calls);
        move |_| {
            // Same-thread counters/flag; these do not publish other data.
            calls.fetch_add(1, Ordering::Relaxed);
            enabled.load(Ordering::Relaxed)
        }
    });
    let work = WorkProbe::default();
    subscriber::with_default(registry().with(bridge.build()), || {
        emit_trace(&work);
        assert_eq!(work.formatting.get(), 0);
        initialized.set(()).unwrap();
        emit_trace(&work);
        assert_eq!(work.formatting.get(), 1);
        // Same-thread flag, independent of subscriber synchronization.
        enabled.store(false, Ordering::Relaxed);
        emit_trace(&work);
        assert_eq!(work.formatting.get(), 1);
    });
    assert_eq!(calls.load(Ordering::Relaxed), 3);
    assert_eq!(events.lock().unwrap().len(), 1);
}

#[test]
fn complete_subscriber_gates_later_added_layers() {
    let (sink, events) = probe_sink(|description| description.log().unwrap().severity() >= Severity::Info);
    let received = Arc::new(AtomicUsize::new(0));
    let work = WorkProbe::default();
    let subscriber = EnrichedTracingBridge::new(&sink)
        .build_subscriber()
        .with(SiblingLayer(Arc::clone(&received)));
    subscriber::with_default(subscriber, || {
        emit_trace(&work);
        work.assert_counts(0, 0);
        emit_info(&work);
        work.assert_counts(1, 1);
    });
    assert_eq!(received.load(Ordering::Relaxed), 1);
    assert_eq!(events.lock().unwrap().len(), 1);
}

#[test]
fn spans_do_not_query_event_interest_or_the_custom_predicate() {
    for complete in [true, false] {
        let (sink, _) = probe_sink(|_| panic!("span queried event interest"));
        let dispatch = bridge_dispatch(
            EnrichedTracingBridge::new(&sink).with_filter(|_| panic!("span queried event predicate")),
            complete,
        );
        dispatcher::with_default(&dispatch, || {
            let span = tracing::trace_span!("request", request_id = 42);
            assert!(!span.is_disabled());
            let _entered = span.enter();
            assert_eq!(tracing::Span::current().id(), span.id());
        });
    }
}

#[test]
fn filtering_and_dispatch_share_log_only_metadata() {
    for complete in [true, false] {
        let (sink, events) = probe_sink(|description| {
            assert_description(description);
            true
        });
        let dispatch = bridge_dispatch(EnrichedTracingBridge::new(&sink), complete);
        dispatcher::with_default(&dispatch, || {
            event!(name: "metadata.control", Level::WARN, "body");
        });
        let events = events.lock().unwrap();
        assert_eq!(events.len(), 1);
        assert_description(&events[0]);
    }
}

fn assert_description(description: &EventDescription) {
    assert_eq!(description.name(), "metadata.control");
    assert!(description.type_id().is_none());
    assert!(!description.is_disabled());
    assert!(!description.contains_metrics());
    assert!(description.metric().is_none());
    let log = description.log().unwrap();
    assert_eq!(log.name(), "metadata.control");
    assert_eq!(log.severity(), Severity::Warn);
    assert!(log.body().is_none());
}
