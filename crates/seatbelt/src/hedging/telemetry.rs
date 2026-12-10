// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use std::time::Duration;

use observed::{Text, emit, event};

use crate::utils::TelemetryHelper;
use crate::{Attempt, RecoveryKind};

#[event("seatbelt.hedging")]
#[info("attempt failed or was abandoned")]
#[counter(
    name = "resilience.event",
    desc = "Emitted upon the occurrence of a resilience event.",
    unit = "u64"
)]
struct HedgingEvent<'a> {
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
    #[dimension(log = "resilience.hedging.delay")]
    #[unredacted]
    hedging_delay: f64,
}

impl<'a> HedgingEvent<'a> {
    fn new(telemetry: &'a TelemetryHelper, attempt: Attempt, hedging_delay: Duration, recovery_kind: Option<RecoveryKind>) -> Self {
        Self {
            pipeline: &telemetry.pipeline_name,
            strategy: &telemetry.strategy_name,
            event: "hedging",
            attempt_index: attempt.index(),
            attempt_is_last: attempt.is_last(),
            recovery_kind: recovery_kind.map_or("abandoned", RecoveryKind::as_str),
            hedging_delay: hedging_delay.as_secs_f64(),
        }
    }
}

/// Emits hedging telemetry when it is dropped.
///
/// - A dropped future reports the recovery kind `"abandoned"`.
/// - Recoverable output reports its [`RecoveryKind`].
/// - Accepted output disarms the guard and does not report telemetry.
pub(super) struct TelemetryGuard<'a> {
    pub(super) attempt: Attempt,
    pub(super) hedging_delay: Duration,
    /// `None` means that the future was abandoned.
    recovery_kind: Option<RecoveryKind>,
    pub(super) armed: bool,
    pub(super) telemetry: &'a TelemetryHelper,
}

impl<'a> TelemetryGuard<'a> {
    /// Creates an armed guard that defaults to `"abandoned"` if dropped without
    /// calling [`set_recovery_kind`][Self::set_recovery_kind].
    pub(super) fn new(attempt: Attempt, hedging_delay: Duration, telemetry: &'a TelemetryHelper) -> Self {
        Self {
            attempt,
            hedging_delay,
            recovery_kind: None,
            armed: true,
            telemetry,
        }
    }

    /// Sets the recovery kind for a recoverable result.
    pub(super) fn set_recovery_kind(&mut self, kind: RecoveryKind) {
        self.recovery_kind = Some(kind);
    }

    /// Disarms the guard so that drop does not emit telemetry.
    ///
    /// Use this method for accepted output.
    pub(super) fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for TelemetryGuard<'_> {
    fn drop(&mut self) {
        // Emit nothing while the thread panics, because a panic in a processor now aborts the process.
        if !self.armed || std::thread::panicking() {
            return;
        }
        emit!(
            self.telemetry.sink,
            HedgingEvent::new(self.telemetry, self.attempt, self.hedging_delay, self.recovery_kind)
        );
    }
}

#[cfg(test)]
mod tests {
    use observed::Severity;
    use observed_testing::{ExpectedEvent, MockProcessor, TEST_ID, test_emitter};
    use tick::Clock;

    use super::*;
    use crate::testing::{EventSchema, RESILIENCE_EVENT_COUNTER, event_schema, expected_event, telemetry};

    fn create_telemetry() -> (TelemetryHelper, MockProcessor) {
        let (sink, processor) = test_emitter(TEST_ID);
        let context = crate::ResilienceContext::<String, String>::new(Clock::new_frozen())
            .name("test_pipeline")
            .sink(sink);
        (context.create_telemetry("test_hedging".into()), processor)
    }

    #[test]
    fn hedging_event_schema() {
        assert_eq!(
            event_schema(&HedgingEvent::new(
                &telemetry(),
                Attempt::new(0, false),
                Duration::ZERO,
                Some(RecoveryKind::Retry)
            )),
            EventSchema {
                instrument: Some(RESILIENCE_EVENT_COUNTER),
                log_keys: vec![
                    "resilience.pipeline.name",
                    "resilience.strategy.name",
                    "resilience.attempt.index",
                    "resilience.attempt.is_last",
                    "resilience.attempt.recovery.kind",
                    "resilience.hedging.delay",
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

    #[test]
    fn guard_emits_on_drop_when_armed() {
        let (telemetry, processor) = create_telemetry();
        drop(TelemetryGuard::new(Attempt::new(1, true), Duration::from_millis(200), &telemetry));

        assert_eq!(
            processor.events(),
            [expected_event(
                "seatbelt.hedging",
                Severity::Info,
                "attempt failed or was abandoned",
                "test_pipeline",
                "test_hedging",
                "hedging"
            )
            .dimension("resilience.attempt.index", 1_u32)
            .dimension("resilience.attempt.is_last", true)
            .dimension("resilience.attempt.recovery.kind", "abandoned")
            .dimension("resilience.hedging.delay", 0.2_f64)]
        );
    }

    #[test]
    fn guard_emits_recovery_kind_when_set() {
        let (telemetry, processor) = create_telemetry();
        let mut guard = TelemetryGuard::new(Attempt::new(0, false), Duration::ZERO, &telemetry);
        guard.set_recovery_kind(RecoveryKind::Retry);
        drop(guard);

        assert_eq!(
            processor.events(),
            [expected_event(
                "seatbelt.hedging",
                Severity::Info,
                "attempt failed or was abandoned",
                "test_pipeline",
                "test_hedging",
                "hedging"
            )
            .dimension("resilience.attempt.index", 0_u32)
            .dimension("resilience.attempt.is_last", false)
            .dimension("resilience.attempt.recovery.kind", "retry")
            .dimension("resilience.hedging.delay", 0.0_f64)]
        );
    }

    #[test]
    fn guard_does_not_emit_when_disarmed() {
        let (telemetry, processor) = create_telemetry();
        let mut guard = TelemetryGuard::new(Attempt::new(0, false), Duration::ZERO, &telemetry);
        guard.disarm();
        drop(guard);

        assert_eq!(processor.events(), Vec::<ExpectedEvent>::new());
    }

    #[test]
    fn guard_does_not_emit_while_the_thread_panics() {
        let (telemetry, processor) = create_telemetry();
        let guard = TelemetryGuard::new(Attempt::new(0, false), Duration::ZERO, &telemetry);

        let panic = std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || {
            let _guard = guard;
            panic!("the hedged attempt panicked");
        }))
        .unwrap_err();

        assert_eq!(
            (*panic.downcast::<&str>().unwrap(), processor.len()),
            ("the hedged attempt panicked", 0)
        );
    }
}
