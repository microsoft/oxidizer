// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use std::ops::ControlFlow;
use std::panic::panic_any;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};

use observed::metadata::{EventDescription, FieldDescriptor, InstrumentKind, LogFieldEntry, MetricFieldEntry};
use observed::processing::{EventProcessor, EventView, FieldValueFn};
use observed::{Event, FlushError, Severity, Sink, Text};
use observed_testing::{ExpectedEvent, TEST_ID};
use tick::SimpleClock;

use crate::utils::TelemetryHelper;
use crate::{Recovery, RecoveryInfo};

/// A Tower service whose `poll_ready` always returns an error.
///
/// Tests whether middleware returns readiness failures from the inner service.
#[derive(Clone, Debug)]
pub(crate) struct FailReadyService;

impl tower_service::Service<String> for FailReadyService {
    type Response = String;
    type Error = String;
    type Future = Pin<Box<dyn Future<Output = Result<String, String>> + Send>>;

    fn poll_ready(&mut self, _cx: &mut Context<'_>) -> Poll<Result<(), Self::Error>> {
        Poll::Ready(Err("inner service unavailable".to_string()))
    }

    fn call(&mut self, _req: String) -> Self::Future {
        unreachable!("call should not be invoked when poll_ready fails")
    }
}

pub(crate) type Instrument = (&'static str, InstrumentKind, &'static str, &'static str);

pub(crate) const RESILIENCE_EVENT_COUNTER: Instrument = (
    "resilience.event",
    InstrumentKind::Counter,
    "Emitted upon the occurrence of a resilience event.",
    "u64",
);

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct EventSchema {
    pub(crate) instrument: Option<Instrument>,
    pub(crate) log_keys: Vec<&'static str>,
    pub(crate) metric_keys: Vec<&'static str>,
}

pub(crate) fn event_schema<E: Event>(event: &E) -> EventSchema {
    let mut log_keys = Vec::new();
    let mut metric_keys = Vec::new();
    let _ = event.visit_fields(&mut |field: &FieldDescriptor, _: &FieldValueFn<'_>| {
        log_keys.extend(field.log().map(LogFieldEntry::key));
        metric_keys.extend(field.metric().map(MetricFieldEntry::key));
        ControlFlow::Continue(())
    });
    EventSchema {
        instrument: E::DESCRIPTION
            .metric()
            .map(|metric| (metric.instrument_name(), metric.kind(), metric.description(), metric.unit())),
        log_keys,
        metric_keys,
    }
}

pub(crate) fn expected_event(
    name: &str,
    severity: Severity,
    message: &str,
    pipeline_name: &'static str,
    strategy_name: &'static str,
    event_name: &'static str,
) -> ExpectedEvent {
    ExpectedEvent::new(name, severity)
        .body(message)
        .dimension("resilience.pipeline.name", pipeline_name)
        .dimension("resilience.strategy.name", strategy_name)
        .dimension("resilience.event.name", event_name)
        .metric()
}

pub(crate) fn telemetry() -> TelemetryHelper {
    TelemetryHelper {
        sink: Sink::noop(),
        pipeline_name: Text::from("pipeline"),
        strategy_name: Text::from("strategy"),
    }
}

/// Returns a sink whose processor panics with the name of each event that it gets.
pub(crate) fn panicking_sink() -> Sink {
    Sink::builder(TEST_ID)
        .clock(SimpleClock::new_frozen())
        .processors(vec![Arc::new(PanickingProcessor)])
        .build()
}

struct PanickingProcessor;

impl EventProcessor for PanickingProcessor {
    fn is_interested(&self, _: &EventDescription) -> bool {
        true
    }

    fn process(&self, event: &EventView<'_>) {
        panic_any(event.name());
    }

    fn flush(&self) -> Result<(), FlushError> {
        Ok(())
    }
}

#[derive(Debug)]
pub(crate) struct RecoverableType(RecoveryInfo);

impl Recovery for RecoverableType {
    fn recovery(&self) -> RecoveryInfo {
        self.0.clone()
    }
}

impl From<RecoveryInfo> for RecoverableType {
    fn from(recovery: RecoveryInfo) -> Self {
        Self(recovery)
    }
}
