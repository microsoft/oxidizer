// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Public destination registration and filtering contracts.

#![expect(clippy::unwrap_used, reason = "test fixtures and assertions use unwrap for concise backtraces")]

use std::error::Error;
use std::fmt::{Debug, Display, Formatter};
use std::panic::{RefUnwindSafe, UnwindSafe};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc as StdArc, Mutex as StdMutex};
use std::time::Duration;

use log::LevelFilter;
use observed_destination_core::{
    DestinationResult, IntoLogDestination, IntoMetricDestination, LogDestination, LoggerProviderBuilderExt, MeterProviderBuilderExt,
    MetricDestination, SeverityFilter, severity_of_level,
};
use opentelemetry::InstrumentationScope;
use opentelemetry::logs::{LogRecord as _, Logger as _, LoggerProvider as _, Severity};
use opentelemetry_sdk::Resource;
use opentelemetry_sdk::error::OTelSdkResult;
use opentelemetry_sdk::logs::{InMemoryLogExporter, LogProcessor, SdkLogRecord, SdkLoggerProvider, SimpleLogProcessor};
use performables::arc::Arc;
use performables::sync::mutex::Mutex;

static_assertions::assert_impl_all!(SeverityFilter<InterestProbe>: UnwindSafe, RefUnwindSafe);

#[derive(Debug, Default)]
struct RecordingProcessor(Arc<Mutex<Vec<&'static str>>>);

impl LogProcessor for RecordingProcessor {
    fn emit(&self, _: &mut SdkLogRecord, _: &InstrumentationScope) {
        self.0.lock().push("emit");
    }

    fn force_flush(&self) -> OTelSdkResult {
        self.0.lock().push("flush");
        Ok(())
    }

    fn shutdown_with_timeout(&self, timeout: Duration) -> OTelSdkResult {
        assert_eq!(timeout, Duration::from_secs(5));
        self.0.lock().push("shutdown_with_timeout");
        Ok(())
    }

    fn set_resource(&mut self, resource: &Resource) {
        assert_eq!(resource.get(&"service.name".into()), Some("example".into()));
        self.0.lock().push("resource");
    }
}

#[test]
fn shutdown_with_timeout_stops_interest_and_forwarding() {
    let inner = RecordingProcessor::default();
    let calls = Arc::clone(&inner.0);
    let filter = SeverityFilter::new(Some(Severity::Warn), inner);
    let provider = SdkLoggerProvider::builder().build();
    let logger = provider.logger("shutdown");
    let scope = InstrumentationScope::builder("shutdown").build();
    let mut record = logger.create_log_record();
    record.set_severity_number(Severity::Error);

    filter.shutdown_with_timeout(Duration::from_secs(5)).unwrap();
    filter.emit(&mut record, &scope);

    assert_eq!(*calls.lock(), ["shutdown_with_timeout"]);
    assert!(!filter.event_enabled(Severity::Error, "target", Some("event")));
}

#[test]
fn severity_threshold_preserves_lifecycle_and_accepts_unspecified_severity() {
    let inner = RecordingProcessor::default();
    let calls = Arc::clone(&inner.0);
    let mut filter = SeverityFilter::new(Some(Severity::Warn), inner);

    filter.set_resource(&Resource::builder_empty().with_service_name("example").build());

    let provider = SdkLoggerProvider::builder().build();
    let logger = provider.logger("test");
    let scope = InstrumentationScope::builder("test").build();
    let mut record = logger.create_log_record();

    filter.emit(&mut record, &scope);

    for (level, severity) in [
        (LevelFilter::Trace, Some(Severity::Trace)),
        (LevelFilter::Debug, Some(Severity::Debug)),
        (LevelFilter::Info, Some(Severity::Info)),
        (LevelFilter::Warn, Some(Severity::Warn)),
        (LevelFilter::Error, Some(Severity::Error)),
        (LevelFilter::Off, None),
    ] {
        assert_eq!(severity_of_level(level), severity);
    }

    for (severity, should_emit) in [(Severity::Info, false), (Severity::Warn, true)] {
        record.set_severity_number(severity);
        let calls_before = calls.lock().len();

        filter.emit(&mut record, &scope);

        assert_eq!(
            calls.lock().len(),
            calls_before + usize::from(should_emit),
            "unexpected filtering for {severity:?}"
        );
    }

    filter.force_flush().unwrap();
    filter.shutdown().unwrap();
    filter.emit(&mut record, &scope);

    assert_eq!(*calls.lock(), ["resource", "emit", "emit", "flush", "shutdown_with_timeout"]);
}

#[test]
fn severity_filter_formats_debug_output() {
    for threshold in [Some(Severity::Warn), None] {
        let filter = SeverityFilter::new(threshold, RecordingProcessor::default());
        assert!(!format!("{filter:?}").is_empty());
    }
}

#[test]
fn severity_interest_matches_emission_for_each_log_level() {
    for level in [
        LevelFilter::Trace,
        LevelFilter::Debug,
        LevelFilter::Info,
        LevelFilter::Warn,
        LevelFilter::Error,
        LevelFilter::Off,
    ] {
        let exporter = InMemoryLogExporter::default();
        let filter = SeverityFilter::new(severity_of_level(level), SimpleLogProcessor::new(exporter.clone()));
        let provider = SdkLoggerProvider::builder().build();
        let logger = provider.logger("severity-test");
        let scope = InstrumentationScope::builder("severity-test").build();
        for severity in [
            Severity::Trace,
            Severity::Debug,
            Severity::Info,
            Severity::Warn,
            Severity::Error,
            Severity::Fatal,
        ] {
            let expected = severity_of_level(level).is_some_and(|s| severity >= s);
            assert_eq!(
                filter.event_enabled(severity, "target", Some("event")),
                expected,
                "{level:?} / {severity:?}"
            );
            let mut record = logger.create_log_record();
            record.set_severity_number(severity);
            let emitted_before = exporter.get_emitted_logs().unwrap().len();
            filter.emit(&mut record, &scope);
            assert_eq!(
                exporter.get_emitted_logs().unwrap().len(),
                emitted_before + usize::from(expected),
                "{level:?} / {severity:?}"
            );
        }

        filter.shutdown().unwrap();
        assert!(!filter.event_enabled(Severity::Fatal, "target", Some("event")));
        let mut record = logger.create_log_record();
        record.set_severity_number(Severity::Fatal);
        filter.emit(&mut record, &scope);
        assert!(exporter.get_emitted_logs().unwrap().is_empty());
    }
}

#[derive(Debug)]
struct InterestProbe(Arc<AtomicUsize>);

impl LogProcessor for InterestProbe {
    fn emit(&self, _: &mut SdkLogRecord, _: &InstrumentationScope) {}

    fn force_flush(&self) -> OTelSdkResult {
        Ok(())
    }

    fn event_enabled(&self, level: Severity, target: &str, name: Option<&str>) -> bool {
        // This callback-only tally is read by the calling thread and publishes no other state.
        self.0.fetch_add(1, Ordering::Relaxed);
        level == Severity::Error && target == "included" && name == Some("included")
    }
}

#[test]
fn severity_interest_preserves_the_inner_filter() {
    let calls = Arc::new(AtomicUsize::new(0));
    let filter = SeverityFilter::new(Some(Severity::Warn), InterestProbe(Arc::clone(&calls)));

    assert!(!filter.event_enabled(Severity::Info, "included", Some("included")));
    assert_eq!(calls.load(Ordering::Relaxed), 0);
    assert!(!filter.event_enabled(Severity::Error, "excluded", Some("included")));
    assert!(!filter.event_enabled(Severity::Error, "included", Some("excluded")));
    assert!(!filter.event_enabled(Severity::Warn, "included", Some("included")));
    assert!(filter.event_enabled(Severity::Error, "included", Some("included")));
    assert_eq!(calls.load(Ordering::Relaxed), 4);

    filter.shutdown().unwrap();
    assert!(!filter.event_enabled(Severity::Error, "included", Some("included")));
    assert_eq!(calls.load(Ordering::Relaxed), 4);
}

#[derive(Debug, PartialEq)]
struct ConversionDestination {
    id: u32,
}

impl LogDestination for ConversionDestination {
    fn register(
        self,
        builder: opentelemetry_sdk::logs::LoggerProviderBuilder,
    ) -> DestinationResult<opentelemetry_sdk::logs::LoggerProviderBuilder> {
        Ok(builder)
    }
}

impl MetricDestination for ConversionDestination {
    fn register(
        self,
        builder: opentelemetry_sdk::metrics::MeterProviderBuilder,
    ) -> DestinationResult<opentelemetry_sdk::metrics::MeterProviderBuilder> {
        Ok(builder)
    }
}

#[test]
fn log_destination_is_into_log_destination() {
    let destination = ConversionDestination { id: 1 };

    assert_eq!(destination.into_log_destination(), ConversionDestination { id: 1 });
}

#[test]
fn metric_destination_is_into_metric_destination() {
    let destination = ConversionDestination { id: 2 };

    assert_eq!(destination.into_metric_destination(), ConversionDestination { id: 2 });
}

#[derive(Debug, Clone)]
struct RegistrationDestination {
    should_succeed: bool,
    registered_log: StdArc<StdMutex<bool>>,
    registered_metric: StdArc<StdMutex<bool>>,
}

impl RegistrationDestination {
    fn new(should_succeed: bool) -> Self {
        Self {
            should_succeed,
            registered_log: StdArc::new(StdMutex::new(false)),
            registered_metric: StdArc::new(StdMutex::new(false)),
        }
    }
}

#[derive(Debug)]
struct RegistrationError {
    id: u32,
}

impl Display for RegistrationError {
    fn fmt(&self, f: &mut Formatter<'_>) -> std::fmt::Result {
        write!(f, "RegistrationError, id: {}", self.id)
    }
}

impl Error for RegistrationError {}

impl LogDestination for RegistrationDestination {
    fn register(
        self,
        builder: opentelemetry_sdk::logs::LoggerProviderBuilder,
    ) -> DestinationResult<opentelemetry_sdk::logs::LoggerProviderBuilder> {
        if self.should_succeed {
            *self.registered_log.lock().unwrap() = true;
            Ok(builder)
        } else {
            Err(RegistrationError { id: 1 }.into())
        }
    }
}

impl MetricDestination for RegistrationDestination {
    fn register(
        self,
        builder: opentelemetry_sdk::metrics::MeterProviderBuilder,
    ) -> DestinationResult<opentelemetry_sdk::metrics::MeterProviderBuilder> {
        if self.should_succeed {
            *self.registered_metric.lock().unwrap() = true;
            Ok(builder)
        } else {
            Err(RegistrationError { id: 1 }.into())
        }
    }
}

#[test]
fn logger_provider_builder_ext_registers_destination() {
    let destination = RegistrationDestination::new(true);

    let result = SdkLoggerProvider::builder().register(destination.clone());

    assert!(result.is_ok(), "Expected successful registration, but got an error");
    assert!(*destination.registered_log.lock().unwrap(), "Log destination was not registered");
}

#[test]
fn logger_provider_builder_ext_propagates_error() {
    let result = SdkLoggerProvider::builder().register(RegistrationDestination::new(false));

    assert!(result.is_err(), "Expected registration to fail, but it succeeded");

    let registration_error = result.unwrap_err().downcast::<RegistrationError>();
    assert!(registration_error.is_ok(), "Unexpected error type");

    let registration_error = registration_error.unwrap();
    assert_eq!(registration_error.id, 1, "Error details not preserved");
    assert_eq!(registration_error.to_string(), "RegistrationError, id: 1");
}

#[test]
fn meter_provider_builder_ext_registers_destination() {
    let destination = RegistrationDestination::new(true);

    let result = opentelemetry_sdk::metrics::SdkMeterProvider::builder().register(destination.clone());

    assert!(result.is_ok(), "Expected successful registration, but got an error");
    assert!(
        *destination.registered_metric.lock().unwrap(),
        "Metric destination was not registered"
    );
}

#[test]
fn meter_provider_builder_ext_propagates_error() {
    let result = opentelemetry_sdk::metrics::SdkMeterProvider::builder().register(RegistrationDestination::new(false));

    assert!(result.is_err(), "Expected registration to fail, but it succeeded");

    let registration_error = result.unwrap_err().downcast::<RegistrationError>();
    assert!(registration_error.is_ok(), "Unexpected error type");

    let registration_error = registration_error.unwrap();
    assert_eq!(registration_error.id, 1, "Error details not preserved");
    assert_eq!(registration_error.to_string(), "RegistrationError, id: 1");
}
