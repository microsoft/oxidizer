// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use std::time::Duration;

use observed::{Text, event};

use crate::utils::TelemetryHelper;
use crate::{Attempt, RecoveryKind};

#[event("seatbelt.retry")]
#[warning("attempt failed")]
#[counter(
    name = "resilience.event",
    desc = "Emitted upon the occurrence of a resilience event.",
    unit = "u64"
)]
pub(super) struct RetryEvent<'a> {
    #[dimension(log = "resilience.pipeline.name", metric = "resilience.pipeline.name")]
    #[unredacted]
    pipeline: &'a Text,
    #[dimension(log = "resilience.strategy.name", metric = "resilience.strategy.name")]
    #[unredacted]
    strategy: &'a Text,
    #[dimension(log = exclude, metric = "resilience.event.name")]
    #[unredacted]
    event: &'static str,
    #[dimension(log = "resilience.attempt.index", metric = "resilience.attempt.index")]
    #[unredacted]
    attempt_index: u32,
    #[dimension(log = "resilience.attempt.is_last", metric = "resilience.attempt.is_last")]
    #[unredacted]
    attempt_is_last: bool,
    #[dimension(log = "resilience.attempt.recovery.kind", metric = "resilience.attempt.recovery.kind")]
    #[unredacted]
    recovery_kind: &'static str,
    #[dimension(log = "resilience.retry.delay")]
    #[unredacted]
    retry_delay: f64,
}

impl<'a> RetryEvent<'a> {
    pub(super) fn new(telemetry: &'a TelemetryHelper, attempt: Attempt, retry_delay: Duration, recovery_kind: RecoveryKind) -> Self {
        Self {
            pipeline: &telemetry.pipeline_name,
            strategy: &telemetry.strategy_name,
            event: "retry",
            attempt_index: attempt.index(),
            attempt_is_last: attempt.is_last(),
            recovery_kind: recovery_kind.as_str(),
            retry_delay: retry_delay.as_secs_f64(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::{EventSchema, RESILIENCE_EVENT_COUNTER, event_schema, telemetry};

    #[test]
    fn retry_event_schema() {
        assert_eq!(
            event_schema(&RetryEvent::new(
                &telemetry(),
                Attempt::new(0, false),
                Duration::ZERO,
                RecoveryKind::Retry
            )),
            EventSchema {
                instrument: Some(RESILIENCE_EVENT_COUNTER),
                log_keys: vec![
                    "resilience.pipeline.name",
                    "resilience.strategy.name",
                    "resilience.attempt.index",
                    "resilience.attempt.is_last",
                    "resilience.attempt.recovery.kind",
                    "resilience.retry.delay",
                ],
                metric_keys: vec![
                    "resilience.pipeline.name",
                    "resilience.strategy.name",
                    "resilience.event.name",
                    "resilience.attempt.index",
                    "resilience.attempt.is_last",
                    "resilience.attempt.recovery.kind",
                ],
            }
        );
    }
}
