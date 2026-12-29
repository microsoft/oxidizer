// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

#![allow(
    clippy::unwrap_used,
    reason = "Non-production code uses unwrap to fail immediately when a test or demonstration cannot proceed"
)]

//! Integration tests for event samplers added with
//! [`observed_otel::Builder::sampled`].

mod support;

use std::any::type_name;
use std::borrow::Cow;
use std::cell::RefCell;
use std::error::Error;
use std::ops::ControlFlow;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::mpsc;
use std::time::{Duration, SystemTime};
use std::{fmt, mem, thread};

use data_privacy::simple_redactor::{SimpleRedactor, SimpleRedactorMode};
use data_privacy::{DataClass, Redactor, Sensitive};
use observed::enrichment::EnrichFnExt;
use observed::metadata::{EventDescription, FieldDescriptor};
use observed::processing::{EventProcessor, EventView, FieldValueFn};
use observed::{Enrichment, Event, FlushError, Sink, SinkFlushError, Value, emit, event};
use observed_destination_core::{DestinationResult, LogDestination};
use observed_destination_memory::memory_logs;
use observed_otel::sampling::{EventSampler, EventSamplingContext, SamplingBatch};
use observed_otel::{LogDestinationExt, MetricDestinationExt, RedactionPolicy, builder, log, metric, processor_builder, sampled};
use opentelemetry::baggage::BaggageExt;
use opentelemetry::logs::{AnyValue, LogRecord};
use opentelemetry::trace::{SpanContext, SpanId, TraceContextExt, TraceFlags, TraceId, TraceState, Tracer, TracerProvider};
use opentelemetry::{Context, InstrumentationScope, Key, KeyValue, Value as OtelValue};
use opentelemetry_sdk::Resource;
use opentelemetry_sdk::error::OTelSdkResult;
use opentelemetry_sdk::logs::{InMemoryLogExporter, LogProcessor, LoggerProviderBuilder, SdkLogRecord};
use opentelemetry_sdk::metrics::InMemoryMetricExporter;
use opentelemetry_sdk::metrics::data::{AggregatedMetrics, Histogram, MetricData, ResourceMetrics, ScopeMetrics, SumDataPoint};
use opentelemetry_sdk::trace::{InMemorySpanExporter, SdkTracerProvider};
use performables::arc::Arc;
use performables::sync::mutex::Mutex;
use tick::SimpleClock;

use crate::support::FlushedMetrics;

const PUBLIC: DataClass = DataClass::new("sampling", "public");
const PRIVATE: DataClass = DataClass::new("sampling", "private");

#[event("sampling.message")]
#[info("Message")]
struct Message {
    #[unredacted]
    value: i64,
}

#[event("health.check")]
#[info("Health check")]
#[counter]
struct HealthCheck;

#[event("sampling.count")]
#[counter]
struct Count;

#[event("sampling.alert")]
#[warning("Alert")]
struct Alert;

#[event("sampling.secret")]
#[info("Secret")]
struct Secret<'a> {
    secret: Sensitive<&'a str>,
}

#[event("sampling.secret_pair")]
#[info("Secret pair")]
struct SecretPair {
    public: Sensitive<&'static str>,
    private: Sensitive<&'static str>,
}

#[event("sampling.request")]
#[info("Request")]
#[counter]
#[histogram(duration, unit = "ms")]
struct Request {
    #[unredacted]
    duration: f64,
    #[dimension(metric)]
    route: Sensitive<&'static str>,
}

#[derive(Enrichment)]
struct Tenant {
    #[dimension(metric)]
    tenant: Sensitive<String>,
}

/// Drops the events with this name.
struct DropEvent(&'static str);

impl EventSampler for DropEvent {
    fn should_sample(&self, context: EventSamplingContext<'_>) -> SamplingBatch {
        if context.event().name() == self.0 {
            SamplingBatch::empty()
        } else {
            SamplingBatch::one(context)
        }
    }
}

/// Keeps every second event, starting with the first.
#[derive(Default)]
struct EveryOther(AtomicU64);

impl EventSampler for EveryOther {
    fn should_sample(&self, context: EventSamplingContext<'_>) -> SamplingBatch {
        // Relaxed is enough: the count guards no other memory.
        if self.0.fetch_add(1, Ordering::Relaxed).is_multiple_of(2) {
            SamplingBatch::one(context)
        } else {
            SamplingBatch::empty()
        }
    }
}

/// Keeps logs at warning severity or above.
struct KeepWarnings;

impl EventSampler for KeepWarnings {
    fn should_sample(&self, context: EventSamplingContext<'_>) -> SamplingBatch {
        match context.event().severity() {
            Some(severity) if severity >= observed::Severity::Warn => SamplingBatch::one(context),
            _ => SamplingBatch::empty(),
        }
    }
}

/// Counts the events that it decides on, and keeps every event.
struct CountSamples(Arc<AtomicUsize>);

impl EventSampler for CountSamples {
    fn should_sample(&self, context: EventSamplingContext<'_>) -> SamplingBatch {
        // Relaxed is enough: the count guards no other memory.
        self.0.fetch_add(1, Ordering::Relaxed);
        SamplingBatch::one(context)
    }
}

/// Holds every event until the sink flushes.
#[derive(Default)]
struct HoldUntilFlush(Mutex<SamplingBatch>);

impl EventSampler for HoldUntilFlush {
    fn should_sample(&self, context: EventSamplingContext<'_>) -> SamplingBatch {
        self.0.lock().push(context);
        SamplingBatch::empty()
    }

    fn flush(&self) -> SamplingBatch {
        mem::take(&mut *self.0.lock())
    }
}

/// Decides with a function.
struct SampleFn<F>(F);

impl<F> EventSampler for SampleFn<F>
where
    F: Fn(EventSamplingContext<'_>) -> SamplingBatch + Send + Sync + 'static,
{
    fn should_sample(&self, context: EventSamplingContext<'_>) -> SamplingBatch {
        (self.0)(context)
    }
}

fn sample_fn<F>(should_sample: F) -> SampleFn<F>
where
    F: Fn(EventSamplingContext<'_>) -> SamplingBatch + Send + Sync + 'static,
{
    SampleFn(should_sample)
}

/// Records the names of the events that it processes, and `flush` for each flush.
#[derive(Clone)]
struct Recorder {
    interested_in: fn(&EventDescription) -> bool,
    received: Arc<Mutex<Vec<&'static str>>>,
}

impl Recorder {
    fn new(interested_in: fn(&EventDescription) -> bool) -> Self {
        Self {
            interested_in,
            received: Arc::default(),
        }
    }

    fn received(&self) -> Vec<&'static str> {
        self.received.lock().clone()
    }
}

impl EventProcessor for Recorder {
    fn is_interested(&self, description: &EventDescription) -> bool {
        (self.interested_in)(description)
    }

    fn process(&self, event: &EventView<'_>) {
        self.received.lock().push(event.name());
    }

    fn flush(&self) -> Result<(), FlushError> {
        self.received.lock().push("flush");
        Ok(())
    }
}

/// Fails every flush, reporting this processor name.
struct FailingFlush(&'static str);

impl EventProcessor for FailingFlush {
    fn is_interested(&self, _description: &EventDescription) -> bool {
        true
    }

    fn process(&self, _event: &EventView<'_>) {}

    fn flush(&self) -> Result<(), FlushError> {
        Err(FlushError::new(self.0, "flush failed"))
    }
}

struct FixedRedactor(&'static str);

impl Redactor for FixedRedactor {
    fn redacts(&self, _: &DataClass) -> bool {
        true
    }

    fn redact(&self, _: &DataClass, _: &str, output: &mut dyn fmt::Write) -> fmt::Result {
        output.write_str(self.0)
    }
}

/// A log destination that records each log record and the OpenTelemetry context
/// that it is sent in.
#[derive(Clone, Debug, Default)]
struct LogProbe {
    records: Arc<Mutex<Vec<(SdkLogRecord, Context)>>>,
}

impl LogProbe {
    fn names(&self) -> Vec<&'static str> {
        self.records.lock().iter().map(|(record, _)| record.event_name().unwrap()).collect()
    }

    fn values(&self) -> Vec<i64> {
        self.records
            .lock()
            .iter()
            .filter_map(|(record, _)| match attribute(record, "value") {
                Some(AnyValue::Int(value)) => Some(value),
                _ => None,
            })
            .collect()
    }

    fn attributes(&self, key: &str) -> Vec<Option<AnyValue>> {
        self.records.lock().iter().map(|(record, _)| attribute(record, key)).collect()
    }
}

impl LogDestination for LogProbe {
    fn register(self, builder: LoggerProviderBuilder) -> DestinationResult<LoggerProviderBuilder> {
        Ok(builder.with_log_processor(self))
    }
}

impl LogProcessor for LogProbe {
    fn emit(&self, data: &mut SdkLogRecord, _: &InstrumentationScope) {
        self.records.lock().push((data.clone(), Context::current()));
    }

    fn force_flush(&self) -> OTelSdkResult {
        Ok(())
    }

    fn shutdown_with_timeout(&self, _: Duration) -> OTelSdkResult {
        Ok(())
    }
}

fn attribute(record: &SdkLogRecord, key: &str) -> Option<AnyValue> {
    record
        .attributes_iter()
        .find(|(name, _)| name.as_str() == key)
        .map(|(_, value)| value.clone())
}

fn redaction(mode: SimpleRedactorMode) -> RedactionPolicy {
    RedactionPolicy::new().class(PUBLIC, SimpleRedactor::with_mode(mode))
}

fn service(name: &'static str) -> Resource {
    Resource::builder_empty()
        .with_attribute(KeyValue::new("service.name", name))
        .build()
}

/// Returns the values of `attributes` in the only log record, and the values of
/// `resource_keys` in its resource.
fn log_values(logs: &InMemoryLogExporter, attributes: &[&str], resource_keys: &[&'static str]) -> (Vec<AnyValue>, Vec<Option<OtelValue>>) {
    let logs = logs.get_emitted_logs().unwrap();
    assert_eq!(logs.len(), 1, "expected one log record");
    let log = logs.first().unwrap();
    let attributes = attributes.iter().map(|name| attribute(&log.record, name).unwrap()).collect();
    let resource = resource_keys
        .iter()
        .map(|&key| log.resource.get(&Key::from_static_str(key)))
        .collect();
    (attributes, resource)
}

fn metric_names(metrics: &InMemoryMetricExporter) -> Vec<String> {
    metrics
        .get_finished_metrics()
        .unwrap()
        .iter()
        .flat_map(ResourceMetrics::scope_metrics)
        .flat_map(ScopeMetrics::metrics)
        .map(|metric| metric.name().to_owned())
        .collect()
}

fn counter_sum(metrics: &InMemoryMetricExporter, name: &str) -> f64 {
    metrics
        .get_finished_metrics()
        .unwrap()
        .iter()
        .flat_map(ResourceMetrics::scope_metrics)
        .flat_map(ScopeMetrics::metrics)
        .filter(|metric| metric.name() == name)
        .map(|metric| match metric.data() {
            AggregatedMetrics::F64(MetricData::Sum(sum)) => Some(sum.data_points().map(SumDataPoint::value).sum::<f64>()),
            _ => None,
        })
        .sum::<Option<f64>>()
        .unwrap()
}

/// Returns the attributes, the count and the sum of each histogram data point.
fn histogram_points(metrics: &InMemoryMetricExporter) -> Vec<(Vec<KeyValue>, u64, f64)> {
    metrics
        .get_finished_metrics()
        .unwrap()
        .iter()
        .flat_map(ResourceMetrics::scope_metrics)
        .flat_map(ScopeMetrics::metrics)
        .filter_map(|metric| match metric.data() {
            AggregatedMetrics::F64(MetricData::Histogram(histogram)) => Some(histogram),
            _ => None,
        })
        .flat_map(Histogram::data_points)
        .map(|point| (point.attributes().cloned().collect(), point.count(), point.sum()))
        .collect()
}

fn processor_names(failures: &[FlushError]) -> Vec<&str> {
    failures.iter().map(FlushError::processor).collect()
}

#[test]
#[cfg_attr(
    miri,
    ignore = "opentelemetry_sdk log emission reads the realtime clock, unavailable under Miri isolation; native and cargo careful runs retain this coverage"
)]
fn sampler_drops_events_only_for_its_destinations() {
    let sampled = LogProbe::default();
    let complete = LogProbe::default();
    let sink = builder()
        .sampled(DropEvent("health.check"), log(sampled.clone()))
        .log(complete.clone())
        .clock(SimpleClock::new_frozen())
        .build()
        .unwrap();

    emit!(sink, HealthCheck);
    emit!(sink, Message { value: 1 });

    assert_eq!(
        (sampled.names(), complete.names()),
        (vec!["sampling.message"], vec!["health.check", "sampling.message"])
    );
}

#[test]
#[cfg_attr(
    miri,
    ignore = "opentelemetry_sdk log emission reads the realtime clock, unavailable under Miri isolation; native and cargo careful runs retain this coverage"
)]
fn sampler_decides_once_for_all_its_destinations() {
    let first = LogProbe::default();
    let second = LogProbe::default();
    let sink = builder()
        .sampled(EveryOther::default(), log(first.clone()).log(second.clone()))
        .clock(SimpleClock::new_frozen())
        .build()
        .unwrap();

    for value in 0..5 {
        emit!(sink, Message { value });
    }

    assert_eq!((first.values(), second.values()), (vec![0, 2, 4], vec![0, 2, 4]));
}

#[test]
fn sampler_gets_only_events_that_its_destinations_want() {
    let samples = Arc::new(AtomicUsize::new(0));
    let sink = builder()
        .sampled(
            CountSamples(Arc::clone(&samples)),
            processor_builder().processor(Recorder::new(EventDescription::is_log)),
        )
        .processor(Recorder::new(EventDescription::contains_metrics))
        .clock(SimpleClock::new_frozen())
        .build()
        .unwrap();

    emit!(sink, Message { value: 1 });
    // A metric-only event, which the sampler's log-only processor is not
    // interested in.
    emit!(sink, Count);

    assert_eq!(samples.load(Ordering::Relaxed), 1);
}

#[test]
fn sampler_decides_once_per_event_when_the_sink_is_asked_first() {
    let samples = Arc::new(AtomicUsize::new(0));
    let sink = builder()
        .sampled(
            CountSamples(Arc::clone(&samples)),
            processor_builder().processor(Recorder::new(EventDescription::is_log)),
        )
        .clock(SimpleClock::new_frozen())
        .build()
        .unwrap();

    // Code such as `http_telemetry` asks the sink before it emits.
    assert!(sink.is_interested(&Message::DESCRIPTION));
    emit!(sink, Message { value: 1 });

    assert_eq!(samples.load(Ordering::Relaxed), 1);
}

#[test]
fn sampler_sees_the_complete_event() {
    let seen = Arc::new(Mutex::<_>::new(Vec::new()));
    let sampler_seen = Arc::clone(&seen);
    let event_time = SystemTime::UNIX_EPOCH + Duration::from_secs(42);
    let sink = builder()
        .sampled(
            sample_fn(move |context| {
                let event = context.event();
                let mut values = Vec::new();
                let mut visit = |descriptor: &FieldDescriptor, value: &FieldValueFn<'_>| {
                    values.push((descriptor.field_name(), value(&FixedRedactor("redacted"))));
                    ControlFlow::Continue(())
                };
                let _ = event.visit_fields(&mut visit);
                let _ = event.visit_enrichments(&mut visit);
                sampler_seen
                    .lock()
                    .push((event.name(), event.severity(), event.body(), event.timestamp(), values));
                SamplingBatch::one(context)
            }),
            processor_builder().processor(Recorder::new(EventDescription::is_log)),
        )
        .clock(SimpleClock::new_frozen_at(event_time))
        .build()
        .unwrap();

    (|| emit!(sink, Message { value: 42 })).enrich(
        &sink,
        Tenant {
            tenant: Sensitive::new(String::from("contoso"), PRIVATE),
        },
    )();

    assert_eq!(
        *seen.lock(),
        [(
            "sampling.message",
            Some(observed::Severity::Info),
            Some(Cow::Borrowed("Message")),
            event_time,
            vec![("value", Value::I64(42)), ("tenant", Value::String("redacted".into()))],
        )]
    );
}

#[test]
fn context_debug_shows_its_type_and_the_event() {
    let seen = Arc::new(Mutex::<_>::new(Vec::new()));
    let sampler_seen = Arc::clone(&seen);
    let sink = builder()
        .sampled(
            sample_fn(move |context| {
                sampler_seen.lock().push((format!("{context:?}"), format!("{:?}", context.event())));
                SamplingBatch::one(context)
            }),
            processor_builder().processor(Recorder::new(EventDescription::is_log)),
        )
        .clock(SimpleClock::new_frozen())
        .build()
        .unwrap();

    emit!(sink, Message { value: 1 });

    let (context, event) = seen.lock().pop().unwrap();
    assert_eq!(context, format!("{} {{ event: {event} }}", type_name::<EventSamplingContext<'_>>()));
}

#[test]
fn context_values_are_not_redacted() {
    let seen = Arc::new(Mutex::<_>::new(Vec::new()));
    let sampler_seen = Arc::clone(&seen);
    let sink = builder()
        .sampled(
            sample_fn(move |context| {
                sampler_seen.lock().push((
                    context.field_value("public"),
                    context.field_value("private"),
                    context.enrichment_value("tenant"),
                    context.field_value("missing"),
                    context.enrichment_value("missing"),
                ));
                SamplingBatch::one(context)
            }),
            processor_builder()
                .processor(Recorder::new(EventDescription::is_log))
                .redaction(RedactionPolicy::new().class(PRIVATE, SimpleRedactor::with_mode(SimpleRedactorMode::Replace('*')))),
        )
        .redaction(RedactionPolicy::new().class(PUBLIC, SimpleRedactor::with_mode(SimpleRedactorMode::Replace('#'))))
        .clock(SimpleClock::new_frozen())
        .build()
        .unwrap();

    (|| {
        emit!(
            sink,
            SecretPair {
                public: Sensitive::new("public value", PUBLIC),
                private: Sensitive::new("private value", PRIVATE),
            }
        );
    })
    .enrich(
        &sink,
        Tenant {
            tenant: Sensitive::new(String::from("contoso"), PRIVATE),
        },
    )();

    assert_eq!(
        *seen.lock(),
        [(
            Some(Value::String("public value".into())),
            Some(Value::String("private value".into())),
            Some(Value::String("contoso".into())),
            None,
            None,
        )]
    );
}

#[test]
fn enrichment_value_returns_the_innermost_entry_with_the_key() {
    let seen = Arc::new(Mutex::<_>::new(Vec::new()));
    let sampler_seen = Arc::clone(&seen);
    let sink = builder()
        .sampled(
            sample_fn(move |context| {
                sampler_seen.lock().push(context.enrichment_value("tenant"));
                SamplingBatch::one(context)
            }),
            processor_builder().processor(Recorder::new(EventDescription::is_log)),
        )
        .clock(SimpleClock::new_frozen())
        .build()
        .unwrap();
    let tenant = |name: &str| Tenant {
        tenant: Sensitive::new(String::from(name), PRIVATE),
    };

    (|| (|| emit!(sink, Message { value: 1 })).enrich(&sink, tenant("fabrikam"))()).enrich(&sink, tenant("contoso"))();

    assert_eq!(*seen.lock(), [Some(Value::String("fabrikam".into()))]);
}

#[test]
fn sampler_sends_each_event_only_to_processors_that_want_it() {
    let logs = Recorder::new(EventDescription::is_log);
    let metrics = Recorder::new(EventDescription::contains_metrics);
    let sink = builder()
        .sampled(
            DropEvent("health.check"),
            processor_builder().processor(logs.clone()).processor(metrics.clone()),
        )
        .clock(SimpleClock::new_frozen())
        .build()
        .unwrap();

    emit!(sink, Message { value: 0 });
    emit!(sink, Count);

    assert_eq!(
        (logs.received(), metrics.received()),
        (vec!["sampling.message"], vec!["sampling.count"])
    );
}

#[test]
fn flush_reports_failures_of_every_processor_passed_to_sampled() {
    let sink = builder()
        .sampled(
            DropEvent("health.check"),
            processor_builder().processor(FailingFlush("alpha")).processor(FailingFlush("beta")),
        )
        .clock(SimpleClock::new_frozen())
        .build()
        .unwrap();

    let error = sink.flush().unwrap_err();

    let [sampled] = error.failures() else {
        panic!("expected one failure, got {:?}", processor_names(error.failures()));
    };
    let inner = sampled
        .source()
        .and_then(<dyn Error + 'static>::downcast_ref::<SinkFlushError>)
        .unwrap();
    assert_eq!(
        (sampled.processor(), processor_names(inner.failures())),
        ("event-sampler", vec!["alpha", "beta"])
    );
}

#[test]
fn build_returns_errors_of_destinations_passed_to_sampled() {
    /// Fails to register.
    #[derive(Debug)]
    struct FailingLogDestination;

    impl LogDestination for FailingLogDestination {
        fn register(self, _builder: LoggerProviderBuilder) -> DestinationResult<LoggerProviderBuilder> {
            Err("registration failed".into())
        }
    }

    let error = builder()
        .sampled(DropEvent("health.check"), log(FailingLogDestination))
        .build()
        .unwrap_err();

    assert_eq!(error.to_string(), "registration failed");
}

#[test]
#[cfg_attr(
    miri,
    ignore = "OTel InMemoryLogExporter calls current_exe (readlink/GetModuleFileNameW), unsupported by Miri isolation"
)]
// TODO: Re-enable under Miri after upgrading opentelemetry_sdk to a release containing
// https://github.com/open-telemetry/opentelemetry-rust/pull/3525.
fn sampled_destinations_use_sink_redaction_and_resource() {
    let logs = InMemoryLogExporter::default();
    let sink = builder()
        .sampled(DropEvent("health.check"), log(memory_logs(logs.clone())))
        .redaction(redaction(SimpleRedactorMode::Passthrough))
        .resource(service("checkout"))
        .clock(SimpleClock::new_frozen())
        .build()
        .unwrap();

    emit!(
        sink,
        Secret {
            secret: Sensitive::new("plaintext", PUBLIC),
        }
    );
    sink.flush().unwrap();

    assert_eq!(
        log_values(&logs, &["secret"], &["service.name"]),
        (vec![AnyValue::String("plaintext".into())], vec![Some("checkout".into())])
    );
}

#[test]
#[cfg_attr(
    miri,
    ignore = "OTel InMemoryLogExporter calls current_exe (readlink/GetModuleFileNameW), unsupported by Miri isolation"
)]
// TODO: Re-enable under Miri after upgrading opentelemetry_sdk to a release containing
// https://github.com/open-telemetry/opentelemetry-rust/pull/3525.
fn settings_of_a_sampled_pipeline_add_to_sink_settings() {
    let logs = InMemoryLogExporter::default();
    let pipeline = log(memory_logs(logs.clone()))
        .redaction(RedactionPolicy::new().class(PRIVATE, SimpleRedactor::with_mode(SimpleRedactorMode::Erase)))
        .resource(service("sampled"));
    let sink = builder()
        .sampled(DropEvent("health.check"), pipeline)
        .redaction(
            RedactionPolicy::new()
                .class(PUBLIC, SimpleRedactor::with_mode(SimpleRedactorMode::Passthrough))
                .class(PRIVATE, SimpleRedactor::with_mode(SimpleRedactorMode::Passthrough)),
        )
        .resource(
            Resource::builder_empty()
                .with_attributes([
                    KeyValue::new("service.name", "checkout"),
                    KeyValue::new("deployment.environment.name", "test"),
                ])
                .build(),
        )
        .clock(SimpleClock::new_frozen())
        .build()
        .unwrap();

    emit!(
        sink,
        SecretPair {
            public: Sensitive::new("public value", PUBLIC),
            private: Sensitive::new("private value", PRIVATE),
        }
    );
    sink.flush().unwrap();

    // For PRIVATE and `service.name`, the settings of the sampled pipeline are
    // used. The other settings of the sink still apply.
    assert_eq!(
        log_values(&logs, &["public", "private"], &["service.name", "deployment.environment.name"]),
        (
            vec![AnyValue::String("public value".into()), AnyValue::String("".into())],
            vec![Some("sampled".into()), Some("test".into())]
        )
    );
}

#[test]
#[cfg_attr(
    miri,
    ignore = "OTel MeterProviderBuilder eagerly calls current_exe (readlink/GetModuleFileNameW), unsupported by Miri isolation"
)]
// TODO: Re-enable under Miri after upgrading opentelemetry_sdk to a release containing
// https://github.com/open-telemetry/opentelemetry-rust/pull/3525.
fn sampler_samples_metric_only_destinations() {
    let metrics = InMemoryMetricExporter::default();
    let sink = builder()
        .sampled(DropEvent("health.check"), metric(FlushedMetrics(metrics.clone())))
        .clock(SimpleClock::new_frozen())
        .build()
        .unwrap();

    emit!(sink, HealthCheck);
    emit!(sink, Count);
    sink.flush().unwrap();

    assert_eq!(metric_names(&metrics), ["sampling.count"]);
}

#[test]
#[cfg_attr(miri, ignore = "destination completion reads the clock and metric export uses SDK threads")]
fn metrics_without_a_sampler_count_every_event() {
    let logs = LogProbe::default();
    let metrics = InMemoryMetricExporter::default();
    let sink = builder()
        .sampled(DropEvent("health.check"), log(logs.clone()))
        .metric(FlushedMetrics(metrics.clone()))
        .clock(SimpleClock::new_frozen())
        .build()
        .unwrap();

    emit!(sink, HealthCheck);
    emit!(sink, HealthCheck);
    sink.flush().unwrap();

    assert!(logs.names().is_empty());
    assert!((counter_sum(&metrics, "health.check") - 2.0).abs() < f64::EPSILON);
}

#[test]
#[cfg_attr(
    miri,
    ignore = "opentelemetry_sdk log emission reads the realtime clock, unavailable under Miri isolation; native and cargo careful runs retain this coverage"
)]
fn each_sampled_call_samples_only_its_own_destinations() {
    let without_health_checks = LogProbe::default();
    let warnings = LogProbe::default();
    let sink = builder()
        .sampled(DropEvent("health.check"), log(without_health_checks.clone()))
        .sampled(KeepWarnings, log(warnings.clone()))
        .clock(SimpleClock::new_frozen())
        .build()
        .unwrap();

    emit!(sink, HealthCheck);
    emit!(sink, Message { value: 1 });
    emit!(sink, Alert);

    assert_eq!(
        (without_health_checks.names(), warnings.names()),
        (vec!["sampling.message", "sampling.alert"], vec!["sampling.alert"])
    );
}

#[test]
#[cfg_attr(
    miri,
    ignore = "opentelemetry_sdk log emission reads the realtime clock, unavailable under Miri isolation; native and cargo careful runs retain this coverage"
)]
fn sampled_calls_nest() {
    let warnings = LogProbe::default();
    let all = LogProbe::default();
    let sink = builder()
        .sampled(
            DropEvent("health.check"),
            sampled(KeepWarnings, log(warnings.clone())).log(all.clone()),
        )
        .clock(SimpleClock::new_frozen())
        .build()
        .unwrap();

    emit!(sink, HealthCheck);
    emit!(sink, Message { value: 1 });
    emit!(sink, Alert);

    assert_eq!(
        (warnings.names(), all.names()),
        (vec!["sampling.alert"], vec!["sampling.message", "sampling.alert"])
    );
}

#[test]
#[cfg_attr(
    miri,
    ignore = "OTel MeterProviderBuilder eagerly calls current_exe (readlink/GetModuleFileNameW), unsupported by Miri isolation"
)]
// TODO: Re-enable under Miri after upgrading opentelemetry_sdk to a release containing
// https://github.com/open-telemetry/opentelemetry-rust/pull/3525.
fn held_event_gives_the_same_log_and_metric_as_an_event_sent_at_once() {
    fn log_and_metric_of_a_request(sampler: impl EventSampler) -> (SdkLogRecord, Vec<(Vec<KeyValue>, u64, f64)>) {
        let logs = LogProbe::default();
        let metrics = InMemoryMetricExporter::default();
        let sink = builder()
            .sampled(sampler, log(logs.clone()).metric(FlushedMetrics(metrics.clone())))
            .redaction(redaction(SimpleRedactorMode::Passthrough))
            .clock(SimpleClock::new_frozen_at(SystemTime::UNIX_EPOCH + Duration::from_secs(42)))
            .build()
            .unwrap();
        (|| {
            emit!(
                sink,
                Request {
                    duration: 12.5,
                    route: Sensitive::new("/orders", PUBLIC),
                }
            );
        })
        .enrich(
            &sink,
            Tenant {
                tenant: Sensitive::new(String::from("contoso"), PUBLIC),
            },
        )();
        sink.flush().unwrap();
        let (mut record, _) = logs.records.lock().pop().unwrap();
        // The time at which the log record was created.
        record.set_observed_timestamp(SystemTime::UNIX_EPOCH);
        (record, histogram_points(&metrics))
    }

    let sent_at_once = log_and_metric_of_a_request(DropEvent("health.check"));
    let held = log_and_metric_of_a_request(HoldUntilFlush::default());

    assert_eq!(held, sent_at_once);
    let attributes = vec![KeyValue::new("route", "/orders"), KeyValue::new("tenant", "contoso")];
    assert_eq!(held.1, [(attributes, 1, 12.5)]);
}

#[test]
fn processor_gets_the_same_data_from_a_held_event_as_from_an_event_sent_at_once() {
    /// Records everything that it can read from each event.
    struct RecordData(Arc<Mutex<Vec<String>>>);

    impl EventProcessor for RecordData {
        fn is_interested(&self, _description: &EventDescription) -> bool {
            true
        }

        fn process(&self, event: &EventView<'_>) {
            let mut data = self.0.lock();
            data.extend([
                format!("{:?}", event.description()),
                format!("{:?}", (event.name(), event.severity(), event.body(), event.timestamp())),
                format!("{:?}", (event.source_file(), event.source_line(), event.source_crate())),
            ]);
            let mut visit = |descriptor: &FieldDescriptor, value: &FieldValueFn<'_>| {
                data.push(format!("{descriptor:?} {:?}", value(&FixedRedactor("redacted"))));
                ControlFlow::Continue(())
            };
            let visited = [event.visit_fields(&mut visit), event.visit_enrichments(&mut visit)];
            data.push(format!("{visited:?}"));
            let mut stop_at_first = |descriptor: &FieldDescriptor, _: &FieldValueFn<'_>| {
                data.push(descriptor.field_name().to_owned());
                ControlFlow::Break(())
            };
            let stopped = event.visit_fields(&mut stop_at_first);
            data.push(format!("{stopped:?}"));
        }

        fn flush(&self) -> Result<(), FlushError> {
            Ok(())
        }
    }

    fn data_of_a_request(sampler: impl EventSampler) -> Vec<String> {
        let data = Arc::new(Mutex::<_>::new(Vec::new()));
        let sink = builder()
            .sampled(sampler, processor_builder().processor(RecordData(Arc::clone(&data))))
            .redaction(RedactionPolicy::new().class(PRIVATE, FixedRedactor("redacted")))
            .clock(SimpleClock::new_frozen_at(SystemTime::UNIX_EPOCH + Duration::from_secs(42)))
            .build()
            .unwrap();
        (|| {
            emit!(
                sink,
                Request {
                    duration: 12.5,
                    route: Sensitive::new("/orders", PRIVATE),
                }
            );
        })
        .enrich(
            &sink,
            Tenant {
                tenant: Sensitive::new(String::from("contoso"), PRIVATE),
            },
        )();
        sink.flush().unwrap();
        mem::take(&mut *data.lock())
    }

    let sent_at_once = data_of_a_request(DropEvent("health.check"));
    let held = data_of_a_request(HoldUntilFlush::default());

    assert_eq!(sent_at_once.len(), 9);
    assert_eq!(held, sent_at_once);
}

#[test]
fn flush_sends_held_events_in_order_and_then_flushes_the_processors() {
    let recorder = Recorder::new(EventDescription::is_log);
    let sink = builder()
        .sampled(HoldUntilFlush::default(), processor_builder().processor(recorder.clone()))
        .clock(SimpleClock::new_frozen())
        .build()
        .unwrap();

    emit!(sink, Message { value: 1 });
    emit!(sink, Alert);
    assert!(recorder.received().is_empty());
    sink.flush().unwrap();

    assert_eq!(recorder.received(), ["sampling.message", "sampling.alert", "flush"]);
}

#[test]
fn batch_is_sent_in_its_order() {
    let held = Mutex::<_>::new(Vec::new());
    let recorder = Recorder::new(EventDescription::is_log);
    let sink = builder()
        .sampled(
            // Holds events until an alert, and sends them after the alert.
            sample_fn(move |context| {
                if context.event().name() != "sampling.alert" {
                    held.lock().push(SamplingBatch::one(context));
                    return SamplingBatch::empty();
                }
                let mut batch = SamplingBatch::one(context);
                batch.extend(held.lock().drain(..));
                batch
            }),
            processor_builder().processor(recorder.clone()),
        )
        .clock(SimpleClock::new_frozen())
        .build()
        .unwrap();

    emit!(sink, Message { value: 1 });
    emit!(sink, HealthCheck);
    emit!(sink, Alert);

    assert_eq!(recorder.received(), ["sampling.alert", "sampling.message", "health.check"]);
}

#[test]
fn batch_shows_its_number_of_events() {
    let held = Arc::new(Mutex::<_>::new(SamplingBatch::empty()));
    let sampler_held = Arc::clone(&held);
    let sink = builder()
        .sampled(
            sample_fn(move |context| {
                sampler_held.lock().push(context);
                SamplingBatch::empty()
            }),
            processor_builder().processor(Recorder::new(EventDescription::is_log)),
        )
        .clock(SimpleClock::new_frozen())
        .build()
        .unwrap();
    let describe = || {
        let held = held.lock();
        (held.len(), held.is_empty(), format!("{:?}", *held))
    };

    let before = describe();
    emit!(sink, Message { value: 1 });
    emit!(sink, Message { value: 2 });

    let name = type_name::<SamplingBatch>();
    assert_eq!(
        [before, describe()],
        [
            (0, true, format!("{name} {{ len: 0, .. }}")),
            (2, false, format!("{name} {{ len: 2, .. }}")),
        ]
    );
}

#[test]
#[cfg_attr(
    miri,
    ignore = "opentelemetry_sdk log emission reads the realtime clock, unavailable under Miri isolation; native and cargo careful runs retain this coverage"
)]
fn held_event_is_sent_in_the_context_that_it_was_emitted_in() {
    let held = Mutex::<_>::new(Vec::new());
    let probe = LogProbe::default();
    let sink = builder()
        .sampled(
            // Holds the first event, and sends it with the second one.
            sample_fn(move |context| {
                let mut held = held.lock();
                if held.is_empty() {
                    held.push(SamplingBatch::one(context));
                    return SamplingBatch::empty();
                }
                let mut batch: SamplingBatch = held.drain(..).collect();
                batch.push(context);
                batch
            }),
            log(probe.clone()),
        )
        .clock(SimpleClock::new_frozen())
        .build()
        .unwrap();

    for (span_id, request) in [(1, "first"), (2, "second")] {
        let span_context = SpanContext::new(
            TraceId::from(1),
            SpanId::from(span_id),
            TraceFlags::SAMPLED,
            false,
            TraceState::default(),
        );
        let _attached = Context::new()
            .with_baggage([KeyValue::new("request", request)])
            .with_remote_span_context(span_context)
            .attach();
        emit!(sink, Message { value: 1 });
    }

    let contexts: Vec<_> = probe
        .records
        .lock()
        .iter()
        .map(|(record, context)| {
            (
                record.trace_context().unwrap().span_id,
                context.baggage().get("request").unwrap().to_string(),
            )
        })
        .collect();
    assert_eq!(
        contexts,
        [(SpanId::from(1), String::from("first")), (SpanId::from(2), String::from("second"))]
    );
}

#[test]
#[cfg_attr(
    miri,
    ignore = "opentelemetry_sdk log emission reads the realtime clock, unavailable under Miri isolation; native and cargo careful runs retain this coverage"
)]
fn held_event_does_not_keep_its_span_open() {
    let spans = InMemorySpanExporter::default();
    let tracer = SdkTracerProvider::builder()
        .with_simple_exporter(spans.clone())
        .build()
        .tracer("test");
    let probe = LogProbe::default();
    let sink = builder()
        .sampled(HoldUntilFlush::default(), log(probe.clone()))
        .clock(SimpleClock::new_frozen())
        .build()
        .unwrap();

    tracer.in_span("request", |_| emit!(sink, Message { value: 1 }));
    let ended = spans.get_finished_spans().unwrap();
    sink.flush().unwrap();

    let [span] = ended.as_slice() else {
        panic!("expected one ended span, got {}", ended.len());
    };
    let (record, _) = probe.records.lock().pop().unwrap();
    let trace = record.trace_context().unwrap();
    assert_eq!(
        (trace.trace_id, trace.span_id),
        (span.span_context.trace_id(), span.span_context.span_id())
    );
}

#[test]
#[cfg_attr(
    miri,
    ignore = "opentelemetry_sdk log emission reads the realtime clock, unavailable under Miri isolation; native and cargo careful runs retain this coverage"
)]
fn held_event_is_redacted_with_the_policy_of_each_destination() {
    let fixed = |text| RedactionPolicy::new().class(PRIVATE, FixedRedactor(text));
    let [first, second, third, fourth, fifth] = [(); 5].map(|()| LogProbe::default());
    let metrics = InMemoryMetricExporter::default();
    let sink = builder()
        .redaction(fixed("sink"))
        .sampled(
            HoldUntilFlush::default(),
            log(first.clone())
                .log(second.clone().extend_redaction(fixed("second")))
                .metric(FlushedMetrics(metrics.clone()).extend_redaction(fixed("metric")))
                // This sampler holds the event again.
                .sampled(
                    HoldUntilFlush::default(),
                    log(third.clone())
                        .redaction(fixed("nested pipeline"))
                        .sampled(DropEvent("health.check"), log(fourth.clone().extend_redaction(fixed("fourth")))),
                )
                .sampled(DropEvent("health.check"), log(fifth.clone().extend_redaction(fixed("fifth")))),
        )
        .clock(SimpleClock::new_frozen())
        .build()
        .unwrap();

    (|| {
        emit!(
            sink,
            Request {
                duration: 12.5,
                route: Sensitive::new("/orders", PRIVATE),
            }
        );
    })
    .enrich(
        &sink,
        Tenant {
            tenant: Sensitive::new(String::from("contoso"), PRIVATE),
        },
    )();
    sink.flush().unwrap();

    assert_eq!(
        [first, second, third, fourth, fifth].map(|probe| (probe.attributes("route"), probe.attributes("tenant"))),
        ["sink", "second", "nested pipeline", "fourth", "fifth"].map(|text| {
            let redacted = vec![Some(AnyValue::String(text.into()))];
            (redacted.clone(), redacted)
        })
    );
    assert_eq!(
        histogram_points(&metrics),
        [(vec![KeyValue::new("route", "metric"), KeyValue::new("tenant", "metric")], 1, 12.5)]
    );
}

#[test]
fn nested_sampler_gets_redacted_values_of_a_held_event() {
    let seen = Arc::new(Mutex::<_>::new(Vec::new()));
    let sampler_seen = Arc::clone(&seen);
    let sink = builder()
        .sampled(
            HoldUntilFlush::default(),
            sampled(
                sample_fn(move |context| {
                    sampler_seen.lock().push((
                        context.field_value("secret"),
                        context.enrichment_value("tenant"),
                        context.field_value("tenant"),
                        context.enrichment_value("secret"),
                    ));
                    SamplingBatch::one(context)
                }),
                processor_builder().processor(Recorder::new(EventDescription::is_log)),
            ),
        )
        .redaction(redaction(SimpleRedactorMode::Passthrough).class(PRIVATE, FixedRedactor("redacted")))
        .clock(SimpleClock::new_frozen())
        .build()
        .unwrap();
    let tenant = |name: &str| Tenant {
        tenant: Sensitive::new(String::from(name), PUBLIC),
    };

    (|| {
        (|| {
            emit!(
                sink,
                Secret {
                    secret: Sensitive::new("private value", PRIVATE),
                }
            );
        })
        .enrich(&sink, tenant("fabrikam"))();
    })
    .enrich(&sink, tenant("contoso"))();
    sink.flush().unwrap();

    assert_eq!(
        *seen.lock(),
        [(
            Some(Value::String("redacted".into())),
            Some(Value::String("fabrikam".into())),
            None,
            None
        )]
    );
}

#[test]
fn held_event_is_sent_only_to_processors_that_want_it() {
    let logs = Recorder::new(EventDescription::is_log);
    let metrics = Recorder::new(EventDescription::contains_metrics);
    let sink = builder()
        .sampled(
            HoldUntilFlush::default(),
            processor_builder().processor(logs.clone()).processor(metrics.clone()),
        )
        .clock(SimpleClock::new_frozen())
        .build()
        .unwrap();

    // The enrichment entry has metric settings, but the message has no metric.
    (|| emit!(sink, Message { value: 1 })).enrich(
        &sink,
        Tenant {
            tenant: Sensitive::new(String::from("contoso"), PRIVATE),
        },
    )();
    emit!(sink, Count);
    sink.flush().unwrap();

    assert_eq!(
        (logs.received(), metrics.received()),
        (vec!["sampling.message", "flush"], vec!["sampling.count", "flush"])
    );
}

#[test]
fn event_of_a_dropped_batch_is_not_sent() {
    let recorder = Recorder::new(EventDescription::is_log);
    let sink = builder()
        .sampled(
            sample_fn(|context| {
                drop(SamplingBatch::one(context));
                SamplingBatch::empty()
            }),
            processor_builder().processor(recorder.clone()),
        )
        .clock(SimpleClock::new_frozen())
        .build()
        .unwrap();

    emit!(sink, Message { value: 1 });

    assert!(recorder.received().is_empty());
}

#[test]
fn event_returned_by_another_call_while_the_sampler_decides_is_sent_once() {
    /// Holds each event, and then waits until the sink flushed.
    struct WaitForFlush {
        sampler: HoldUntilFlush,
        held: mpsc::Sender<()>,
        flushed: Mutex<mpsc::Receiver<()>>,
    }

    impl EventSampler for WaitForFlush {
        fn should_sample(&self, context: EventSamplingContext<'_>) -> SamplingBatch {
            let batch = self.sampler.should_sample(context);
            self.held.send(()).unwrap();
            self.flushed.lock().recv().unwrap();
            batch
        }

        fn flush(&self) -> SamplingBatch {
            self.sampler.flush()
        }
    }

    let (held_sender, held_receiver) = mpsc::channel();
    let emitted_sender = held_sender.clone();
    let (flushed_sender, flushed_receiver) = mpsc::channel();
    let recorder = Recorder::new(EventDescription::is_log);
    let sink = builder()
        .sampled(
            WaitForFlush {
                sampler: HoldUntilFlush::default(),
                held: held_sender,
                flushed: Mutex::<_>::new(flushed_receiver),
            },
            processor_builder().processor(recorder.clone()),
        )
        .clock(SimpleClock::new_frozen())
        .build()
        .unwrap();

    thread::scope(|scope| {
        scope.spawn(|| {
            emit!(sink, Message { value: 1 });
            // Ends the wait below if the sampler did not get the event.
            emitted_sender.send(()).unwrap();
        });
        held_receiver.recv().unwrap();
        sink.flush().unwrap();
        flushed_sender.send(()).unwrap();
    });
    sink.flush().unwrap();

    assert_eq!(recorder.received(), ["flush", "sampling.message", "flush"]);
}

#[test]
fn events_are_sent_once_when_threads_return_the_events_of_other_threads() {
    const THREADS: usize = if cfg!(miri) { 2 } else { 8 };
    const EVENTS_PER_THREAD: usize = if cfg!(miri) { 20 } else { 2_000 };

    /// Holds every event, and returns all held events from every fourth call.
    #[derive(Default)]
    struct SendInGroups {
        calls: AtomicUsize,
        sampler: HoldUntilFlush,
    }

    impl EventSampler for SendInGroups {
        fn should_sample(&self, context: EventSamplingContext<'_>) -> SamplingBatch {
            let batch = self.sampler.should_sample(context);
            // Relaxed is enough: the count guards no other memory.
            if self.calls.fetch_add(1, Ordering::Relaxed) % 4 == 3 {
                self.sampler.flush()
            } else {
                batch
            }
        }

        fn flush(&self) -> SamplingBatch {
            self.sampler.flush()
        }
    }

    let recorder = Recorder::new(EventDescription::is_log);
    let sink = builder()
        .sampled(SendInGroups::default(), processor_builder().processor(recorder.clone()))
        .clock(SimpleClock::new_frozen())
        .build()
        .unwrap();

    thread::scope(|scope| {
        for _ in 0..THREADS {
            scope.spawn(|| {
                for _ in 0..EVENTS_PER_THREAD {
                    emit!(sink, Message { value: 1 });
                }
            });
        }
    });
    sink.flush().unwrap();

    let sent = recorder.received().iter().filter(|&&name| name == "sampling.message").count();
    assert_eq!(sent, THREADS * EVENTS_PER_THREAD);
}

#[test]
fn event_emitted_while_a_thread_ends_is_sampled() {
    /// Emits an event when it is dropped.
    struct EmitOnDrop(Sink);

    impl Drop for EmitOnDrop {
        fn drop(&mut self) {
            emit!(self.0, Alert);
        }
    }

    thread_local! {
        static AT_THREAD_END: RefCell<Option<EmitOnDrop>> = const { RefCell::new(None) };
    }

    let recorder = Recorder::new(EventDescription::is_log);
    let sink = builder()
        .sampled(DropEvent("health.check"), processor_builder().processor(recorder.clone()))
        .clock(SimpleClock::new_frozen())
        .build()
        .unwrap();

    thread::spawn(move || {
        // Set before the first event, so that it is dropped after the
        // thread-local values that the first event creates.
        AT_THREAD_END.set(Some(EmitOnDrop(sink.clone())));
        emit!(sink, Message { value: 1 });
    })
    .join()
    .unwrap();

    assert_eq!(recorder.received(), ["sampling.message", "sampling.alert"]);
}

#[test]
#[should_panic(expected = "a held event must be returned by the sampler that held it")]
fn event_returned_by_another_sampler_panics() {
    let held = Arc::new(Mutex::<_>::new(SamplingBatch::empty()));
    let first_held = Arc::clone(&held);
    let sink = builder()
        .sampled(
            sample_fn(move |context| {
                first_held.lock().push(context);
                SamplingBatch::empty()
            }),
            processor_builder().processor(Recorder::new(EventDescription::is_log)),
        )
        .sampled(
            sample_fn(move |_| mem::take(&mut *held.lock())),
            processor_builder().processor(Recorder::new(EventDescription::is_log)),
        )
        .clock(SimpleClock::new_frozen())
        .build()
        .unwrap();

    emit!(sink, Message { value: 1 });
}

#[test]
fn events_held_when_the_sink_is_dropped_are_not_sent() {
    let recorder = Recorder::new(EventDescription::is_log);
    let sink = builder()
        .sampled(HoldUntilFlush::default(), processor_builder().processor(recorder.clone()))
        .clock(SimpleClock::new_frozen())
        .build()
        .unwrap();

    emit!(sink, Message { value: 1 });
    drop(sink);

    assert!(recorder.received().is_empty());
}
