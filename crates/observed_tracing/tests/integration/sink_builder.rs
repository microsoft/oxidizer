// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

#![allow(
    clippy::unwrap_used,
    reason = "Non-production code uses unwrap to fail immediately when a test or demonstration cannot proceed"
)]

//! Public bridge contracts and end-to-end enrichment forwarding to OpenTelemetry.

use std::ops::ControlFlow;
use std::sync::Arc as StdArc;

use observed::enrichment::EnrichFnExt;
use observed::metadata::EventDescription;
use observed::processing::{EventProcessor, EventView};
use observed::{Enrichment, FlushError, Sink, SinkId};
use observed_destination_memory::memory_logs;
use observed_otel::{RedactionPolicy, processor_builder};
use observed_tracing::EnrichedTracingBridge;
use opentelemetry::logs::{AnyValue, Severity};
use opentelemetry_sdk::logs::in_memory_exporter::LogDataWithResource;
use opentelemetry_sdk::logs::{InMemoryLogExporter, SdkLogRecord};
use performables::arc::Arc;
use performables::sync::mutex::Mutex;
use tick::SimpleClock;
use tracing::{Level, event, subscriber};
use tracing_subscriber::layer::SubscriberExt as _;

use crate::support::with_sdk_processors;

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
fn tracing_bridge_preserves_event_names_for_processors() {
    struct NameProcessor(Arc<Mutex<Vec<String>>>);

    impl EventProcessor for NameProcessor {
        fn is_interested(&self, _description: &EventDescription) -> bool {
            true
        }

        fn process(&self, event: &EventView<'_>) {
            self.0.lock().push(event.name().to_owned());
        }

        fn flush(&self) -> Result<(), FlushError> {
            Ok(())
        }
    }

    let names = Arc::new(Mutex::<_>::new(Vec::new()));
    let sink = Sink::builder(SinkId::new("tracing-event-names"))
        .processors(vec![StdArc::new(NameProcessor(Arc::clone(&names)))])
        .clock(SimpleClock::new_frozen())
        .build();
    let subscriber = EnrichedTracingBridge::new(&sink).build_subscriber();

    subscriber::with_default(subscriber, || {
        event!(name: "request.started", Level::INFO, "started");
        event!(name: "request.completed", Level::INFO, "completed");
    });

    assert_eq!(*names.lock(), ["request.started", "request.completed"]);
}

#[test]
fn tracing_bridge_reports_emitting_crate_for_custom_targets() {
    struct CrateProcessor(Arc<Mutex<Vec<Option<String>>>>);

    impl EventProcessor for CrateProcessor {
        fn is_interested(&self, _description: &EventDescription) -> bool {
            true
        }

        fn process(&self, event: &EventView<'_>) {
            self.0.lock().push(event.source_crate().map(std::borrow::Cow::into_owned));
        }

        fn flush(&self) -> Result<(), FlushError> {
            Ok(())
        }
    }

    let crates = Arc::new(Mutex::<_>::new(Vec::new()));
    let sink = Sink::builder(SinkId::new("tracing-source-crate"))
        .processors(vec![StdArc::new(CrateProcessor(Arc::clone(&crates)))])
        .clock(SimpleClock::new_frozen())
        .build();
    let subscriber = EnrichedTracingBridge::new(&sink).build_subscriber();

    // A target names a log category, so it must not replace the emitting crate.
    subscriber::with_default(subscriber, || {
        tracing::info!(target: "custom_target", "custom target");
    });

    // The source crate is the integration target selected by Cargo.
    assert_eq!(*crates.lock(), [Some(env!("CARGO_CRATE_NAME").to_owned())]);
}

#[test]
fn tracing_event_carries_source_location() {
    type CapturedLocation = (Option<String>, Option<String>, Option<u32>);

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

        fn flush(&self) -> Result<(), FlushError> {
            Ok(())
        }
    }

    let captured = Arc::new(Mutex::<_>::new(None));
    let processor = StdArc::new(CapturingProcessor {
        captured: Arc::clone(&captured),
    });
    let sink = Sink::builder(SinkId::new("tracing-bridge-source-location"))
        .processors(vec![processor])
        .clock(SimpleClock::new_frozen())
        .build();
    let subscriber = tracing_subscriber::registry().with(EnrichedTracingBridge::new(&sink).build());
    let expected_crate = env!("CARGO_CRATE_NAME");
    let expected_file = file!();
    let mut expected_line = 0;

    subscriber::with_default(subscriber, || {
        expected_line = line!() + 1;
        tracing::info!("hello from tracing");
    });

    let captured = captured.lock();
    let (source_crate, source_file, source_line) = captured.as_ref().expect("event was processed");

    assert_eq!(source_crate.as_deref(), Some(expected_crate));
    assert_eq!(source_file.as_deref(), Some(expected_file));
    assert_eq!(*source_line, Some(expected_line));
}

#[test]
fn tracing_field_visitors_preserve_continuation_and_early_exit() {
    type VisitOutcomes = Vec<(ControlFlow<()>, usize)>;
    struct VisitProcessor(Arc<Mutex<VisitOutcomes>>);

    impl EventProcessor for VisitProcessor {
        fn is_interested(&self, _description: &EventDescription) -> bool {
            true
        }

        fn process(&self, event: &EventView<'_>) {
            for stop_after_first in [false, true] {
                let mut count = 0;
                let result = event.visit_fields(&mut |_, _| {
                    count += 1;
                    if stop_after_first {
                        ControlFlow::Break(())
                    } else {
                        ControlFlow::Continue(())
                    }
                });
                self.0.lock().push((result, count));
            }
        }

        fn flush(&self) -> Result<(), FlushError> {
            Ok(())
        }
    }

    let visits = Arc::new(Mutex::new(Vec::new()));
    let sink = Sink::builder(SinkId::new("tracing-field-visitors"))
        .processors(vec![StdArc::new(VisitProcessor(Arc::clone(&visits)))])
        .clock(SimpleClock::new_frozen())
        .build();
    let subscriber = EnrichedTracingBridge::new(&sink).build_subscriber();

    subscriber::with_default(subscriber, || {
        tracing::info!(answer = 42_i64, ready = true);
    });

    assert_eq!(*visits.lock(), [(ControlFlow::Continue(()), 2), (ControlFlow::Break(()), 1)]);
}

#[test]
#[cfg_attr(
    miri,
    ignore = "opentelemetry_sdk log emission reads the realtime clock, unavailable under Miri isolation; native and cargo careful runs retain this coverage"
)]
fn tracing_bridge_events_reach_log_processor() {
    #[derive(Enrichment)]
    struct RequestContext {
        #[dimension(log = "request.id")]
        #[unredacted]
        request_id: i64,
    }

    with_log_sink(|sink, exporter| {
        let subscriber = EnrichedTracingBridge::new(sink).build_subscriber();

        subscriber::with_default(subscriber, || {
            (|| {
                tracing::info!(request_id = 42i64, "hello from tracing");
            })
            .enrich(sink, RequestContext { request_id: 123 })();
            tracing::info!("outside request");
        });

        let logs = exporter.get_emitted_logs().unwrap();
        assert_eq!(logs.len(), 2);
        let enriched = &logs[0].record;
        let outside = &logs[1].record;

        assert_eq!(enriched.body(), Some(&AnyValue::from("hello from tracing")));
        assert!(attribute(enriched, "message").is_none());
        assert_eq!(attribute(enriched, "request_id"), Some(&AnyValue::Int(42)));
        assert_eq!(attribute(enriched, "request.id"), Some(&AnyValue::Int(123)));

        assert_eq!(outside.body(), Some(&AnyValue::from("outside request")));
        assert!(attribute(outside, "request.id").is_none());
    });
}

#[test]
#[cfg_attr(
    miri,
    ignore = "opentelemetry_sdk log emission reads the realtime clock, unavailable under Miri isolation; native and cargo careful runs retain this coverage"
)]
fn tracing_bridge_filters_events_by_target() {
    with_log_sink(|sink, exporter| {
        let subscriber = EnrichedTracingBridge::new(sink)
            .with_filter(|meta| meta.target() != "ignored")
            .build_subscriber();

        subscriber::with_default(subscriber, || {
            tracing::error!(target: "accepted", "accepted message");
            tracing::error!(target: "ignored", "filtered message");
        });

        // The accepted event is a control: rejecting every event must also fail.
        let logs = exporter.get_emitted_logs().unwrap();
        assert_eq!(logs.len(), 1);
        assert_eq!(logs[0].record.body(), Some(&AnyValue::from("accepted message")));
    });
}

#[test]
#[cfg_attr(
    miri,
    ignore = "opentelemetry_sdk log emission reads the realtime clock, unavailable under Miri isolation; native and cargo careful runs retain this coverage"
)]
fn tracing_bridge_preserves_severity() {
    let logs = capture_logs(|| {
        tracing::trace!("trace message");
        tracing::debug!("debug message");
        tracing::info!("info message");
        tracing::warn!("warn message");
        tracing::error!("error message");
    });

    let severities: Vec<_> = logs.iter().map(|log| log.record.severity_number()).collect();

    assert_eq!(
        severities,
        [
            Some(Severity::Trace),
            Some(Severity::Debug),
            Some(Severity::Info),
            Some(Severity::Warn),
            Some(Severity::Error),
        ]
    );
}

#[test]
#[cfg_attr(
    miri,
    ignore = "opentelemetry_sdk log emission reads the realtime clock, unavailable under Miri isolation; native and cargo careful runs retain this coverage"
)]
fn tracing_bridge_preserves_field_types() {
    let logs = capture_logs(|| {
        // Suffixes select visitor callbacks; export saturates u64 above i64::MAX, as for native events.
        tracing::info!(
            ready = true,
            request_id = 42i64,
            attempt = 2u64,
            large = u64::MAX,
            elapsed = 1.5f64,
            route = "/health",
            detail = ?[1, 2],
        );
    });

    assert_eq!(logs.len(), 1);
    let record = &logs[0].record;

    assert!(record.body().is_none());
    assert!(attribute(record, "message").is_none());
    assert_eq!(attribute(record, "ready"), Some(&AnyValue::Boolean(true)));
    assert_eq!(attribute(record, "request_id"), Some(&AnyValue::Int(42)));
    assert_eq!(attribute(record, "attempt"), Some(&AnyValue::Int(2)));
    assert_eq!(attribute(record, "elapsed"), Some(&AnyValue::Double(1.5)));
    assert_eq!(attribute(record, "route"), Some(&AnyValue::from("/health")));
    assert_eq!(attribute(record, "detail"), Some(&AnyValue::from("[1, 2]")));
    assert_eq!(attribute(record, "large"), Some(&AnyValue::Int(i64::MAX)));
}

#[test]
#[cfg_attr(
    miri,
    ignore = "opentelemetry_sdk log emission reads the realtime clock, unavailable under Miri isolation; native and cargo careful runs retain this coverage"
)]
fn tracing_bridge_uses_literal_message_as_body() {
    // An explicit string message takes record_str instead of record_debug.
    let logs = capture_logs(|| tracing::warn!(message = "literal message"));

    assert_eq!(logs.len(), 1);
    let record = &logs[0].record;

    assert_eq!(record.body(), Some(&AnyValue::from("literal message")));
    assert!(attribute(record, "message").is_none());
}

/// Runs `test` with an SDK-backed log sink and destroys the SDK outside tracing locks.
fn with_log_sink(test: impl FnOnce(&Sink, &InMemoryLogExporter)) {
    let exporter = InMemoryLogExporter::default();
    let processors = processor_builder()
        .log(memory_logs(exporter.clone()))
        .redaction(RedactionPolicy::new())
        .build()
        .unwrap();
    with_sdk_processors(processors, |processors| {
        let sink = Sink::builder(SinkId::new("tracing-bridge-logs"))
            .processors(processors.into_iter().map(Arc::into_std_arc).collect())
            .clock(SimpleClock::new_frozen())
            .build();
        test(&sink, &exporter);
    });
}

fn capture_logs(action: impl FnOnce()) -> Vec<LogDataWithResource> {
    let mut logs = Vec::new();
    with_log_sink(|sink, exporter| {
        // Keep subscriber state local so tests can emit concurrently.
        subscriber::with_default(EnrichedTracingBridge::new(sink).build_subscriber(), action);

        // Memory destinations export synchronously; no flush is needed.
        logs = exporter.get_emitted_logs().unwrap();
    });
    logs
}

fn attribute<'a>(record: &'a SdkLogRecord, key: &str) -> Option<&'a AnyValue> {
    record
        .attributes_iter()
        .find(|(name, _)| name.as_str() == key)
        .map(|(_, value)| value)
}
