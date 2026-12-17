// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Log-level filtering for log destinations.

use std::any::type_name;
use std::sync::atomic;
use std::time::Duration;

use opentelemetry::logs::Severity;
use opentelemetry_sdk::error::OTelSdkResult;
use opentelemetry_sdk::logs::{LogProcessor, SdkLogRecord};
/// A log-level (severity) filtering processor that wraps another [`LogProcessor`].
///
/// Records with severity below the configured threshold are dropped.
/// Records without a severity are treated as [`Severity::Fatal`] for this comparison.
/// A `None` threshold or shutdown disables all logging, including records without a severity.
pub struct SeverityFilter<T: LogProcessor> {
    severity: Option<Severity>,
    inner: T,
    is_shutdown: atomic::AtomicBool,
}

impl<T: LogProcessor> SeverityFilter<T> {
    /// Creates a new [`SeverityFilter`] that wraps the given inner processor.
    ///
    /// For `severity`, `None` disables all logging, while `Some(severity)` drops records below that severity.
    pub fn new(severity: Option<Severity>, inner: T) -> Self {
        Self {
            severity,
            inner,
            is_shutdown: atomic::AtomicBool::new(false),
        }
    }
}

impl<T: LogProcessor> std::fmt::Debug for SeverityFilter<T> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "{}({}, {:?})",
            type_name::<Self>(),
            self.severity.map_or("None", |s| s.name()),
            self.inner
        )
    }
}

impl<T: LogProcessor> LogProcessor for SeverityFilter<T> {
    fn event_enabled(&self, level: Severity, target: &str, name: Option<&str>) -> bool {
        self.severity.is_some_and(|s| {
            !self.is_shutdown.load(atomic::Ordering::SeqCst) && level >= s && self.inner.event_enabled(level, target, name)
        })
    }

    fn emit(&self, data: &mut SdkLogRecord, instrumentation: &opentelemetry::InstrumentationScope) {
        let Some(severity) = self.severity else {
            return;
        };

        if self.is_shutdown.load(atomic::Ordering::SeqCst) {
            return;
        }

        let record_severity = data.severity_number().unwrap_or(Severity::Fatal);

        if record_severity >= severity {
            self.inner.emit(data, instrumentation);
        }
    }

    fn force_flush(&self) -> OTelSdkResult {
        self.inner.force_flush()
    }

    fn shutdown(&self) -> OTelSdkResult {
        self.is_shutdown.store(true, atomic::Ordering::SeqCst);
        self.inner.shutdown()
    }

    fn shutdown_with_timeout(&self, timeout: Duration) -> OTelSdkResult {
        self.is_shutdown.store(true, atomic::Ordering::SeqCst);
        self.inner.shutdown_with_timeout(timeout)
    }

    fn set_resource(&mut self, resource: &opentelemetry_sdk::Resource) {
        self.inner.set_resource(resource);
    }
}

/// Converts a [`log::LevelFilter`] to an `OTel` [`Severity`].
///
/// Returns `None` for `log::LevelFilter::Off` which disables all logging.
#[must_use]
pub const fn severity_of_level(level: log::LevelFilter) -> Option<Severity> {
    match level {
        log::LevelFilter::Trace => Some(Severity::Trace),
        log::LevelFilter::Debug => Some(Severity::Debug),
        log::LevelFilter::Info => Some(Severity::Info),
        log::LevelFilter::Warn => Some(Severity::Warn),
        log::LevelFilter::Error => Some(Severity::Error),
        log::LevelFilter::Off => None,
    }
}
