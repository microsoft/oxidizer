// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Full providers remain responsible for metering and lifecycle independently of the cache.

use std::cell::RefCell;
use std::error::Error;
use std::io;
use std::sync::Arc as StdArc;
use std::time::Duration;

use data_privacy::{DataClass, RedactionEngine};
use observed::enrichment::EnrichFnExt;
use observed::{Enrichment, emit, event};
use observed_destination_core::{DestinationResult, FlushableMetricsProvider};
use observed_otel::MetricEventProcessor;
use opentelemetry::metrics::{Counter, InstrumentBuilder, InstrumentProvider, Meter, MeterProvider, SyncInstrument};
use opentelemetry::{InstrumentationScope, KeyValue};
use opentelemetry_sdk::metrics::data::{AggregatedMetrics, MetricData, ResourceMetrics, ScopeMetrics};
use opentelemetry_sdk::metrics::{InMemoryMetricExporter, PeriodicReader, SdkMeterProvider};
use performables::arc::Arc;
use performables::sync::mutex::Mutex;
use tick::SimpleClock;

const PRIVATE: DataClass = DataClass::new("test", "private");

#[derive(Debug)]
struct TrackingProvider {
    inner: SdkMeterProvider,
    calls: Arc<Mutex<Vec<&'static str>>>,
    fail_flush: bool,
}

impl MeterProvider for TrackingProvider {
    fn meter_with_scope(&self, scope: InstrumentationScope) -> Meter {
        self.calls.lock().push("meter");
        self.inner.meter_with_scope(scope)
    }
}

impl FlushableMetricsProvider for TrackingProvider {
    fn force_flush(&self) -> DestinationResult<()> {
        self.calls.lock().push("flush");
        if self.fail_flush {
            Err(io::Error::other("test flush failure").into())
        } else {
            self.inner.force_flush().map_err(Into::into)
        }
    }
}

impl Drop for TrackingProvider {
    fn drop(&mut self) {
        self.calls.lock().push("drop");
    }
}

#[derive(Debug)]
struct DropOrderProvider(Arc<Mutex<Vec<&'static str>>>);

impl MeterProvider for DropOrderProvider {
    fn meter_with_scope(&self, _scope: InstrumentationScope) -> Meter {
        self.0.lock().push("meter");
        Meter::new(StdArc::new(DropOrderMeter(Arc::clone(&self.0))))
    }
}

impl FlushableMetricsProvider for DropOrderProvider {
    fn force_flush(&self) -> DestinationResult<()> {
        self.0.lock().push("flush");
        Ok(())
    }
}

impl Drop for DropOrderProvider {
    fn drop(&mut self) {
        self.0.lock().push("provider-drop");
    }
}

#[derive(Debug)]
struct DropOrderMeter(Arc<Mutex<Vec<&'static str>>>);

impl InstrumentProvider for DropOrderMeter {}

impl Drop for DropOrderMeter {
    fn drop(&mut self) {
        self.0.lock().push("cache-drop");
    }
}

#[test]
fn cached_meter_is_released_before_provider() {
    let calls = Arc::new(Mutex::<_>::new(Vec::new()));
    let processor = MetricEventProcessor::new(DropOrderProvider(Arc::clone(&calls)), RedactionEngine::builder().build(), None);
    drop(processor);
    assert_eq!(*calls.lock(), ["meter", "flush", "cache-drop", "provider-drop"]);
}

#[event("external.request")]
#[counter(name = "external.requests")]
#[histogram(duration_ms, name = "external.duration", unit = "ms")]
struct Request {
    #[unredacted]
    duration_ms: f64,
    #[unredacted]
    #[dimension(metric = "outcome")]
    outcome: &'static str,
    #[data_class(PRIVATE)]
    #[dimension(metric = "classified")]
    classified: &'static str,
}

#[derive(Enrichment)]
struct Context {
    #[unredacted]
    #[dimension(metric = "region")]
    region: &'static str,
    #[unredacted]
    request_id: &'static str,
}

#[test]
#[cfg_attr(
    miri,
    ignore = "opentelemetry_sdk metric aggregation reads the realtime clock, unavailable under Miri isolation; native and cargo careful runs retain this coverage"
)]
fn full_provider_records_metadata_and_redacted_dimensions() {
    let exporter = InMemoryMetricExporter::default();
    // Only flush and shutdown export, so the exporter holds exactly the batches the test triggers.
    let reader = PeriodicReader::builder(exporter.clone())
        .with_interval(Duration::from_hours(1))
        .build();
    let provider = SdkMeterProvider::builder().with_reader(reader).build();
    let scope = InstrumentationScope::builder("external.host")
        .with_version("1.2.3")
        .with_schema_url("https://example.com/schema")
        .with_attributes([KeyValue::new("scope.label", "host")])
        .build();
    let calls = Arc::new(Mutex::<_>::new(Vec::new()));
    let sink = observed_otel::builder()
        .processor(MetricEventProcessor::new(
            TrackingProvider {
                inner: provider,
                calls: Arc::clone(&calls),
                fail_flush: false,
            },
            RedactionEngine::builder().build(),
            Some(scope.clone()),
        ))
        .clock(SimpleClock::new_frozen())
        .build()
        .unwrap();

    (|| {
        emit!(
            sink,
            Request {
                duration_ms: 4.5,
                outcome: "success",
                classified: "must-not-escape",
            }
        );
    })
    .enrich(
        &sink,
        Context {
            region: "test",
            request_id: "log-only",
        },
    )();
    sink.flush().unwrap();

    let batches = exporter.get_finished_metrics().unwrap();
    let scoped = batches[0].scope_metrics().next().unwrap();
    assert_eq!(scoped.scope(), &scope);
    let metrics: Vec<_> = scoped.metrics().collect();
    assert_eq!(metrics.len(), 2);
    for metric in metrics {
        let attributes = match metric.data() {
            AggregatedMetrics::F64(MetricData::Sum(sum)) => {
                assert_eq!(metric.name(), "external.requests");
                let point = sum.data_points().next().unwrap();
                assert!((point.value() - 1.0).abs() < f64::EPSILON);
                point.attributes().cloned().collect::<Vec<_>>()
            }
            AggregatedMetrics::F64(MetricData::Histogram(histogram)) => {
                assert_eq!(metric.name(), "external.duration");
                assert_eq!(metric.unit(), "ms");
                let point = histogram.data_points().next().unwrap();
                assert_eq!(point.count(), 1);
                assert!((point.sum() - 4.5).abs() < f64::EPSILON);
                point.attributes().cloned().collect::<Vec<_>>()
            }
            other => panic!("unexpected metric data: {other:?}"),
        };
        assert!(attributes.contains(&KeyValue::new("outcome", "success")));
        assert!(attributes.contains(&KeyValue::new("region", "test")));
        assert!(attributes.iter().any(|attribute| attribute.key.as_str() == "classified"));
        assert!(!attributes.iter().any(|attribute| {
            attribute.value.to_string().contains("must-not-escape")
                || attribute.key.as_str() == "request_id"
                || attribute.key.as_str() == "duration_ms"
        }));
    }
    drop(sink);
    assert_eq!(*calls.lock(), ["meter", "flush", "flush", "drop"]);
}

#[test]
fn provider_is_owned_even_when_no_instruments_are_cached() {
    let calls = Arc::new(Mutex::<_>::new(Vec::new()));
    let sink = observed_otel::builder()
        .processor(MetricEventProcessor::new(
            TrackingProvider {
                inner: SdkMeterProvider::builder().build(),
                calls: Arc::clone(&calls),
                fail_flush: false,
            },
            RedactionEngine::builder().build(),
            None,
        ))
        .clock(SimpleClock::new_frozen())
        .build()
        .unwrap();
    assert_eq!(*calls.lock(), ["meter"]);

    let last_sink = sink.clone();
    sink.flush().unwrap();
    sink.flush().unwrap();
    drop(sink);
    assert_eq!(*calls.lock(), ["meter", "flush", "flush"]);
    drop(last_sink);
    assert_eq!(*calls.lock(), ["meter", "flush", "flush", "flush", "drop"]);
}

#[test]
fn provider_flush_errors_are_surfaced_and_do_not_skip_drop() {
    let calls = Arc::new(Mutex::<_>::new(Vec::new()));
    let sink = observed_otel::builder()
        .processor(MetricEventProcessor::new(
            TrackingProvider {
                inner: SdkMeterProvider::builder().build(),
                calls: Arc::clone(&calls),
                fail_flush: true,
            },
            RedactionEngine::builder().build(),
            None,
        ))
        .clock(SimpleClock::new_frozen())
        .build()
        .unwrap();
    let error = sink.flush().unwrap_err();
    let failure = &error.failures()[0];
    assert_eq!(failure.processor(), "otel-metrics");
    assert_eq!(
        failure.source().unwrap().downcast_ref::<io::Error>().unwrap().kind(),
        io::ErrorKind::Other
    );
    drop(sink);
    assert_eq!(*calls.lock(), ["meter", "flush", "flush", "drop"]);
}

#[test]
#[cfg_attr(
    miri,
    ignore = "opentelemetry_sdk metric aggregation reads the realtime clock, unavailable under Miri isolation; native and cargo careful runs retain this coverage"
)]
fn sink_drop_exports_pending_metrics_and_keeps_shared_provider_usable() {
    let exporter = InMemoryMetricExporter::default();
    let reader = PeriodicReader::builder(exporter.clone())
        .with_interval(Duration::from_hours(1))
        .build();
    let provider = SdkMeterProvider::builder().with_reader(reader).build();
    let sink = observed_otel::builder()
        .processor(MetricEventProcessor::new(
            provider.clone(),
            RedactionEngine::builder().build(),
            None,
        ))
        .clock(SimpleClock::new_frozen())
        .build()
        .unwrap();
    emit!(
        sink,
        Request {
            duration_ms: 4.5,
            outcome: "success",
            classified: "private",
        }
    );
    assert!(exporter.get_finished_metrics().unwrap().is_empty());

    drop(sink);

    let batches = exporter.get_finished_metrics().unwrap();
    assert_eq!(batches.len(), 1);
    let duration = batches[0]
        .scope_metrics()
        .flat_map(ScopeMetrics::metrics)
        .find(|metric| metric.name() == "external.duration")
        .unwrap();
    let AggregatedMetrics::F64(MetricData::Histogram(histogram)) = duration.data() else {
        panic!("expected the pending histogram");
    };
    let point = histogram.data_points().next().unwrap();
    assert_eq!(point.count(), 1);
    assert!((point.sum() - 4.5).abs() < f64::EPSILON);

    provider.meter("shared").f64_counter("after.drop").build().add(2.0, &[]);
    provider.force_flush().unwrap();
    let batches = exporter.get_finished_metrics().unwrap();
    let after = batches
        .last()
        .unwrap()
        .scope_metrics()
        .flat_map(ScopeMetrics::metrics)
        .find(|metric| metric.name() == "after.drop")
        .unwrap();
    let AggregatedMetrics::F64(MetricData::Sum(sum)) = after.data() else {
        panic!("expected a counter recorded after sink drop");
    };
    assert!((sum.data_points().next().unwrap().value() - 2.0).abs() < f64::EPSILON);
    provider.shutdown().unwrap();
}

#[event("thread_exit.request")]
#[counter(name = "thread_exit.requests")]
struct ExitRequest {
    #[unredacted]
    #[dimension(metric = "outcome")]
    outcome: &'static str,
}

/// Records a request when its thread drops it.
struct RecordsWhenDropped(observed::Sink);

impl Drop for RecordsWhenDropped {
    fn drop(&mut self) {
        emit!(self.0, ExitRequest { outcome: "exit" });
    }
}

thread_local! {
    static RECORDS_WHEN_DROPPED: RefCell<Option<RecordsWhenDropped>> = const { RefCell::new(None) };
}

#[test]
#[cfg_attr(
    miri,
    ignore = "opentelemetry_sdk metric aggregation reads the realtime clock, unavailable under Miri isolation; native and cargo careful runs retain this coverage"
)]
fn thread_local_destructors_can_record_while_their_thread_exits() {
    let exporter = InMemoryMetricExporter::default();
    let reader = PeriodicReader::builder(exporter.clone())
        .with_interval(Duration::from_hours(1))
        .build();
    let provider = SdkMeterProvider::builder().with_reader(reader).build();
    let sink = observed_otel::builder()
        .processor(MetricEventProcessor::new(
            provider.clone(),
            RedactionEngine::builder().build(),
            None,
        ))
        .clock(SimpleClock::new_frozen())
        .build()
        .unwrap();

    // The main thread keeps the last Sink. Dropping the last Sink flushes the
    // provider and waits for its reader thread. On Windows, thread-local
    // destructors run under the loader lock, which a reader thread that still
    // starts waits for, so that wait in a destructor can deadlock.
    let thread_sink = sink.clone();
    // A thread joins only after it ran its thread-local destructors.
    std::thread::spawn(move || {
        // Set first, so that the thread drops it after any thread-local
        // state that the recording below creates.
        RECORDS_WHEN_DROPPED.with(|slot| *slot.borrow_mut() = Some(RecordsWhenDropped(thread_sink.clone())));
        emit!(thread_sink, ExitRequest { outcome: "run" });
    })
    .join()
    .unwrap();
    drop(sink);

    provider.force_flush().unwrap();
    let batches = exporter.get_finished_metrics().unwrap();
    let requests = batches
        .iter()
        .flat_map(ResourceMetrics::scope_metrics)
        .flat_map(ScopeMetrics::metrics)
        .find(|metric| metric.name() == "thread_exit.requests")
        .unwrap();
    let AggregatedMetrics::F64(MetricData::Sum(sum)) = requests.data() else {
        panic!("expected a counter");
    };
    assert_eq!(sum.data_points().count(), 2);
    provider.shutdown().unwrap();
}

#[test]
fn metric_processor_declines_events_without_metrics() {
    use observed::Event;
    use observed::processing::EventProcessor;

    #[event("test.log_only")]
    #[info]
    struct LogOnly;

    let processor = MetricEventProcessor::new(SdkMeterProvider::builder().build(), RedactionEngine::builder().build(), None);

    // A sink skips processors that decline an event, so log-only events never reach the metric pipeline.
    assert!(!processor.is_interested(&LogOnly::DESCRIPTION));
}

#[test]
fn metric_processor_interest_follows_the_metric_signal() {
    use observed::Event;
    use observed::processing::{EventProcessor, Interest};

    #[event("test.interest.log_only")]
    #[info]
    struct LogOnly;

    #[event("test.interest.counted")]
    #[counter]
    struct Counted;

    #[event("test.interest.disabled", disabled)]
    #[counter]
    struct Disabled;

    let processor = MetricEventProcessor::new(SdkMeterProvider::builder().build(), RedactionEngine::builder().build(), None);

    assert!(processor.answers_interest());
    assert!(processor.interest_generation().is_none());
    assert_eq!(processor.interest(&Counted::DESCRIPTION), Interest::Always);
    assert_eq!(processor.interest(&LogOnly::DESCRIPTION), Interest::Never);
    assert_eq!(processor.interest(&Disabled::DESCRIPTION), Interest::Never);
}

/// Keeps the attributes of every measurement of the counters it creates.
#[derive(Debug, Clone, Default)]
struct CapturedAttributes(Arc<Mutex<Vec<Vec<KeyValue>>>>);

impl SyncInstrument<f64> for CapturedAttributes {
    fn measure(&self, _measurement: f64, attributes: &[KeyValue]) {
        self.0.lock().push(attributes.to_vec());
    }
}

impl InstrumentProvider for CapturedAttributes {
    fn f64_counter(&self, _builder: InstrumentBuilder<'_, Counter<f64>>) -> Counter<f64> {
        Counter::new(StdArc::new(self.clone()))
    }
}

impl MeterProvider for CapturedAttributes {
    fn meter_with_scope(&self, _scope: InstrumentationScope) -> Meter {
        Meter::new(StdArc::new(self.clone()))
    }
}

impl FlushableMetricsProvider for CapturedAttributes {
    fn force_flush(&self) -> DestinationResult<()> {
        Ok(())
    }
}

/// Eight dimensions that a service attaches to every record of a process.
#[derive(Enrichment)]
struct ProcessDimensions {
    #[unredacted]
    #[dimension(metric = "service")]
    service: &'static str,
    #[unredacted]
    #[dimension(metric = "version")]
    version: &'static str,
    #[unredacted]
    #[dimension(metric = "region")]
    region: &'static str,
    #[unredacted]
    #[dimension(metric = "cluster")]
    cluster: &'static str,
    #[unredacted]
    #[dimension(metric = "node")]
    node: &'static str,
    #[unredacted]
    #[dimension(metric = "role")]
    role: &'static str,
    #[unredacted]
    #[dimension(metric = "environment")]
    environment: &'static str,
    #[unredacted]
    #[dimension(metric = "instance")]
    instance: i64,
}

#[test]
fn records_with_more_than_8_dimensions_keep_every_attribute_in_order() {
    #[event("test.wide_request")]
    #[counter(name = "test.wide_requests")]
    struct WideRequest {
        #[unredacted]
        #[dimension(metric = "status")]
        status: i64,
        #[unredacted]
        #[dimension(metric = "method")]
        method: &'static str,
        #[unredacted]
        #[dimension(metric = "route")]
        route: &'static str,
        #[unredacted]
        #[dimension(metric = "attempt")]
        attempt: i64,
    }

    let captured = CapturedAttributes::default();
    let processor = MetricEventProcessor::new(captured.clone(), RedactionEngine::builder().build(), None);
    let sink = observed::Sink::builder("wide")
        .processors(vec![StdArc::new(processor)])
        .clock(SimpleClock::new_frozen())
        .build();

    (|| {
        emit!(
            sink,
            WideRequest {
                status: 200,
                method: "GET",
                route: "/items",
                attempt: 2,
            }
        );
    })
    .enrich(
        &sink,
        ProcessDimensions {
            service: "store",
            version: "1.2.3",
            region: "westeurope",
            cluster: "c7",
            node: "n42",
            role: "reader",
            environment: "production",
            instance: 3,
        },
    )();

    // The fields of the event come first, then the enrichment, each in declaration order.
    assert_eq!(
        *captured.0.lock(),
        [vec![
            KeyValue::new("status", 200_i64),
            KeyValue::new("method", "GET"),
            KeyValue::new("route", "/items"),
            KeyValue::new("attempt", 2_i64),
            KeyValue::new("service", "store"),
            KeyValue::new("version", "1.2.3"),
            KeyValue::new("region", "westeurope"),
            KeyValue::new("cluster", "c7"),
            KeyValue::new("node", "n42"),
            KeyValue::new("role", "reader"),
            KeyValue::new("environment", "production"),
            KeyValue::new("instance", 3_i64),
        ]]
    );
}

#[test]
fn enrichment_dimensions_are_redacted_once_per_recorded_event() {
    use std::fmt;
    use std::ops::ControlFlow;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use data_privacy::{Redactor, Sensitive};
    use observed::VisitFields;
    use observed::processing::FieldVisitorFn;

    /// Counts the values it redacts.
    #[derive(Clone, Default)]
    struct CountingRedactor(StdArc<AtomicUsize>);

    impl Redactor for CountingRedactor {
        fn redacts(&self, _: &DataClass) -> bool {
            true
        }

        fn redact(&self, _: &DataClass, value: &str, output: &mut dyn fmt::Write) -> fmt::Result {
            self.0.fetch_add(1, Ordering::Relaxed);
            output.write_str(value)
        }
    }

    /// A flattened part that may carry measurements, but carries none.
    struct NoMeasurements;

    impl VisitFields for NoMeasurements {
        const CONTAINS_METRICS: bool = true;

        fn visit_fields(&self, _: &mut FieldVisitorFn<'_>) -> ControlFlow<()> {
            ControlFlow::Continue(())
        }
    }

    #[event("test.unmeasured")]
    struct Unmeasured {
        #[flatten]
        measurements: NoMeasurements,
    }

    #[event("test.measured")]
    #[counter]
    struct Measured;

    #[derive(Enrichment)]
    struct Tenant {
        #[dimension(metric = "tenant")]
        tenant: Sensitive<&'static str>,
    }

    let redactions = CountingRedactor::default();
    let sink = observed_otel::builder()
        .processor(MetricEventProcessor::new(
            SdkMeterProvider::builder().build(),
            RedactionEngine::builder().add_class_redactor(PRIVATE, redactions.clone()).build(),
            None,
        ))
        .clock(SimpleClock::new_frozen())
        .build()
        .unwrap();

    (|| {
        emit!(
            sink,
            Unmeasured {
                measurements: NoMeasurements
            }
        );
        emit!(sink, Measured);
    })
    .enrich(
        &sink,
        Tenant {
            tenant: Sensitive::new("contoso", PRIVATE),
        },
    )();

    // Both events run in the tenant scope, but only the counter records a measurement that needs the dimension.
    assert_eq!(redactions.0.load(Ordering::Relaxed), 1);
}
