// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use observed::{Text, event};

use crate::utils::TelemetryHelper;

#[event("seatbelt.fallback")]
#[warning("invalid output, using fallback")]
#[counter(
    name = "resilience.event",
    desc = "Emitted upon the occurrence of a resilience event.",
    unit = "u64"
)]
pub(super) struct FallbackEvent<'a> {
    #[dimension(log = "resilience.pipeline.name", metric = "resilience.pipeline.name")]
    #[unredacted]
    pipeline: &'a Text,
    #[dimension(log = "resilience.strategy.name", metric = "resilience.strategy.name")]
    #[unredacted]
    strategy: &'a Text,
    #[dimension(log = exclude, metric = "resilience.event.name")]
    #[unredacted]
    event: &'static str,
}

impl<'a> FallbackEvent<'a> {
    pub(super) fn new(telemetry: &'a TelemetryHelper) -> Self {
        Self {
            pipeline: &telemetry.pipeline_name,
            strategy: &telemetry.strategy_name,
            event: "fallback",
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::{EventSchema, RESILIENCE_EVENT_COUNTER, event_schema, telemetry};

    #[test]
    fn fallback_event_schema() {
        assert_eq!(
            event_schema(&FallbackEvent::new(&telemetry())),
            EventSchema {
                instrument: Some(RESILIENCE_EVENT_COUNTER),
                log_keys: vec!["resilience.pipeline.name", "resilience.strategy.name"],
                metric_keys: vec!["resilience.pipeline.name", "resilience.strategy.name", "resilience.event.name"],
            }
        );
    }
}
