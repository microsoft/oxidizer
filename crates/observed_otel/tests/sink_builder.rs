// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

#![allow(
    clippy::unwrap_used,
    reason = "Non-production code uses unwrap to fail immediately when a test or demonstration cannot proceed"
)]

//! Integration tests for [`observed_otel::Builder`]'s `.log()` / `.metric()`
//! destination path and the accompanying [`observed::Sink::flush`] /
//! `Drop`-based flush semantics.

mod support;

use std::any::type_name;
use std::error::Error;
use std::fmt::{self, Display};

use data_privacy::DataClass;
use observed::enrichment::EnrichFnExt;
use observed::{Enrichment, EventSampler, EventSamplingContext, EventSamplingDecision, Sink, SinkId, emit, event};
use observed_destination_core::{DestinationResult, LogDestination};
use observed_destination_memory::memory_logs;
use observed_otel::{
    ErasedLogDestination, ErasedMetricDestination, LogDestinationExt, MetricDestinationExt, RedactionPolicy, processor_builder,
};
use opentelemetry::{Key, KeyValue, Value};
use opentelemetry_sdk::Resource;
use opentelemetry_sdk::logs::{InMemoryLogExporter, LoggerProviderBuilder};
use opentelemetry_sdk::metrics::InMemoryMetricExporter;

use crate::support::FlushedMetrics;

const DC: DataClass = DataClass::new("test", "public");

#[event("test.request")]
#[info("Test request")]
#[histogram(duration_ms, name = "test.request.duration")]
struct TestRequest {
    // TODO: replace #[unredacted] with classified type once metric fields support non-numeric Values
    #[unredacted]
    duration_ms: f64,
    #[data_class(DC)]
    status: i64,
    #[data_class(DC)]
    request_id: i64,
}

#[test]
#[cfg_attr(
    miri,
    ignore = "opentelemetry_sdk log emission and metric aggregation read the realtime clock, unavailable under Miri isolation; native and cargo careful runs retain this coverage"
)]
fn log_and_metric_destinations_keep_independent_resource_overlays() {
    static ID: SinkId = SinkId::new("builder_log_metric");

    let log_exporter = InMemoryLogExporter::default();
    let metric_exporter = InMemoryMetricExporter::default();
    let baseline = Resource::builder_empty()
        .with_attributes([
            KeyValue::new("service.name", "baseline"),
            KeyValue::new("deployment.environment.name", "test"),
        ])
        .build();
    // A disjoint key distinguishes replacement from merging successive overlays.
    let obsolete = Resource::builder_empty().with_attribute(KeyValue::new("obsolete", true)).build();
    let log_resource = Resource::builder_empty()
        .with_attribute(KeyValue::new("service.name", "logs"))
        .build();
    let metric_resource = Resource::builder_empty()
        .with_attribute(KeyValue::new("service.name", "metrics"))
        .build();

    let log_destination = memory_logs(log_exporter.clone())
        .build()
        .extend_resource(obsolete.clone())
        .extend_resource(log_resource);

    assert!(format!("{log_destination:?}").contains("MemoryLogDestination"));

    let log_destination = ErasedLogDestination::from(log_destination);

    assert!(format!("{log_destination:?}").contains("logs"));

    let metric_destination = FlushedMetrics(metric_exporter.clone())
        .extend_resource(obsolete)
        .extend_resource(metric_resource);
    let metric_destination = ErasedMetricDestination::from(metric_destination);

    assert!(format!("{metric_destination:?}").contains("metrics"));

    let builder = observed_otel::builder()
        .id(ID)
        .resource(baseline)
        .log(log_destination)
        .metric(metric_destination)
        .redaction(RedactionPolicy::new())
        .clock(tick::SimpleClock::new_frozen());

    assert!(format!("{builder:?}").contains("builder_log_metric"));

    let sink = builder.build().unwrap();

    assert_eq!(sink.id(), ID);
    emit!(
        sink,
        TestRequest {
            duration_ms: 2.5,
            status: 200,
            request_id: 1
        }
    );
    sink.flush().unwrap();

    let logs = log_exporter.get_emitted_logs().unwrap();
    let metrics = metric_exporter.get_finished_metrics().unwrap();
    assert_eq!(logs.len(), 1);
    assert_eq!(metrics.len(), 1);
    for (resource, service) in [(logs[0].resource.as_ref(), "logs"), (metrics[0].resource(), "metrics")] {
        assert_eq!(resource.get(&Key::from_static_str("service.name")), Some(service.into()));
        assert_eq!(
            resource.get(&Key::from_static_str("deployment.environment.name")),
            Some("test".into()),
        );
        assert!(resource.get(&Key::from_static_str("obsolete")).is_none());
    }
}

#[test]
#[cfg_attr(
    miri,
    ignore = "opentelemetry_sdk log emission and metric aggregation read the realtime clock, unavailable under Miri isolation; native and cargo careful runs retain this coverage"
)]
fn extend_resource_on_destination_reaches_its_exports() {
    let log_exporter = InMemoryLogExporter::default();
    let metric_exporter = InMemoryMetricExporter::default();
    let service = |name: &'static str| {
        Resource::builder_empty()
            .with_attribute(KeyValue::new("service.name", name))
            .build()
    };

    // One overlay call per destination, so only the extension trait decides each resource.
    let sink = observed_otel::builder()
        .log(memory_logs(log_exporter.clone()).extend_resource(service("logs")))
        .metric(FlushedMetrics(metric_exporter.clone()).extend_resource(service("metrics")))
        .clock(tick::SimpleClock::new_frozen())
        .build()
        .unwrap();

    emit!(
        sink,
        TestRequest {
            duration_ms: 2.5,
            status: 200,
            request_id: 1
        }
    );
    sink.flush().unwrap();

    let service_name = Key::from_static_str("service.name");
    let logs = log_exporter.get_emitted_logs().unwrap();
    let metrics = metric_exporter.get_finished_metrics().unwrap();
    assert_eq!(logs[0].resource.as_ref().get(&service_name), Some("logs".into()));
    assert_eq!(metrics[0].resource().get(&service_name), Some("metrics".into()));
}

#[test]
fn destination_registration_preserves_initialization_errors() {
    #[derive(Debug)]
    struct InitializationError {
        code: u32,
    }

    impl Display for InitializationError {
        fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            write!(f, "{}: {}", type_name::<Self>(), self.code)
        }
    }

    impl Error for InitializationError {}

    #[derive(Debug)]
    struct FailingLogDestination(InitializationError);

    impl LogDestination for FailingLogDestination {
        fn register(self, _builder: LoggerProviderBuilder) -> DestinationResult<LoggerProviderBuilder> {
            Err(Box::new(self.0))
        }
    }

    // Fail at registration without depending on any concrete destination's I/O.
    let error = observed_otel::builder()
        .log(FailingLogDestination(InitializationError { code: 42 }))
        .build()
        .unwrap_err();

    // The builder must preserve both the concrete error type and its payload.
    let error = error.downcast_ref::<InitializationError>().unwrap();
    assert_eq!(error.code, 42);

    let processor_error = processor_builder()
        .log(FailingLogDestination(InitializationError { code: 43 }))
        .build()
        .err()
        .unwrap();
    assert_eq!(processor_error.downcast_ref::<InitializationError>().unwrap().code, 43);
}

#[test]
fn metric_destination_registration_preserves_initialization_errors() {
    use std::io;

    use observed_destination_core::MetricDestination;
    use opentelemetry_sdk::metrics::MeterProviderBuilder;

    #[derive(Debug)]
    struct FailingMetricDestination;

    impl MetricDestination for FailingMetricDestination {
        fn register(self, _builder: MeterProviderBuilder) -> DestinationResult<MeterProviderBuilder> {
            Err(io::Error::other("metric backend unavailable").into())
        }
    }

    let error = observed_otel::builder().metric(FailingMetricDestination).build().unwrap_err();

    assert_eq!(error.to_string(), "metric backend unavailable");
}

#[test]
#[cfg_attr(
    miri,
    ignore = "opentelemetry_sdk metric aggregation reads the realtime clock, unavailable under Miri isolation; native and cargo careful runs retain this coverage"
)]
fn metric_description_and_unit_reach_otel_exporter() {
    use observed_otel::builder;
    use opentelemetry_sdk::metrics::data::{ResourceMetrics, ScopeMetrics};
    use tick::SimpleClock;

    #[event("test.documented")]
    #[info("Documented metric")]
    #[histogram(size_bytes, name = "test.request.size", desc = "Request payload size", unit = "By")]
    struct TestDocumentedMetric {
        #[unredacted]
        size_bytes: f64,
    }

    let exporter = InMemoryMetricExporter::default();
    let sink = builder()
        .metric(FlushedMetrics(exporter.clone()))
        .clock(SimpleClock::new_frozen())
        .build()
        .unwrap();

    emit!(sink, TestDocumentedMetric { size_bytes: 128.0 });
    sink.flush().unwrap();

    let metrics = exporter.get_finished_metrics().unwrap();
    let metric = metrics
        .iter()
        .flat_map(ResourceMetrics::scope_metrics)
        .flat_map(ScopeMetrics::metrics)
        .find(|m| m.name() == "test.request.size")
        .expect("expected test.request.size metric");

    assert_eq!(metric.description(), "Request payload size");
    assert_eq!(metric.unit(), "By");
}

#[test]
#[cfg_attr(
    miri,
    ignore = "opentelemetry_sdk metric aggregation reads the realtime clock, unavailable under Miri isolation; native and cargo careful runs retain this coverage"
)]
fn histogram_boundaries_reach_otel_exporter() {
    use opentelemetry_sdk::metrics::data::{AggregatedMetrics, MetricData, ResourceMetrics, ScopeMetrics};

    const BOUNDARIES: &[f64] = &[0.1, 0.5, 1.0];
    const NO_BUCKETS: &[f64] = &[];

    // Three histograms that differ only in their boundaries.
    #[event("test.latency")]
    #[histogram(configured, name = "test.latency.configured", boundaries = BOUNDARIES)]
    #[histogram(unbucketed, name = "test.latency.unbucketed", boundaries = NO_BUCKETS)]
    #[histogram(defaulted, name = "test.latency.default")]
    struct Latency {
        #[unredacted]
        configured: f64,
        #[unredacted]
        unbucketed: f64,
        #[unredacted]
        defaulted: f64,
    }

    let exporter = InMemoryMetricExporter::default();
    let sink = observed_otel::builder()
        .metric(FlushedMetrics(exporter.clone()))
        .clock(tick::SimpleClock::new_frozen())
        .build()
        .unwrap();

    emit!(
        sink,
        Latency {
            configured: 0.3,
            unbucketed: 0.3,
            defaulted: 0.3,
        }
    );
    sink.flush().unwrap();

    let metrics = exporter.get_finished_metrics().unwrap();
    let bounds = |name: &str| -> Vec<f64> {
        let metric = metrics
            .iter()
            .flat_map(ResourceMetrics::scope_metrics)
            .flat_map(ScopeMetrics::metrics)
            .find(|metric| metric.name() == name)
            .unwrap();
        let AggregatedMetrics::F64(MetricData::Histogram(histogram)) = metric.data() else {
            panic!("expected an f64 histogram for {name}");
        };
        histogram.data_points().next().unwrap().bounds().collect()
    };

    assert_eq!(bounds("test.latency.configured"), BOUNDARIES);
    // An empty list asks for a histogram without buckets rather than for the defaults.
    assert!(bounds("test.latency.unbucketed").is_empty());
    // Unset boundaries keep the SDK's default buckets.
    assert!(!bounds("test.latency.default").is_empty());
}

#[test]
#[cfg_attr(
    miri,
    ignore = "opentelemetry_sdk metric aggregation reads the realtime clock, unavailable under Miri isolation; native and cargo careful runs retain this coverage"
)]
fn flush_pushes_metrics_to_exporter() {
    let exporter = InMemoryMetricExporter::default();
    let exporter_clone = exporter.clone();

    let sink = observed_otel::builder()
        .metric(FlushedMetrics(exporter))
        .clock(tick::SimpleClock::new_frozen())
        .build()
        .unwrap();

    emit!(
        sink,
        TestRequest {
            duration_ms: 42.5,
            status: 200,
            request_id: 99999,
        }
    );

    sink.flush().unwrap();

    let metrics = exporter_clone.get_finished_metrics().unwrap();

    let found = metrics.iter().any(|rm| {
        rm.scope_metrics()
            .any(|sm| sm.metrics().any(|m| m.name() == "test.request.duration"))
    });
    assert!(found, "expected to find test.request.duration histogram, got: {metrics:?}");
}

#[test]
#[cfg_attr(
    miri,
    ignore = "opentelemetry_sdk metric aggregation reads the realtime clock, unavailable under Miri isolation; native and cargo careful runs retain this coverage"
)]
fn drop_flushes_metrics_to_exporter() {
    let exporter = InMemoryMetricExporter::default();
    let exporter_clone = exporter.clone();

    {
        let sink = observed_otel::builder()
            .metric(FlushedMetrics(exporter))
            .clock(tick::SimpleClock::new_frozen())
            .build()
            .unwrap();

        emit!(
            sink,
            TestRequest {
                duration_ms: 42.5,
                status: 200,
                request_id: 99999,
            }
        );
        // No explicit flush: processor Drop flushes before releasing its provider.
    }

    let metrics = exporter_clone.get_finished_metrics().unwrap();

    let found = metrics.iter().any(|rm| {
        rm.scope_metrics()
            .any(|sm| sm.metrics().any(|m| m.name() == "test.request.duration"))
    });
    assert!(found, "expected Drop-based flush to deliver metrics, got: {metrics:?}");
}

#[test]
fn flush_is_idempotent_and_non_terminating() {
    let exporter = InMemoryMetricExporter::default();
    let sink = observed_otel::builder()
        .metric(FlushedMetrics(exporter))
        .clock(tick::SimpleClock::new_frozen())
        .build()
        .unwrap();

    // Flush is safe to call many times. The sink remains usable
    // afterwards — only `Drop` terminates the providers.
    sink.flush().unwrap();
    sink.flush().unwrap();
    sink.flush().unwrap();
}

#[test]
#[cfg_attr(
    miri,
    ignore = "opentelemetry_sdk log emission reads the realtime clock, unavailable under Miri isolation; native and cargo careful runs retain this coverage"
)]
fn raw_processors_receive_events_and_flush() {
    // Noop sink has no providers; flush returns Ok.
    let noop = Sink::noop();
    noop.flush().unwrap();

    let first = InMemoryLogExporter::default();
    let second = InMemoryLogExporter::default();
    let processors = processor_builder()
        .log(memory_logs(first.clone()))
        .log(memory_logs(second.clone()))
        .build()
        .unwrap();
    let raw = observed_otel::builder()
        .processors(processors)
        .clock(tick::SimpleClock::new_frozen())
        .build()
        .unwrap();

    emit!(
        raw,
        TestRequest {
            duration_ms: 1.0,
            status: 200,
            request_id: 1
        }
    );
    raw.flush().unwrap();

    assert_eq!(first.get_emitted_logs().unwrap().len(), 1);
    assert_eq!(second.get_emitted_logs().unwrap().len(), 1);
}

#[test]
#[cfg_attr(
    miri,
    ignore = "opentelemetry_sdk log emission reads the realtime clock, unavailable under Miri isolation; native and cargo careful runs retain this coverage"
)]
fn composite_of_two_emitters_fans_out_to_both() {
    static APP: SinkId = SinkId::new("composite_fanout_app");
    static AUX: SinkId = SinkId::new("composite_fanout_aux");

    #[event("fanout.event")]
    #[info("fanout")]
    struct FanoutEvent {
        #[unredacted]
        value: i64,
    }

    let app_exporter = InMemoryLogExporter::default();
    let app_exporter_clone = app_exporter.clone();
    let aux_exporter = InMemoryLogExporter::default();
    let aux_exporter_clone = aux_exporter.clone();

    let app = observed_otel::builder()
        .id(APP)
        .log(memory_logs(app_exporter))
        .clock(tick::SimpleClock::new_frozen())
        .build()
        .unwrap();
    let aux = observed_otel::builder()
        .id(AUX)
        .log(memory_logs(aux_exporter))
        .clock(tick::SimpleClock::new_frozen())
        .build()
        .unwrap();

    let both = Sink::composite([app.clone(), aux.clone()]);

    emit!(both, FanoutEvent { value: 1 });

    // Flush both. Dropping the composite does nothing special — each child
    // flushes via its own `flush()` / `Drop`.
    app.flush().unwrap();
    aux.flush().unwrap();

    let app_logs = app_exporter_clone.get_emitted_logs().unwrap();
    let aux_logs = aux_exporter_clone.get_emitted_logs().unwrap();

    assert!(
        !app_logs.is_empty(),
        "app destinations should have received the event via the composite"
    );
    assert!(
        !aux_logs.is_empty(),
        "aux destinations should have received the event via the composite"
    );
}

#[test]
#[cfg_attr(
    miri,
    ignore = "opentelemetry_sdk log emission reads the realtime clock, unavailable under Miri isolation; native and cargo careful runs retain this coverage"
)]
fn composite_enrichment_respects_child_isolation_and_scope() {
    use opentelemetry_sdk::logs::SdkLogRecord;

    static APP: SinkId = SinkId::new("composite_enrichment_app");
    static AUX: SinkId = SinkId::new("composite_enrichment_aux");

    fn context_keys(record: &SdkLogRecord) -> Vec<&str> {
        record
            .attributes_iter()
            .map(|(key, _)| key.as_str())
            .filter(|key| matches!(*key, "global" | "targeted"))
            .collect()
    }

    #[event("fanout.event")]
    #[info("fanout")]
    struct FanoutEvent;

    #[derive(Enrichment)]
    struct GlobalContext {
        #[unredacted]
        global: bool,
    }

    #[derive(Enrichment)]
    struct TargetedContext {
        #[unredacted]
        targeted: bool,
    }

    let app_exporter = InMemoryLogExporter::default();
    let aux_exporter = InMemoryLogExporter::default();

    let app = observed_otel::builder()
        .id(APP)
        .log(memory_logs(app_exporter.clone()))
        .clock(tick::SimpleClock::new_frozen())
        .build()
        .unwrap();
    let aux = observed_otel::builder()
        .id(AUX)
        .isolated_enrichment()
        .log(memory_logs(aux_exporter.clone()))
        .clock(tick::SimpleClock::new_frozen())
        .build()
        .unwrap();

    let both = Sink::composite([app, aux]);

    (|| emit!(both, FanoutEvent))
        .enrich_for(&both, AUX, TargetedContext { targeted: true })
        .enrich(&both, GlobalContext { global: true })();

    emit!(both, FanoutEvent);

    // Memory destinations export synchronously, so no flush is needed.
    let app_logs = app_exporter.get_emitted_logs().unwrap();
    let aux_logs = aux_exporter.get_emitted_logs().unwrap();
    assert_eq!(app_logs.len(), 2);
    assert_eq!(aux_logs.len(), 2);

    // Each child sees only the context allowed by its enrichment policy.
    assert_eq!(context_keys(&app_logs[0].record), ["global"]);
    assert_eq!(context_keys(&aux_logs[0].record), ["targeted"]);

    // Neither child's context may survive beyond the enrichment scope.
    assert!(context_keys(&app_logs[1].record).is_empty());
    assert!(context_keys(&aux_logs[1].record).is_empty());
}

/// A destination with `.extend_redaction(passthrough_for_TEST_DC)` records
/// values classified as `TEST_DC` verbatim, while another destination on
/// the same sink (no overlay) records them as erased — proving the
/// overlay merges on top of the baseline only for the destination that
/// declared it.
#[test]
#[cfg_attr(
    miri,
    ignore = "opentelemetry_sdk log emission reads the realtime clock, unavailable under Miri isolation; native and cargo careful runs retain this coverage"
)]
fn extend_redaction_applies_only_to_that_log_destination() {
    use data_privacy::Sensitive;
    use data_privacy::simple_redactor::{SimpleRedactor, SimpleRedactorMode};
    use opentelemetry::logs::AnyValue;
    use opentelemetry_sdk::logs::SdkLogRecord;

    fn read_secret(record: &SdkLogRecord) -> &AnyValue {
        &record.attributes_iter().find(|(key, _)| key.as_str() == "secret").unwrap().1
    }

    #[event("redacted.event")]
    #[info("test")]
    struct RedactedEvent {
        secret: Sensitive<&'static str>,
    }

    const TEST_DC: DataClass = DataClass::new("test", "sensitive");

    let erase_exporter = InMemoryLogExporter::default();
    let erase_clone = erase_exporter.clone();
    let passthrough_exporter = InMemoryLogExporter::default();
    let passthrough_clone = passthrough_exporter.clone();

    let baseline = RedactionPolicy::new().class(TEST_DC, SimpleRedactor::with_mode(SimpleRedactorMode::Erase));
    let passthrough_overlay = RedactionPolicy::new().class(TEST_DC, SimpleRedactor::with_mode(SimpleRedactorMode::Passthrough));

    let sink = observed_otel::builder()
        .redaction(baseline)
        .log(memory_logs(erase_exporter)) // inherits baseline (erase)
        .log(
            memory_logs(passthrough_exporter)
                .extend_redaction(RedactionPolicy::new()) // should be ignored due to next line
                .extend_redaction(passthrough_overlay), // testing overlaying capability
        )
        .clock(tick::SimpleClock::new_frozen())
        .build()
        .unwrap();

    emit!(
        sink,
        RedactedEvent {
            secret: Sensitive::new("plaintext-secret", TEST_DC),
        }
    );

    let erase_logs = erase_clone.get_emitted_logs().unwrap();
    let passthrough_logs = passthrough_clone.get_emitted_logs().unwrap();

    assert_eq!(erase_logs.len(), 1);
    assert_eq!(passthrough_logs.len(), 1);
    assert_eq!(
        read_secret(&passthrough_logs[0].record),
        &AnyValue::String("plaintext-secret".into())
    );
    assert_eq!(read_secret(&erase_logs[0].record), &AnyValue::String("".into()));
}

#[test]
#[cfg_attr(
    miri,
    ignore = "opentelemetry_sdk metric aggregation reads the realtime clock, unavailable under Miri isolation; native and cargo careful runs retain this coverage"
)]
fn extend_redaction_applies_only_to_that_metric_destination() {
    use data_privacy::Sensitive;
    use data_privacy::simple_redactor::{SimpleRedactor, SimpleRedactorMode};
    use observed_otel::builder;
    use tick::SimpleClock;

    #[event("redacted.event")]
    #[counter]
    struct RedactedEvent {
        #[dimension(metric = "secret")]
        secret: Sensitive<&'static str>,
    }

    const TEST_DC: DataClass = DataClass::new("test", "sensitive");

    let erase_metrics = InMemoryMetricExporter::default();
    let passthrough_metrics = InMemoryMetricExporter::default();

    let baseline = RedactionPolicy::new().class(TEST_DC, SimpleRedactor::with_mode(SimpleRedactorMode::Erase));
    let passthrough_overlay = RedactionPolicy::new().class(TEST_DC, SimpleRedactor::with_mode(SimpleRedactorMode::Passthrough));

    let sink = builder()
        .redaction(baseline)
        .metric(FlushedMetrics(erase_metrics.clone()))
        .metric(
            FlushedMetrics(passthrough_metrics.clone())
                .extend_redaction(RedactionPolicy::new())
                .extend_redaction(passthrough_overlay),
        )
        .clock(SimpleClock::new_frozen())
        .build()
        .unwrap();

    emit!(
        sink,
        RedactedEvent {
            secret: Sensitive::new("plaintext-secret", TEST_DC),
        }
    );
    sink.flush().unwrap();

    assert_eq!(read_metric_secret(&passthrough_metrics), Value::from("plaintext-secret"));
    assert_eq!(read_metric_secret(&erase_metrics), Value::from(""));
}

#[test]
#[cfg_attr(
    miri,
    ignore = "opentelemetry_sdk metric aggregation reads the realtime clock, unavailable under Miri isolation; native and cargo careful runs retain this coverage"
)]
fn extend_redaction_on_metric_destination_applies_to_its_dimensions() {
    use data_privacy::Sensitive;
    use data_privacy::simple_redactor::{SimpleRedactor, SimpleRedactorMode};

    #[event("redacted.event")]
    #[counter]
    struct RedactedEvent {
        #[dimension(metric = "secret")]
        secret: Sensitive<&'static str>,
    }

    const TEST_DC: DataClass = DataClass::new("test", "sensitive");

    let exporter = InMemoryMetricExporter::default();
    let passthrough = RedactionPolicy::new().class(TEST_DC, SimpleRedactor::with_mode(SimpleRedactorMode::Passthrough));

    // Without this overlay, the default fallback redactor would erase the dimension.
    let sink = observed_otel::builder()
        .metric(FlushedMetrics(exporter.clone()).extend_redaction(passthrough))
        .clock(tick::SimpleClock::new_frozen())
        .build()
        .unwrap();

    emit!(
        sink,
        RedactedEvent {
            secret: Sensitive::new("plaintext-secret", TEST_DC),
        }
    );
    sink.flush().unwrap();

    assert_eq!(read_metric_secret(&exporter), Value::from("plaintext-secret"));
}

#[expect(clippy::panic, reason = "test helper: a metric that is not a counter is a test failure")]
fn read_metric_secret(exporter: &InMemoryMetricExporter) -> Value {
    use opentelemetry_sdk::metrics::data::{AggregatedMetrics, MetricData, ResourceMetrics, ScopeMetrics};

    let metrics = exporter.get_finished_metrics().unwrap();
    let metric = metrics
        .iter()
        .flat_map(ResourceMetrics::scope_metrics)
        .flat_map(ScopeMetrics::metrics)
        .find(|metric| metric.name() == "redacted.event")
        .unwrap();
    let AggregatedMetrics::F64(MetricData::Sum(sum)) = metric.data() else {
        panic!("expected counter");
    };
    let mut points = sum.data_points();
    let point = points.next().unwrap();
    assert!(points.next().is_none());

    point
        .attributes()
        .find(|attribute| attribute.key.as_str() == "secret")
        .unwrap()
        .value
        .clone()
}

#[event("health.check")]
#[info("Health check")]
struct HealthCheck;

/// Drops events with this name and continues all other events.
struct DropEvent(&'static str);

impl EventSampler for DropEvent {
    fn sample(&self, context: &EventSamplingContext<'_>) -> EventSamplingDecision {
        if context.description().name() == self.0 {
            EventSamplingDecision::Drop
        } else {
            EventSamplingDecision::Continue
        }
    }
}

#[test]
#[cfg_attr(
    miri,
    ignore = "opentelemetry_sdk log emission reads the realtime clock, unavailable under Miri isolation; native and cargo careful runs retain this coverage"
)]
fn second_builder_event_sampler_replaces_first() {
    let logs = InMemoryLogExporter::default();
    let sink = observed_otel::builder()
        .event_sampler(DropEvent("test.request"))
        .event_sampler(DropEvent("health.check"))
        .log(memory_logs(logs.clone()))
        .clock(tick::SimpleClock::new_frozen())
        .build()
        .unwrap();

    emit!(sink, HealthCheck);
    emit!(
        sink,
        TestRequest {
            duration_ms: 1.0,
            status: 200,
            request_id: 1
        }
    );

    let log_names: Vec<_> = logs
        .get_emitted_logs()
        .unwrap()
        .iter()
        .map(|log| log.record.event_name().unwrap())
        .collect();
    assert_eq!(log_names, ["test.request"]);
}

#[test]
fn log_processors_are_queried_with_log_name_and_empty_target() {
    use std::sync::{Arc, Mutex};

    use opentelemetry::InstrumentationScope;
    use opentelemetry::logs::Severity;
    use opentelemetry_sdk::error::OTelSdkResult;
    use opentelemetry_sdk::logs::{LogProcessor, SdkLogRecord};

    /// The arguments of one `event_enabled` query.
    #[derive(Debug, PartialEq)]
    struct Query {
        level: Severity,
        target: String,
        name: Option<String>,
    }

    /// Records each `event_enabled` query and declines every record.
    #[derive(Clone, Debug, Default)]
    struct QueryProbe(Arc<Mutex<Vec<Query>>>);

    impl LogDestination for QueryProbe {
        fn register(self, builder: LoggerProviderBuilder) -> DestinationResult<LoggerProviderBuilder> {
            Ok(builder.with_log_processor(self))
        }
    }

    impl LogProcessor for QueryProbe {
        fn emit(&self, _: &mut SdkLogRecord, _: &InstrumentationScope) {}

        fn force_flush(&self) -> OTelSdkResult {
            Ok(())
        }

        fn event_enabled(&self, level: Severity, target: &str, name: Option<&str>) -> bool {
            self.0.lock().unwrap().push(Query {
                level,
                target: target.to_owned(),
                name: name.map(str::to_owned),
            });
            false
        }
    }

    let probe = QueryProbe::default();
    let sink = observed_otel::builder()
        .log(probe.clone())
        .clock(tick::SimpleClock::new_frozen())
        .build()
        .unwrap();

    emit!(sink, HealthCheck);

    // Processors can filter on what the emitted record would carry: its log name and no target.
    assert_eq!(
        *probe.0.lock().unwrap(),
        [Query {
            level: Severity::Info,
            target: String::new(),
            name: Some("health.check".to_owned()),
        }]
    );
}

#[test]
fn build_with_providers_returns_empty_lists_without_destinations() {
    use observed::FlushError;
    use observed::metadata::EventDescription;
    use observed::processing::{EventProcessor, EventView};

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

    let built = observed_otel::builder()
        .id("no-destinations")
        .processor(NoopProcessor)
        .clock(tick::SimpleClock::new_frozen())
        .build_with_providers()
        .unwrap();

    assert_eq!(built.sink().id().label(), "no-destinations");
    assert!(built.meter_providers().is_empty());
    assert!(built.logger_providers().is_empty());
    assert!(format!("{built:?}").contains("SinkWithProviders"));

    let sink = built.into_sink();
    assert_eq!(sink.id().label(), "no-destinations");
}

#[test]
#[cfg_attr(
    miri,
    ignore = "opentelemetry_sdk log emission and metric aggregation read the realtime clock, unavailable under Miri isolation; native and cargo careful runs retain this coverage"
)]
fn build_with_providers_shares_pipelines_with_sink_and_survives_sink_drop() {
    use opentelemetry::logs::{AnyValue, LogRecord, Logger, LoggerProvider};
    use opentelemetry::metrics::MeterProvider;
    use opentelemetry_sdk::metrics::data::{AggregatedMetrics, MetricData, ResourceMetrics, ScopeMetrics};

    let log_exporter = InMemoryLogExporter::default();
    let metric_exporter = InMemoryMetricExporter::default();
    let resource = Resource::builder_empty()
        .with_attribute(KeyValue::new("service.name", "shared-pipeline"))
        .build();

    let built = observed_otel::builder()
        .id("shared")
        .resource(resource)
        .log(memory_logs(log_exporter.clone()))
        .metric(FlushedMetrics(metric_exporter.clone()))
        .clock(tick::SimpleClock::new_frozen())
        .build_with_providers()
        .unwrap();

    assert_eq!(built.meter_providers().len(), 1);
    assert_eq!(built.logger_providers().len(), 1);

    // Emit through the Sink and directly through both returned providers.
    emit!(
        built.sink(),
        TestRequest {
            duration_ms: 5.0,
            status: 200,
            request_id: 1,
        }
    );

    built.meter_providers()[0]
        .meter("external.lib")
        .u64_counter("external.calls")
        .build()
        .add(3, &[]);

    let logger = built.logger_providers()[0].logger("external.lib");
    let mut record = logger.create_log_record();
    record.set_event_name("external.log");
    record.set_body(AnyValue::String("direct log".into()));
    logger.emit(record);

    // Flushing the sink flushes both sink events and direct provider telemetry.
    built.sink().flush().unwrap();

    let logs = log_exporter.get_emitted_logs().unwrap();
    let log_names: Vec<_> = logs.iter().map(|entry| entry.record.event_name().unwrap()).collect();
    assert_eq!(log_names, ["test.request", "external.log"]);
    for entry in &logs {
        assert_eq!(
            entry.resource.as_ref().get(&Key::from_static_str("service.name")),
            Some("shared-pipeline".into())
        );
    }

    let metrics = metric_exporter.get_finished_metrics().unwrap();
    let external_counter = metrics
        .iter()
        .flat_map(ResourceMetrics::scope_metrics)
        .flat_map(ScopeMetrics::metrics)
        .find(|metric| metric.name() == "external.calls")
        .expect("expected external.calls counter");
    let AggregatedMetrics::U64(MetricData::Sum(sum)) = external_counter.data() else {
        panic!("expected u64 counter sum");
    };
    assert_eq!(sum.data_points().next().unwrap().value(), 3);
    assert!(
        metrics
            .iter()
            .flat_map(ResourceMetrics::scope_metrics)
            .flat_map(ScopeMetrics::metrics)
            .any(|metric| metric.name() == "test.request.duration")
    );

    // Dropping the sink keeps the returned providers usable.
    let (sink, meter_providers, logger_providers) = built.into_parts();
    drop(sink);

    meter_providers[0]
        .meter("external.lib")
        .u64_counter("after.sink.drop")
        .build()
        .add(7, &[]);
    meter_providers[0].force_flush().unwrap();

    let after_logger = logger_providers[0].logger("external.lib");
    let mut after_record = after_logger.create_log_record();
    after_record.set_event_name("after.sink.drop");
    after_logger.emit(after_record);
    logger_providers[0].force_flush().unwrap();

    let logs = log_exporter.get_emitted_logs().unwrap();
    assert_eq!(logs.last().unwrap().record.event_name(), Some("after.sink.drop"));

    let metrics = metric_exporter.get_finished_metrics().unwrap();
    let after_counter = metrics
        .iter()
        .flat_map(ResourceMetrics::scope_metrics)
        .flat_map(ScopeMetrics::metrics)
        .find(|metric| metric.name() == "after.sink.drop")
        .expect("expected after.sink.drop counter");
    let AggregatedMetrics::U64(MetricData::Sum(sum)) = after_counter.data() else {
        panic!("expected u64 counter sum");
    };
    assert_eq!(sum.data_points().next().unwrap().value(), 7);
}

#[test]
#[cfg_attr(
    miri,
    ignore = "opentelemetry_sdk log emission and metric aggregation read the realtime clock, unavailable under Miri isolation; native and cargo careful runs retain this coverage"
)]
fn build_with_providers_preserves_destination_registration_order() {
    use opentelemetry::logs::{LogRecord, Logger, LoggerProvider};
    use opentelemetry::metrics::MeterProvider;
    use opentelemetry_sdk::metrics::data::{ResourceMetrics, ScopeMetrics};

    let first_logs = InMemoryLogExporter::default();
    let second_logs = InMemoryLogExporter::default();
    let first_metrics = InMemoryMetricExporter::default();
    let second_metrics = InMemoryMetricExporter::default();

    let built = observed_otel::builder()
        .log(memory_logs(first_logs.clone()))
        .log(memory_logs(second_logs.clone()))
        .metric(FlushedMetrics(first_metrics.clone()))
        .metric(FlushedMetrics(second_metrics.clone()))
        .clock(tick::SimpleClock::new_frozen())
        .build_with_providers()
        .unwrap();

    assert_eq!(built.logger_providers().len(), 2);
    assert_eq!(built.meter_providers().len(), 2);

    for (index, name) in [(0, "first.log"), (1, "second.log")] {
        let logger = built.logger_providers()[index].logger("order.test");
        let mut record = logger.create_log_record();
        record.set_event_name(name);
        logger.emit(record);
    }

    for (index, name) in [(0, "first.metric"), (1, "second.metric")] {
        built.meter_providers()[index]
            .meter("order.test")
            .u64_counter(name)
            .build()
            .add(1, &[]);
    }

    built.sink().flush().unwrap();

    let first_log_names: Vec<_> = first_logs
        .get_emitted_logs()
        .unwrap()
        .iter()
        .map(|entry| entry.record.event_name().unwrap())
        .collect();
    let second_log_names: Vec<_> = second_logs
        .get_emitted_logs()
        .unwrap()
        .iter()
        .map(|entry| entry.record.event_name().unwrap())
        .collect();
    assert_eq!(first_log_names, ["first.log"]);
    assert_eq!(second_log_names, ["second.log"]);

    let metric_names = |exporter: &InMemoryMetricExporter| -> Vec<String> {
        exporter
            .get_finished_metrics()
            .unwrap()
            .iter()
            .flat_map(ResourceMetrics::scope_metrics)
            .flat_map(ScopeMetrics::metrics)
            .map(|metric| metric.name().to_owned())
            .collect()
    };
    assert_eq!(metric_names(&first_metrics), ["first.metric"]);
    assert_eq!(metric_names(&second_metrics), ["second.metric"]);
}

#[test]
#[cfg_attr(
    miri,
    ignore = "opentelemetry_sdk metric aggregation reads the realtime clock, unavailable under Miri isolation; native and cargo careful runs retain this coverage"
)]
fn default_seconds_histogram_view_applies_only_to_seconds_histograms() {
    use opentelemetry::metrics::MeterProvider;
    use opentelemetry_sdk::metrics::data::{AggregatedMetrics, MetricData, ResourceMetrics, ScopeMetrics};

    const EXPECTED_SECONDS_BOUNDARIES: &[f64] = &[0.005, 0.01, 0.025, 0.05, 0.075, 0.1, 0.25, 0.5, 0.75, 1.0, 2.5, 5.0, 7.5, 10.0];

    #[event("test.seconds_latency")]
    #[histogram(latency_s, name = "observed.latency", unit = "s")]
    struct SecondsLatency {
        #[unredacted]
        latency_s: f64,
    }

    let exporter = InMemoryMetricExporter::default();
    let built = observed_otel::builder()
        .metric(FlushedMetrics(exporter.clone()))
        .clock(tick::SimpleClock::new_frozen())
        .build_with_providers()
        .unwrap();

    emit!(built.sink(), SecondsLatency { latency_s: 0.042 });

    let meter = built.meter_providers()[0].meter("semconv.test");
    meter
        .f64_histogram("http.server.request.duration")
        .with_unit("s")
        .build()
        .record(0.012, &[]);
    meter.f64_histogram("request.duration.ms").with_unit("ms").build().record(12.0, &[]);
    meter.u64_counter("request.count.s").with_unit("s").build().add(1, &[]);

    built.sink().flush().unwrap();

    let metrics = exporter.get_finished_metrics().unwrap();
    let find_histogram = |name: &str| {
        let metric = metrics
            .iter()
            .flat_map(ResourceMetrics::scope_metrics)
            .flat_map(ScopeMetrics::metrics)
            .find(|metric| metric.name() == name)
            .unwrap();
        let AggregatedMetrics::F64(MetricData::Histogram(histogram)) = metric.data() else {
            panic!("expected an f64 histogram for {name}");
        };
        histogram.data_points().next().unwrap()
    };

    assert_eq!(
        find_histogram("observed.latency").bounds().collect::<Vec<_>>(),
        EXPECTED_SECONDS_BOUNDARIES
    );
    let http_point = find_histogram("http.server.request.duration");
    assert_eq!(http_point.bounds().collect::<Vec<_>>(), EXPECTED_SECONDS_BOUNDARIES);
    assert_eq!(http_point.min(), Some(0.012));
    assert_eq!(http_point.max(), Some(0.012));
    assert_ne!(
        find_histogram("request.duration.ms").bounds().collect::<Vec<_>>(),
        EXPECTED_SECONDS_BOUNDARIES
    );

    let counter = metrics
        .iter()
        .flat_map(ResourceMetrics::scope_metrics)
        .flat_map(ScopeMetrics::metrics)
        .find(|metric| metric.name() == "request.count.s")
        .unwrap();
    assert!(matches!(counter.data(), AggregatedMetrics::U64(MetricData::Sum(_))));
}

#[test]
#[cfg_attr(
    miri,
    ignore = "opentelemetry_sdk metric aggregation reads the realtime clock, unavailable under Miri isolation; native and cargo careful runs retain this coverage"
)]
fn metric_view_overrides_default_seconds_view_across_destinations() {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use opentelemetry::metrics::MeterProvider;
    use opentelemetry_sdk::metrics::data::{AggregatedMetrics, MetricData, ResourceMetrics, ScopeMetrics};
    use opentelemetry_sdk::metrics::{Aggregation, Instrument, Stream};

    const EXPECTED_SECONDS_BOUNDARIES: &[f64] = &[0.005, 0.01, 0.025, 0.05, 0.075, 0.1, 0.25, 0.5, 0.75, 1.0, 2.5, 5.0, 7.5, 10.0];
    const CUSTOM_BOUNDARIES: &[f64] = &[0.1, 1.0, 5.0];

    let first_exporter = InMemoryMetricExporter::default();
    let second_exporter = InMemoryMetricExporter::default();
    let view_invocations = Arc::new(AtomicUsize::new(0));
    let invocations = Arc::clone(&view_invocations);

    let built = observed_otel::builder()
        .metric(FlushedMetrics(first_exporter.clone()))
        .metric(FlushedMetrics(second_exporter.clone()))
        .metric_view(move |inst: &Instrument| {
            invocations.fetch_add(1, Ordering::Relaxed);
            match inst.name() {
                "custom.duration" => Stream::builder()
                    .with_aggregation(Aggregation::ExplicitBucketHistogram {
                        boundaries: CUSTOM_BOUNDARIES.to_vec(),
                        record_min_max: true,
                    })
                    .build()
                    .ok(),
                "dropped.duration" => Stream::builder().with_aggregation(Aggregation::Drop).build().ok(),
                "renamed.duration" => Stream::builder().with_name("renamed.duration.v2").build().ok(),
                _ => None,
            }
        })
        .clock(tick::SimpleClock::new_frozen())
        .build_with_providers()
        .unwrap();

    for provider in built.meter_providers() {
        let meter = provider.meter("view.test");
        meter.f64_histogram("custom.duration").with_unit("s").build().record(0.5, &[]);
        meter.f64_histogram("dropped.duration").with_unit("s").build().record(0.5, &[]);
        meter.f64_histogram("renamed.duration").with_unit("s").build().record(0.5, &[]);
        meter.f64_histogram("default.duration").with_unit("s").build().record(0.5, &[]);
    }

    // 4 instruments across 2 destinations: the caller view must run once per instrument per destination.
    assert_eq!(view_invocations.load(Ordering::Relaxed), 8);

    built.sink().flush().unwrap();

    for exporter in [&first_exporter, &second_exporter] {
        let metrics = exporter.get_finished_metrics().unwrap();
        let all_metrics: Vec<_> = metrics
            .iter()
            .flat_map(ResourceMetrics::scope_metrics)
            .flat_map(ScopeMetrics::metrics)
            .collect();

        assert!(
            !all_metrics.iter().any(|metric| metric.name() == "dropped.duration"),
            "caller Aggregation::Drop must not be resurrected by default seconds view"
        );
        assert!(
            all_metrics.iter().any(|metric| metric.name() == "renamed.duration.v2"),
            "caller view rename must be exported"
        );
        assert!(
            !all_metrics.iter().any(|metric| metric.name() == "renamed.duration"),
            "default seconds view must not emit a duplicate unrenamed stream"
        );

        let bounds = |name: &str| -> Vec<f64> {
            let metric = all_metrics.iter().find(|metric| metric.name() == name).unwrap();
            let AggregatedMetrics::F64(MetricData::Histogram(histogram)) = metric.data() else {
                panic!("expected an f64 histogram for {name}");
            };
            histogram.data_points().next().unwrap().bounds().collect()
        };

        assert_eq!(bounds("custom.duration"), CUSTOM_BOUNDARIES);
        assert_eq!(bounds("default.duration"), EXPECTED_SECONDS_BOUNDARIES);
    }
}
