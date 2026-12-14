// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

#![allow(
    clippy::unwrap_used,
    reason = "Non-production code uses unwrap to fail immediately when a test or demonstration cannot proceed"
)]

//! Integration tests for the log and metric event processors.

mod support;

use std::borrow::Cow;
use std::error::Error;
use std::ops::ControlFlow;
use std::ptr;
use std::time::SystemTime;

use data_privacy::simple_redactor::{SimpleRedactor, SimpleRedactorMode};
use data_privacy::{DataClass, RedactionEngine, Sensitive};
use observed::enrichment::{EnrichFnExt, Enrichment as _};
use observed::interop::{DynEvent, emit_dyn_event};
use observed::metadata::{EventDescription, FieldDescriptor, InstrumentKind, MetricDescription, MetricFieldEntry};
use observed::processing::{EventProcessor, EventView, FieldVisitorFn};
use observed::{Enrichment, Event, SinkId, Value, VisitFields, emit, event};
use observed_destination_memory::memory_logs;
use observed_otel::{MetricEventProcessor, processor_builder};
use opentelemetry::KeyValue;
use opentelemetry_sdk::logs::InMemoryLogExporter;
use opentelemetry_sdk::metrics::data::{AggregatedMetrics, MetricData, ResourceMetrics, ScopeMetrics};
use opentelemetry_sdk::metrics::{InMemoryMetricExporter, SdkMeterProvider};

use crate::support::{FlushedMetrics, flushed_reader};

#[event("test.log_only")]
#[info]
struct LogOnly;

#[event("test.metric_only")]
#[counter]
struct MetricOnly;

// Synthetic views require DynEvent; typed emission always supplies source metadata.
struct UnsourcedEvent(EventDescription);

impl DynEvent for UnsourcedEvent {
    fn name(&self) -> &'static str {
        self.0.name()
    }

    fn body(&self) -> Option<Cow<'static, str>> {
        None
    }

    fn source_file(&self) -> Option<Cow<'static, str>> {
        None
    }

    fn source_line(&self) -> Option<u32> {
        None
    }

    fn source_crate(&self) -> Option<Cow<'static, str>> {
        None
    }

    fn visit_fields(&self, _visitor: &mut FieldVisitorFn<'_>) -> ControlFlow<()> {
        ControlFlow::Continue(())
    }

    fn description(&self) -> EventDescription {
        self.0
    }
}

#[event("test.request.count")]
#[info]
#[counter]
struct TestRequestCount {
    #[dimension(metric = "status")]
    #[unredacted]
    status: i64,
}

#[test]
fn log_processor_ignores_events_without_a_log_signal() {
    let exporter = InMemoryLogExporter::default();
    let processor = processor_builder()
        .log(memory_logs(exporter.clone()))
        .build()
        .unwrap()
        .pop()
        .unwrap();

    // Bypass Sink's interest check to reach the processor's missing-log branch.
    processor.process(&EventView::new_synthetic(
        &UnsourcedEvent(MetricOnly::DESCRIPTION),
        SystemTime::UNIX_EPOCH,
    ));

    assert!(exporter.get_emitted_logs().unwrap().is_empty());
}

#[test]
#[cfg_attr(
    miri,
    ignore = "opentelemetry_sdk log emission reads the realtime clock, unavailable under Miri isolation; native and cargo careful runs retain this coverage"
)]
fn log_processor_omits_absent_source_metadata() {
    let exporter = InMemoryLogExporter::default();
    let processor = processor_builder()
        .log(memory_logs(exporter.clone()))
        .build()
        .unwrap()
        .pop()
        .unwrap();

    processor.process(&EventView::new_synthetic(
        &UnsourcedEvent(LogOnly::DESCRIPTION),
        SystemTime::UNIX_EPOCH,
    ));

    let logs = exporter.get_emitted_logs().unwrap();
    assert_eq!(logs[0].record.attributes_iter().count(), 0);
}

#[test]
#[cfg_attr(
    miri,
    ignore = "opentelemetry_sdk log emission reads the realtime clock, unavailable under Miri isolation; native and cargo careful runs retain this coverage"
)]
fn log_processor_omits_deprecated_source_crate_attribute() {
    let exporter = InMemoryLogExporter::default();
    let sink = observed_otel::builder()
        .log(memory_logs(exporter.clone()))
        .clock(tick::SimpleClock::new_frozen())
        .build()
        .unwrap();

    // Typed emission always records the emitting crate.
    emit!(sink, LogOnly);

    // `code.namespace` is deprecated, and no stable attribute holds only the crate name.
    let logs = exporter.get_emitted_logs().unwrap();
    assert!(logs[0].record.attributes_iter().all(|(key, _)| key.as_str() != "code.namespace"));
}

#[test]
fn metric_processor_ignores_events_without_metrics() {
    let exporter = InMemoryMetricExporter::default();
    let provider = SdkMeterProvider::builder().with_reader(flushed_reader(exporter.clone())).build();
    let processor = MetricEventProcessor::new(provider, RedactionEngine::builder().build(), None);

    // Bypass Sink's interest check to reach the processor's no-metrics return.
    processor.process(&EventView::new_synthetic(
        &UnsourcedEvent(LogOnly::DESCRIPTION),
        SystemTime::UNIX_EPOCH,
    ));
    processor.flush().unwrap();

    let metrics = exporter.get_finished_metrics().unwrap();
    assert!(
        metrics
            .iter()
            .flat_map(ResourceMetrics::scope_metrics)
            .flat_map(ScopeMetrics::metrics)
            .next()
            .is_none()
    );
}

#[test]
fn metric_processor_drop_keeps_a_retained_provider_running() {
    let provider = SdkMeterProvider::builder()
        .with_periodic_exporter(InMemoryMetricExporter::default())
        .build();
    let processor = MetricEventProcessor::new(provider.clone(), RedactionEngine::builder().build(), None);

    drop(processor);

    provider.force_flush().unwrap();
    provider.shutdown().unwrap();
}

#[test]
fn metric_processor_flush_preserves_provider_failures() {
    let provider = SdkMeterProvider::builder()
        .with_periodic_exporter(InMemoryMetricExporter::default())
        .build();
    let processor = MetricEventProcessor::new(provider.clone(), RedactionEngine::builder().build(), None);
    assert!(format!("{processor:?}").contains("MetricEventProcessor"));

    // A shut-down provider rejects flushes without a custom exporter.
    provider.shutdown().unwrap();

    let error = processor.flush().unwrap_err();

    assert_eq!(error.processor(), "otel-metrics");
    assert!(error.source().is_some());
}

#[test]
#[cfg_attr(
    miri,
    ignore = "opentelemetry_sdk metric aggregation reads the realtime clock, unavailable under Miri isolation; native and cargo careful runs retain this coverage"
)]
fn redacted_dynamic_measurement_is_not_recorded_as_a_number() {
    struct DynamicMetricEvent {
        classified_duration_ms: Sensitive<f64>,
        control_duration_ms: f64,
    }

    impl DynEvent for DynamicMetricEvent {
        fn name(&self) -> &'static str {
            "test.dynamic_metric"
        }

        fn body(&self) -> Option<Cow<'static, str>> {
            None
        }

        fn source_file(&self) -> Option<Cow<'static, str>> {
            None
        }

        fn source_line(&self) -> Option<u32> {
            None
        }

        fn source_crate(&self) -> Option<Cow<'static, str>> {
            None
        }

        fn visit_fields(&self, visitor: &mut FieldVisitorFn<'_>) -> ControlFlow<()> {
            let classified = FieldDescriptor::new(
                "classified_duration_ms",
                None,
                Some(MetricFieldEntry::instrument(
                    "classified_duration_ms",
                    MetricDescription::new("test.dynamic.classified", InstrumentKind::Histogram, "", "ms"),
                )),
            );
            visitor(&classified, &|redactor| {
                Value::from_redacted(&self.classified_duration_ms, redactor)
            })?;

            let control = FieldDescriptor::new(
                "control_duration_ms",
                None,
                Some(MetricFieldEntry::instrument(
                    "control_duration_ms",
                    MetricDescription::new("test.dynamic.control", InstrumentKind::Histogram, "", "ms"),
                )),
            );
            visitor(&control, &|_| Value::from(self.control_duration_ms))
        }

        fn description(&self) -> EventDescription {
            EventDescription::new(self.name(), None, None, None, true, false)
        }
    }

    const TEST_DC: DataClass = DataClass::new("test", "classified_metric");

    // Classified values become text even when redaction passes their contents through.
    for mode in [SimpleRedactorMode::Erase, SimpleRedactorMode::Passthrough] {
        let exporter = InMemoryMetricExporter::default();
        let provider = SdkMeterProvider::builder().with_reader(flushed_reader(exporter.clone())).build();
        let redaction_engine = RedactionEngine::builder()
            .add_class_redactor(TEST_DC, SimpleRedactor::with_mode(mode))
            .build();
        let sink = observed_otel::builder()
            .processor(MetricEventProcessor::new(provider, redaction_engine, None))
            .clock(tick::SimpleClock::new_frozen())
            .build()
            .unwrap();

        emit_dyn_event(
            &sink,
            &DynamicMetricEvent {
                classified_duration_ms: Sensitive::new(123.5, TEST_DC),
                control_duration_ms: 42.5,
            },
        );
        sink.flush().unwrap();

        let batches = exporter.get_finished_metrics().unwrap();
        let metrics: Vec<_> = batches
            .iter()
            .flat_map(ResourceMetrics::scope_metrics)
            .flat_map(ScopeMetrics::metrics)
            .collect();
        assert_eq!(metrics.len(), 1);
        assert_eq!(metrics[0].name(), "test.dynamic.control");

        let AggregatedMetrics::F64(MetricData::Histogram(histogram)) = metrics[0].data() else {
            panic!("expected f64 histogram, got: {:?}", metrics[0].data());
        };
        let data_points: Vec<_> = histogram.data_points().collect();
        assert_eq!(data_points.len(), 1);
        assert_eq!(data_points[0].count(), 1);
        assert!((data_points[0].sum() - 42.5).abs() < 1e-9);
        assert!(data_points[0].attributes().next().is_none());
    }
}

#[event("test.request")]
#[info("Test request")]
#[histogram(duration_ms, name = "test.request.duration")]
struct TestRequest {
    #[unredacted]
    duration_ms: f64,
    #[dimension(metric = "status")]
    #[unredacted]
    status: i64,
    #[dimension(metric = "request_id")]
    #[unredacted]
    request_id: i64,
}

#[event("test.multi_metric")]
#[info]
#[histogram(duration_ms, name = "test.multi_metric.duration")]
#[gauge(queue_depth, name = "test.multi_metric.queue_depth")]
struct TestMultiMetric {
    #[unredacted]
    duration_ms: f64,
    #[unredacted]
    queue_depth: f64,
    #[dimension(metric = "status")]
    #[unredacted]
    status: i64,
}

#[derive(Enrichment)]
struct TestEnrichment {
    // Opts in as a metric dimension via `#[dimension(metric = "...")]`.
    #[dimension(metric = "tenant_id")]
    #[unredacted]
    tenant_id: i64,
    // No `#[dimension]`: a log attribute only, never a metric dimension.
    #[unredacted]
    trace_id: i64,
}

fn emit_test_request(exporter: &InMemoryMetricExporter) -> Vec<opentelemetry_sdk::metrics::data::ResourceMetrics> {
    let sink = observed_otel::builder()
        .metric(FlushedMetrics(exporter.clone()))
        .clock(tick::SimpleClock::new_frozen())
        .build()
        .expect("build should succeed");

    emit!(
        sink,
        TestRequest {
            duration_ms: 42.5,
            status: 200,
            request_id: 99999,
        }
    );
    sink.flush().unwrap();

    exporter.get_finished_metrics().expect("should get metrics")
}

fn emit_test_request_count(exporter: &InMemoryMetricExporter) -> Vec<opentelemetry_sdk::metrics::data::ResourceMetrics> {
    let sink = observed_otel::builder()
        .metric(FlushedMetrics(exporter.clone()))
        .clock(tick::SimpleClock::new_frozen())
        .build()
        .expect("build should succeed");

    emit!(sink, TestRequestCount { status: 200 });
    sink.flush().unwrap();

    exporter.get_finished_metrics().expect("should get metrics")
}

fn emit_test_multi_metric(exporter: &InMemoryMetricExporter) -> Vec<opentelemetry_sdk::metrics::data::ResourceMetrics> {
    let sink = observed_otel::builder()
        .metric(FlushedMetrics(exporter.clone()))
        .clock(tick::SimpleClock::new_frozen())
        .build()
        .expect("build should succeed");

    emit!(
        sink,
        TestMultiMetric {
            duration_ms: 42.5,
            queue_depth: 7.0,
            status: 200,
        }
    );
    sink.flush().unwrap();

    exporter.get_finished_metrics().expect("should get metrics")
}

fn emit_test_request_with_enrichment(exporter: &InMemoryMetricExporter) -> Vec<opentelemetry_sdk::metrics::data::ResourceMetrics> {
    let sink = observed_otel::builder()
        .metric(FlushedMetrics(exporter.clone()))
        .clock(tick::SimpleClock::new_frozen())
        .build()
        .expect("build should succeed");

    (|| {
        emit!(
            sink,
            TestRequest {
                duration_ms: 42.5,
                status: 200,
                request_id: 99999,
            }
        );
    })
    .enrich(
        &sink,
        TestEnrichment {
            tenant_id: 7,
            trace_id: 123,
        },
    )();
    sink.flush().unwrap();

    exporter.get_finished_metrics().expect("should get metrics")
}

#[test]
#[cfg_attr(
    miri,
    ignore = "opentelemetry_sdk metric aggregation reads the realtime clock, unavailable under Miri isolation; native and cargo careful runs retain this coverage"
)]
fn metric_event_is_recorded_via_meter() {
    let metrics = emit_test_request(&InMemoryMetricExporter::default());

    assert!(!metrics.is_empty(), "expected at least one ResourceMetrics batch, got none");

    let metric = metrics
        .iter()
        .flat_map(ResourceMetrics::scope_metrics)
        .flat_map(ScopeMetrics::metrics)
        .find(|m| m.name() == "test.request.duration")
        .expect("expected test.request.duration metric");

    let AggregatedMetrics::F64(MetricData::Histogram(histogram)) = metric.data() else {
        panic!("expected f64 histogram metric, got: {:?}", metric.data());
    };
    let data_points: Vec<_> = histogram.data_points().collect();
    assert_eq!(data_points.len(), 1, "expected one histogram data point");

    let data_point = data_points[0];
    assert_eq!(data_point.count(), 1, "expected single histogram sample");
    assert!(
        (data_point.sum() - 42.5).abs() < 1e-9,
        "expected histogram sum to be 42.5, got {}",
        data_point.sum()
    );

    let attrs: Vec<_> = data_point.attributes().cloned().collect();
    assert!(attrs.contains(&KeyValue::new("status", 200i64)));
    assert!(attrs.contains(&KeyValue::new("request_id", 99999i64)));
    assert!(!attrs.iter().any(|attr| attr.key.as_str() == "duration_ms"));

    let request = TestRequest {
        duration_ms: 42.5,
        status: 200,
        request_id: 99999,
    };
    let _ = request.visit_fields(&mut |desc, _| {
        if let Some(metric) = desc.metric().filter(|m| m.instrument_description().is_none()) {
            let attribute = attrs.iter().find(|a| a.key.as_str() == metric.key()).unwrap();
            assert!(ptr::eq(attribute.key.as_str(), metric.key()));
        }
        ControlFlow::Continue(())
    });
}

#[test]
#[cfg_attr(
    miri,
    ignore = "opentelemetry_sdk metric aggregation reads the realtime clock, unavailable under Miri isolation; native and cargo careful runs retain this coverage"
)]
fn event_level_metric_without_field_is_recorded_via_meter() {
    let metrics = emit_test_request_count(&InMemoryMetricExporter::default());

    assert!(!metrics.is_empty(), "expected at least one ResourceMetrics batch, got none");

    let metric = metrics
        .iter()
        .flat_map(ResourceMetrics::scope_metrics)
        .flat_map(ScopeMetrics::metrics)
        .find(|m| m.name() == "test.request.count")
        .expect("expected test.request.count metric");

    let AggregatedMetrics::F64(MetricData::Sum(sum)) = metric.data() else {
        panic!("expected f64 sum metric, got: {:?}", metric.data());
    };
    let data_points: Vec<_> = sum.data_points().collect();
    assert_eq!(data_points.len(), 1, "expected one counter data point");

    let data_point = data_points[0];
    assert!(
        (data_point.value() - 1.0).abs() < 1e-9,
        "expected event-level metric value of 1.0, got {}",
        data_point.value()
    );

    assert!(data_point.attributes().any(|a| a == &KeyValue::new("status", 200i64)));
}

#[test]
#[cfg_attr(
    miri,
    ignore = "opentelemetry_sdk metric aggregation reads the realtime clock, unavailable under Miri isolation; native and cargo careful runs retain this coverage"
)]
fn multi_metric_event_reuses_collection_without_changing_dimensions() {
    let metrics = emit_test_multi_metric(&InMemoryMetricExporter::default());

    let duration_metric = metrics
        .iter()
        .flat_map(ResourceMetrics::scope_metrics)
        .flat_map(ScopeMetrics::metrics)
        .find(|m| m.name() == "test.multi_metric.duration")
        .expect("expected duration metric");

    let AggregatedMetrics::F64(MetricData::Histogram(histogram)) = duration_metric.data() else {
        panic!("expected histogram metric, got: {:?}", duration_metric.data());
    };
    let data_point = histogram.data_points().next().expect("expected one histogram data point");
    let attrs: Vec<_> = data_point.attributes().cloned().collect();

    assert!((data_point.sum() - 42.5).abs() < 1e-9);
    assert_eq!(attrs, [KeyValue::new("status", 200i64)]);

    let queue_depth_metric = metrics
        .iter()
        .flat_map(ResourceMetrics::scope_metrics)
        .flat_map(ScopeMetrics::metrics)
        .find(|m| m.name() == "test.multi_metric.queue_depth")
        .expect("expected queue depth metric");

    let AggregatedMetrics::F64(MetricData::Gauge(gauge)) = queue_depth_metric.data() else {
        panic!("expected gauge metric, got: {:?}", queue_depth_metric.data());
    };
    let data_point = gauge.data_points().next().expect("expected one gauge data point");
    let attrs: Vec<_> = data_point.attributes().cloned().collect();

    assert!((data_point.value() - 7.0).abs() < 1e-9);
    assert_eq!(attrs, [KeyValue::new("status", 200i64)]);
}

#[test]
#[cfg_attr(
    miri,
    ignore = "opentelemetry_sdk metric aggregation reads the realtime clock, unavailable under Miri isolation; native and cargo careful runs retain this coverage"
)]
fn enrichment_dimension_field_is_recorded_as_dimension() {
    let metrics = emit_test_request_with_enrichment(&InMemoryMetricExporter::default());

    let metric = metrics
        .iter()
        .flat_map(ResourceMetrics::scope_metrics)
        .flat_map(ScopeMetrics::metrics)
        .find(|m| m.name() == "test.request.duration")
        .expect("expected test.request.duration metric");

    let AggregatedMetrics::F64(MetricData::Histogram(histogram)) = metric.data() else {
        panic!("expected f64 histogram metric, got: {:?}", metric.data());
    };
    let data_point = histogram.data_points().next().expect("expected one histogram data point");
    let attrs: Vec<_> = data_point.attributes().cloned().collect();
    // Event field dimension still present.
    assert!(attrs.contains(&KeyValue::new("status", 200i64)));
    // Enrichment field that opted in via `#[dimension]` is a dimension.
    assert!(attrs.contains(&KeyValue::new("tenant_id", 7i64)));
    // Enrichment field without `#[dimension]` is NOT a dimension.
    assert!(!attrs.iter().any(|attr| attr.key.as_str() == "trace_id"));

    for entry in (TestEnrichment {
        tenant_id: 7,
        trace_id: 123,
    })
    .into_entries()
    {
        if let Some(key) = entry.metric_key() {
            let attribute = attrs.iter().find(|a| a.key.as_str() == key.as_str()).unwrap();
            assert!(ptr::eq(attribute.key.as_str(), key.as_str()));
        }
    }
}

#[test]
fn disabled_event_is_not_emitted_as_metric() {
    #[event("test.disabled_metric", disabled)]
    #[info]
    #[counter]
    struct DisabledMetricEvent {
        #[dimension(metric = "dim")]
        #[unredacted]
        dim: i64,
    }

    static ID: SinkId = SinkId::new("disabled_metric_test");

    let exporter = InMemoryMetricExporter::default();
    let exporter_clone = exporter.clone();
    let sink = observed_otel::builder()
        .id(ID)
        .metric(FlushedMetrics(exporter))
        .clock(tick::SimpleClock::new_frozen())
        .build()
        .expect("build should succeed");

    emit!(sink, DisabledMetricEvent { dim: 1 });

    sink.flush().expect("flush should succeed");

    let metrics = exporter_clone.get_finished_metrics().expect("should get metrics");

    let has_disabled_metric = metrics
        .iter()
        .flat_map(ResourceMetrics::scope_metrics)
        .flat_map(ScopeMetrics::metrics)
        .any(|m| m.name() == "test.disabled_metric");
    assert!(!has_disabled_metric, "disabled event should not produce metrics");
}

#[test]
#[cfg_attr(
    miri,
    ignore = "opentelemetry_sdk log emission and metric aggregation read the realtime clock, unavailable under Miri isolation; native and cargo careful runs retain this coverage"
)]
fn metric_only_fields_and_enrichments_are_excluded_from_logs() {
    use observed_otel::builder;
    use opentelemetry::logs::AnyValue;
    use tick::SimpleClock;

    // Distinct signal names expose cross-signal metadata mixups.
    #[event("test.signal_routing")]
    #[info(name = "test.signal_routing.log")]
    #[counter]
    struct RoutedEvent {
        #[dimension(log = "log.status", metric = "metric.status")]
        #[unredacted]
        status: i64,
        #[dimension(log = exclude, metric = "metric.region")]
        #[unredacted]
        region: &'static str,
    }

    #[derive(Enrichment)]
    struct RoutedEnrichment {
        #[dimension(log = exclude, metric = "metric.tenant")]
        #[unredacted]
        tenant: i64,
        #[dimension(log = "log.request_id")]
        #[unredacted]
        request_id: i64,
    }

    let log_exporter = InMemoryLogExporter::default();
    let metric_exporter = InMemoryMetricExporter::default();
    let sink = builder()
        .log(memory_logs(log_exporter.clone()))
        .metric(FlushedMetrics(metric_exporter.clone()))
        .clock(SimpleClock::new_frozen())
        .build()
        .unwrap();

    (|| {
        emit!(
            sink,
            RoutedEvent {
                status: 200,
                region: "west",
            }
        );
    })
    .enrich(&sink, RoutedEnrichment { tenant: 7, request_id: 42 })();
    sink.flush().unwrap();

    let logs = log_exporter.get_emitted_logs().unwrap();
    assert_eq!(logs.len(), 1);

    let record = &logs[0].record;
    assert_eq!(record.event_name(), Some("test.signal_routing.log"));
    assert!(record.body().is_none());

    let attributes: Vec<_> = record.attributes_iter().cloned().collect();
    assert!(attributes.contains(&("log.status".into(), AnyValue::Int(200))));
    assert!(attributes.contains(&("log.request_id".into(), AnyValue::Int(42))));

    // Excluded fields must not leak under either metric names or default field names.
    for (key, _) in &attributes {
        let key = key.as_str();
        assert!(!key.starts_with("metric."), "metric attribute in log: {key}");
        assert!(!matches!(key, "region" | "tenant"), "excluded field in log: {key}");
    }

    let exported_metrics = metric_exporter.get_finished_metrics().unwrap();
    let metrics: Vec<_> = exported_metrics
        .iter()
        .flat_map(ResourceMetrics::scope_metrics)
        .flat_map(ScopeMetrics::metrics)
        .collect();
    assert_eq!(metrics.len(), 1);

    let metric = metrics[0];
    assert_eq!(metric.name(), "test.signal_routing");
    let AggregatedMetrics::F64(MetricData::Sum(sum)) = metric.data() else {
        panic!("expected event counter");
    };

    let points: Vec<_> = sum.data_points().collect();
    assert_eq!(points.len(), 1);
    let point = points[0];

    // Dimension order is not part of the contract.
    let mut dimensions: Vec<_> = point.attributes().cloned().collect();
    dimensions.sort_unstable_by(|left, right| left.key.as_str().cmp(right.key.as_str()));
    assert_eq!(
        dimensions,
        [
            KeyValue::new("metric.region", "west"),
            KeyValue::new("metric.status", 200_i64),
            KeyValue::new("metric.tenant", 7_i64),
        ]
    );
}

/// `metric_dest.with_scope(InstrumentationScope)` flows through to the
/// `OTel` meter, surfacing on exported metrics' `InstrumentationScope`.
#[test]
#[cfg_attr(
    miri,
    ignore = "opentelemetry_sdk metric aggregation reads the realtime clock, unavailable under Miri isolation; native and cargo careful runs retain this coverage"
)]
fn metric_with_scope_propagates_to_meter() {
    use observed_otel::MetricDestinationExt;

    let exporter = InMemoryMetricExporter::default();
    let exporter_clone = exporter.clone();

    let scope = opentelemetry::InstrumentationScope::builder("my.library")
        .with_version("1.2.3")
        .build();

    let sink = observed_otel::builder()
        .metric(FlushedMetrics(exporter).with_scope(scope))
        .clock(tick::SimpleClock::new_frozen())
        .build()
        .expect("build");

    emit!(sink, TestRequestCount { status: 200i64 });
    sink.flush().expect("flush");

    let metrics = exporter_clone.get_finished_metrics().expect("metrics");
    let scopes: Vec<&str> = metrics
        .iter()
        .flat_map(opentelemetry_sdk::metrics::data::ResourceMetrics::scope_metrics)
        .map(|sm| sm.scope().name())
        .collect();
    assert!(
        scopes.iter().any(|n| n == &"my.library"),
        "expected meter scope name 'my.library', got {scopes:?}",
    );
}

/// `metric_dest.with_scope("name")` accepts a string via
/// [`IntoInstrumentationScope`] and produces a meter scope with just the
/// given name.
#[test]
#[cfg_attr(
    miri,
    ignore = "opentelemetry_sdk metric aggregation reads the realtime clock, unavailable under Miri isolation; native and cargo careful runs retain this coverage"
)]
fn metric_with_scope_accepts_string_name() {
    use observed_otel::MetricDestinationExt;

    let exporter = InMemoryMetricExporter::default();
    let destination = FlushedMetrics(exporter.clone()).with_scope("original.library");
    let sink = observed_otel::builder()
        .metric(destination.with_scope("name.only.library"))
        .clock(tick::SimpleClock::new_frozen())
        .build()
        .expect("build");

    emit!(sink, TestRequestCount { status: 200i64 });
    sink.flush().unwrap();

    let metrics = exporter.get_finished_metrics().expect("metrics");
    let scopes: Vec<&str> = metrics
        .iter()
        .flat_map(opentelemetry_sdk::metrics::data::ResourceMetrics::scope_metrics)
        .map(|sm| sm.scope().name())
        .collect();
    assert_eq!(scopes, ["name.only.library"]);
}
