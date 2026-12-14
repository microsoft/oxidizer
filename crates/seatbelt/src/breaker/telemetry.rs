// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use std::time::Duration;

use observed::{Text, event};

use crate::breaker::{CircuitState, ExecutionInfo, ExecutionResult, Stats};
use crate::utils::TelemetryHelper;

#[event("seatbelt.circuit_breaker.rejected")]
#[warning("circuit breaker rejected the input")]
#[counter(
    name = "resilience.event",
    desc = "Emitted upon the occurrence of a resilience event.",
    unit = "u64"
)]
pub(super) struct CircuitRejectedEvent<'a> {
    #[dimension(log = "resilience.pipeline.name", metric = "resilience.pipeline.name")]
    #[unredacted]
    pipeline: &'a Text,
    #[dimension(log = "resilience.strategy.name", metric = "resilience.strategy.name")]
    #[unredacted]
    strategy: &'a Text,
    #[dimension(log = exclude, metric = "resilience.event.name")]
    #[unredacted]
    event: &'static str,
    #[dimension(log = "resilience.circuit_breaker.state", metric = "resilience.circuit_breaker.state")]
    #[unredacted]
    state: &'static str,
    #[dimension(log = "resilience.circuit_breaker.id", metric = "resilience.circuit_breaker.id")]
    #[unredacted]
    breaker_id: &'a Text,
}

impl<'a> CircuitRejectedEvent<'a> {
    pub(super) fn new(telemetry: &'a TelemetryHelper, breaker_id: &'a Text) -> Self {
        Self {
            pipeline: &telemetry.pipeline_name,
            strategy: &telemetry.strategy_name,
            event: "circuit_rejected",
            state: CircuitState::Open.as_str(),
            breaker_id,
        }
    }
}

#[event("seatbelt.circuit_breaker.probe")]
#[info("circuit breaker probe ended")]
#[counter(
    name = "resilience.event",
    desc = "Emitted upon the occurrence of a resilience event.",
    unit = "u64"
)]
pub(super) struct CircuitProbeEvent<'a> {
    #[dimension(log = "resilience.pipeline.name", metric = "resilience.pipeline.name")]
    #[unredacted]
    pipeline: &'a Text,
    #[dimension(log = "resilience.strategy.name", metric = "resilience.strategy.name")]
    #[unredacted]
    strategy: &'a Text,
    #[dimension(log = exclude, metric = "resilience.event.name")]
    #[unredacted]
    event: &'static str,
    #[dimension(log = "resilience.circuit_breaker.state", metric = "resilience.circuit_breaker.state")]
    #[unredacted]
    state: &'static str,
    #[dimension(log = "resilience.circuit_breaker.id", metric = "resilience.circuit_breaker.id")]
    #[unredacted]
    breaker_id: &'a Text,
    #[dimension(
        log = "resilience.circuit_breaker.probe.result",
        metric = "resilience.circuit_breaker.probe.result"
    )]
    #[unredacted]
    probe_result: &'static str,
}

impl<'a> CircuitProbeEvent<'a> {
    pub(super) fn new(telemetry: &'a TelemetryHelper, breaker_id: &'a Text, result: ExecutionResult) -> Self {
        Self {
            pipeline: &telemetry.pipeline_name,
            strategy: &telemetry.strategy_name,
            event: "circuit_probe",
            state: CircuitState::HalfOpen.as_str(),
            breaker_id,
            probe_result: result.as_str(),
        }
    }
}

#[event("seatbelt.circuit_breaker.opened")]
#[warning("circuit breaker opened because the failure rate reached the threshold")]
#[counter(
    name = "resilience.event",
    desc = "Emitted upon the occurrence of a resilience event.",
    unit = "u64"
)]
pub(super) struct CircuitOpenedEvent<'a> {
    #[dimension(log = "resilience.pipeline.name", metric = "resilience.pipeline.name")]
    #[unredacted]
    pipeline: &'a Text,
    #[dimension(log = "resilience.strategy.name", metric = "resilience.strategy.name")]
    #[unredacted]
    strategy: &'a Text,
    #[dimension(log = exclude, metric = "resilience.event.name")]
    #[unredacted]
    event: &'static str,
    #[dimension(log = "resilience.circuit_breaker.state", metric = "resilience.circuit_breaker.state")]
    #[unredacted]
    state: &'static str,
    #[dimension(log = "resilience.circuit_breaker.id", metric = "resilience.circuit_breaker.id")]
    #[unredacted]
    breaker_id: &'a Text,
    #[dimension(log = "resilience.circuit_breaker.execs.total")]
    #[unredacted]
    execs_total: u32,
    #[dimension(log = "resilience.circuit_breaker.execs.succeeded")]
    #[unredacted]
    execs_succeeded: u32,
    #[dimension(log = "resilience.circuit_breaker.execs.failed")]
    #[unredacted]
    execs_failed: u32,
    #[dimension(log = "resilience.circuit_breaker.execs.abandoned")]
    #[unredacted]
    execs_abandoned: u32,
}

impl<'a> CircuitOpenedEvent<'a> {
    pub(super) fn new(telemetry: &'a TelemetryHelper, breaker_id: &'a Text, counts: ExecutionInfo) -> Self {
        Self {
            pipeline: &telemetry.pipeline_name,
            strategy: &telemetry.strategy_name,
            event: "circuit_opened",
            state: CircuitState::Open.as_str(),
            breaker_id,
            execs_total: counts.total(),
            execs_succeeded: counts.succeeded,
            execs_failed: counts.failed,
            execs_abandoned: counts.abandoned,
        }
    }
}

#[event("seatbelt.circuit_breaker.closed")]
#[info("circuit breaker closed because probing succeeded")]
#[counter(
    name = "resilience.event",
    desc = "Emitted upon the occurrence of a resilience event.",
    unit = "u64"
)]
pub(super) struct CircuitClosedEvent<'a> {
    #[dimension(log = "resilience.pipeline.name", metric = "resilience.pipeline.name")]
    #[unredacted]
    pipeline: &'a Text,
    #[dimension(log = "resilience.strategy.name", metric = "resilience.strategy.name")]
    #[unredacted]
    strategy: &'a Text,
    #[dimension(log = exclude, metric = "resilience.event.name")]
    #[unredacted]
    event: &'static str,
    #[dimension(log = "resilience.circuit_breaker.state", metric = "resilience.circuit_breaker.state")]
    #[unredacted]
    state: &'static str,
    #[dimension(log = "resilience.circuit_breaker.id", metric = "resilience.circuit_breaker.id")]
    #[unredacted]
    breaker_id: &'a Text,
    #[dimension(log = "resilience.circuit_breaker.open.duration")]
    #[unredacted]
    open_duration: u64,
    #[dimension(log = "resilience.circuit_breaker.probes.total")]
    #[unredacted]
    probes_total: u32,
    #[dimension(log = "resilience.circuit_breaker.probes.succeeded")]
    #[unredacted]
    probes_succeeded: u32,
    #[dimension(log = "resilience.circuit_breaker.probes.failed")]
    #[unredacted]
    probes_failed: u32,
    #[dimension(log = "resilience.circuit_breaker.probes.abandoned")]
    #[unredacted]
    probes_abandoned: u32,
    #[dimension(log = "resilience.circuit_breaker.probes.lost")]
    #[unredacted]
    probes_lost: usize,
    #[dimension(log = "resilience.circuit_breaker.execs.lost")]
    #[unredacted]
    execs_lost: usize,
    #[dimension(log = "resilience.circuit_breaker.rejections")]
    #[unredacted]
    rejections: usize,
    #[dimension(log = "resilience.circuit_breaker.re_opened")]
    #[unredacted]
    re_opened: usize,
}

impl<'a> CircuitClosedEvent<'a> {
    pub(super) fn new(telemetry: &'a TelemetryHelper, breaker_id: &'a Text, stats: &Stats, open_duration: Duration) -> Self {
        Self {
            pipeline: &telemetry.pipeline_name,
            strategy: &telemetry.strategy_name,
            event: "circuit_closed",
            state: CircuitState::Closed.as_str(),
            breaker_id,
            open_duration: open_duration.as_secs(),
            probes_total: stats.probes.total(),
            probes_succeeded: stats.probes.succeeded,
            probes_failed: stats.probes.failed,
            probes_abandoned: stats.probes.abandoned,
            probes_lost: stats.probes_lost,
            execs_lost: stats.executions_lost,
            rejections: stats.rejected,
            re_opened: stats.re_opened,
        }
    }
}

#[cfg(test)]
mod tests {
    use tick::Clock;

    use super::*;
    use crate::testing::{EventSchema, RESILIENCE_EVENT_COUNTER, event_schema, telemetry};

    const COMMON_LOG_KEYS: [&str; 4] = [
        "resilience.pipeline.name",
        "resilience.strategy.name",
        "resilience.circuit_breaker.state",
        "resilience.circuit_breaker.id",
    ];

    const COMMON_METRIC_KEYS: [&str; 5] = [
        "resilience.pipeline.name",
        "resilience.strategy.name",
        "resilience.event.name",
        "resilience.circuit_breaker.state",
        "resilience.circuit_breaker.id",
    ];

    #[test]
    fn rejected_event_schema() {
        assert_eq!(
            event_schema(&CircuitRejectedEvent::new(&telemetry(), &Text::from("id"))),
            EventSchema {
                instrument: Some(RESILIENCE_EVENT_COUNTER),
                log_keys: COMMON_LOG_KEYS.to_vec(),
                metric_keys: COMMON_METRIC_KEYS.to_vec(),
            }
        );
    }

    #[test]
    fn probe_event_schema() {
        assert_eq!(
            event_schema(&CircuitProbeEvent::new(&telemetry(), &Text::from("id"), ExecutionResult::Success)),
            EventSchema {
                instrument: Some(RESILIENCE_EVENT_COUNTER),
                log_keys: [COMMON_LOG_KEYS.as_slice(), &["resilience.circuit_breaker.probe.result"]].concat(),
                metric_keys: [COMMON_METRIC_KEYS.as_slice(), &["resilience.circuit_breaker.probe.result"]].concat(),
            }
        );
    }

    #[test]
    fn opened_event_schema() {
        assert_eq!(
            event_schema(&CircuitOpenedEvent::new(&telemetry(), &Text::from("id"), ExecutionInfo::default())),
            EventSchema {
                instrument: Some(RESILIENCE_EVENT_COUNTER),
                log_keys: [
                    COMMON_LOG_KEYS.as_slice(),
                    &[
                        "resilience.circuit_breaker.execs.total",
                        "resilience.circuit_breaker.execs.succeeded",
                        "resilience.circuit_breaker.execs.failed",
                        "resilience.circuit_breaker.execs.abandoned",
                    ],
                ]
                .concat(),
                metric_keys: COMMON_METRIC_KEYS.to_vec(),
            }
        );
    }

    #[test]
    fn closed_event_schema() {
        let stats = Stats::new(Clock::new_frozen().instant());

        assert_eq!(
            event_schema(&CircuitClosedEvent::new(&telemetry(), &Text::from("id"), &stats, Duration::ZERO)),
            EventSchema {
                instrument: Some(RESILIENCE_EVENT_COUNTER),
                log_keys: [
                    COMMON_LOG_KEYS.as_slice(),
                    &[
                        "resilience.circuit_breaker.open.duration",
                        "resilience.circuit_breaker.probes.total",
                        "resilience.circuit_breaker.probes.succeeded",
                        "resilience.circuit_breaker.probes.failed",
                        "resilience.circuit_breaker.probes.abandoned",
                        "resilience.circuit_breaker.probes.lost",
                        "resilience.circuit_breaker.execs.lost",
                        "resilience.circuit_breaker.rejections",
                        "resilience.circuit_breaker.re_opened",
                    ],
                ]
                .concat(),
                metric_keys: COMMON_METRIC_KEYS.to_vec(),
            }
        );
    }
}
