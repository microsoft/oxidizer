// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use std::time::Duration;

use observed::{Text, event};

use crate::utils::TelemetryHelper;

#[event("seatbelt.timeout")]
#[warning("operation timed out")]
#[counter(
    name = "resilience.event",
    desc = "Emitted upon the occurrence of a resilience event.",
    unit = "u64"
)]
pub(super) struct TimeoutEvent<'a> {
    #[dimension(log = "resilience.pipeline.name", metric = "resilience.pipeline.name")]
    #[unredacted]
    pipeline: &'a Text,
    #[dimension(log = "resilience.strategy.name", metric = "resilience.strategy.name")]
    #[unredacted]
    strategy: &'a Text,
    #[dimension(log = exclude, metric = "resilience.event.name")]
    #[unredacted]
    event: &'static str,
    #[dimension(log = "resilience.timeout.ms")]
    #[unredacted]
    timeout_ms: u64,
}

impl<'a> TimeoutEvent<'a> {
    pub(super) fn new(telemetry: &'a TelemetryHelper, timeout: Duration) -> Self {
        Self {
            pipeline: &telemetry.pipeline_name,
            strategy: &telemetry.strategy_name,
            event: "timeout",
            timeout_ms: u64::try_from(timeout.as_millis()).unwrap_or(u64::MAX),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::{EventSchema, RESILIENCE_EVENT_COUNTER, event_schema, telemetry};

    #[test]
    fn timeout_event_schema() {
        assert_eq!(
            event_schema(&TimeoutEvent::new(&telemetry(), Duration::ZERO)),
            EventSchema {
                instrument: Some(RESILIENCE_EVENT_COUNTER),
                log_keys: vec!["resilience.pipeline.name", "resilience.strategy.name", "resilience.timeout.ms"],
                metric_keys: vec!["resilience.pipeline.name", "resilience.strategy.name", "resilience.event.name"],
            }
        );
    }

    #[test]
    fn timeout_longer_than_u64_max_milliseconds_reports_u64_max() {
        assert_eq!(TimeoutEvent::new(&telemetry(), Duration::MAX).timeout_ms, u64::MAX);
    }
}
