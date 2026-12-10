// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use std::time::Duration;

use observed::{Text, event};

use crate::utils::TelemetryHelper;

#[event("seatbelt.chaos.latency")]
#[warning("chaos latency delays the call")]
#[counter(
    name = "resilience.event",
    desc = "Emitted upon the occurrence of a resilience event.",
    unit = "u64"
)]
pub(super) struct LatencyEvent<'a> {
    #[dimension(log = "resilience.pipeline.name", metric = "resilience.pipeline.name")]
    #[unredacted]
    pipeline: &'a Text,
    #[dimension(log = "resilience.strategy.name", metric = "resilience.strategy.name")]
    #[unredacted]
    strategy: &'a Text,
    #[dimension(log = exclude, metric = "resilience.event.name")]
    #[unredacted]
    event: &'static str,
    #[dimension(log = "resilience.latency.ms")]
    #[unredacted]
    latency_ms: u64,
}

impl<'a> LatencyEvent<'a> {
    pub(super) fn new(telemetry: &'a TelemetryHelper, latency: Duration) -> Self {
        Self {
            pipeline: &telemetry.pipeline_name,
            strategy: &telemetry.strategy_name,
            event: "chaos_latency",
            latency_ms: u64::try_from(latency.as_millis()).unwrap_or(u64::MAX),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::{EventSchema, RESILIENCE_EVENT_COUNTER, event_schema, telemetry};

    #[test]
    fn latency_event_schema() {
        assert_eq!(
            event_schema(&LatencyEvent::new(&telemetry(), Duration::ZERO)),
            EventSchema {
                instrument: Some(RESILIENCE_EVENT_COUNTER),
                log_keys: vec!["resilience.pipeline.name", "resilience.strategy.name", "resilience.latency.ms"],
                metric_keys: vec!["resilience.pipeline.name", "resilience.strategy.name", "resilience.event.name"],
            }
        );
    }

    #[test]
    fn latency_longer_than_u64_max_milliseconds_reports_u64_max() {
        assert_eq!(LatencyEvent::new(&telemetry(), Duration::MAX).latency_ms, u64::MAX);
    }
}
