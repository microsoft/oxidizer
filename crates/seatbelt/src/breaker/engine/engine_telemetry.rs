// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use observed::{Text, emit};
use tick::Clock;

use crate::breaker::telemetry::{CircuitClosedEvent, CircuitOpenedEvent, CircuitProbeEvent, CircuitRejectedEvent};
use crate::breaker::{CircuitEngine, EnterCircuitResult, ExecutionMode, ExecutionResult, ExitCircuitResult};
use crate::utils::TelemetryHelper;

/// Adds telemetry to a circuit engine.
#[derive(Debug)]
pub(crate) struct EngineTelemetry<T> {
    inner: T,
    pub(super) telemetry: TelemetryHelper,
    pub(super) breaker_id: Text,
    pub(super) clock: Clock,
}

impl<T> EngineTelemetry<T> {
    pub(crate) fn new(inner: T, telemetry: TelemetryHelper, breaker_id: Text, clock: Clock) -> Self {
        Self {
            inner,
            telemetry,
            breaker_id,
            clock,
        }
    }
}

impl<T: CircuitEngine> CircuitEngine for EngineTelemetry<T> {
    fn enter(&self) -> EnterCircuitResult {
        let enter_result = self.inner.enter();

        if matches!(enter_result, EnterCircuitResult::Rejected) {
            emit!(self.telemetry.sink, CircuitRejectedEvent::new(&self.telemetry, &self.breaker_id));
        }

        enter_result
    }

    fn exit(&self, result: ExecutionResult, mode: ExecutionMode) -> ExitCircuitResult {
        // Record the result before any event, so that a processor panic cannot lose it.
        let exit_result = self.inner.exit(result, mode);

        if mode == ExecutionMode::Probe {
            emit!(
                self.telemetry.sink,
                CircuitProbeEvent::new(&self.telemetry, &self.breaker_id, result)
            );
        }

        self.report_state_change(&exit_result);

        exit_result
    }
}

impl<T: CircuitEngine> EngineTelemetry<T> {
    /// Emits telemetry events for circuit state changes produced by `exit`.
    fn report_state_change(&self, exit_result: &ExitCircuitResult) {
        match exit_result {
            ExitCircuitResult::Opened(health) => emit!(
                self.telemetry.sink,
                CircuitOpenedEvent::new(&self.telemetry, &self.breaker_id, health.counts)
            ),
            ExitCircuitResult::Closed(stats) => emit!(
                self.telemetry.sink,
                CircuitClosedEvent::new(
                    &self.telemetry,
                    &self.breaker_id,
                    stats,
                    stats.opened_duration(self.clock.instant())
                )
            ),
            ExitCircuitResult::Reopened | ExitCircuitResult::Unchanged => {
                // We do not report a telemetry event for reopening the circuit
                // as it is redundant because it is always preceded by an "opened"
                // event, or when there is no state change.
            }
        }
    }
}

#[cfg_attr(coverage_nightly, coverage(off))]
#[cfg(test)]
mod tests {
    use std::panic::{AssertUnwindSafe, catch_unwind};
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Duration;

    use observed::Severity;
    use observed_testing::{MockProcessor, TEST_ID, test_emitter};
    use tick::ClockControl;

    use super::*;
    use crate::breaker::{EngineFake, ExecutionInfo, HealthInfo, HealthStatus, Stats};
    use crate::testing::{expected_event, panicking_sink, telemetry};

    #[test]
    fn enter_rejected_ensure_telemetry() {
        let (processor, telemetry_engine) = create_engine(
            EngineFake::new(EnterCircuitResult::Rejected, ExitCircuitResult::Unchanged),
            Clock::new_frozen(),
        );

        let _ = telemetry_engine.enter();

        assert_eq!(
            processor.events(),
            [expected_event(
                "seatbelt.circuit_breaker.rejected",
                Severity::Warn,
                "test_pipeline",
                "test_strategy",
                "circuit_rejected"
            )
            .dimension("resilience.circuit_breaker.state", "open")
            .dimension("resilience.circuit_breaker.id", "test_id")]
        );
    }

    #[test]
    fn exit_probe_ensure_telemetry() {
        let (processor, telemetry_engine) = create_engine(
            EngineFake::new(
                EnterCircuitResult::Accepted {
                    mode: ExecutionMode::Normal,
                },
                ExitCircuitResult::Unchanged,
            ),
            Clock::new_frozen(),
        );

        let _ = telemetry_engine.exit(ExecutionResult::Success, ExecutionMode::Probe);

        assert_eq!(
            processor.events(),
            [expected_event(
                "seatbelt.circuit_breaker.probe",
                Severity::Info,
                "test_pipeline",
                "test_strategy",
                "circuit_probe"
            )
            .dimension("resilience.circuit_breaker.state", "half_open")
            .dimension("resilience.circuit_breaker.id", "test_id")
            .dimension("resilience.circuit_breaker.probe.result", "success")]
        );
    }

    #[test]
    fn circuit_closed_ensure_telemetry() {
        let control = ClockControl::new();
        let clock = control.to_clock();
        let mut stats = Stats::new(clock.instant());
        stats.probes = ExecutionInfo::new(1, 2, 3);
        stats.probes_lost = 4;
        stats.executions_lost = 5;
        stats.rejected = 7;
        stats.re_opened = 8;
        control.advance(Duration::from_secs(9));
        let (processor, telemetry_engine) = create_engine(
            EngineFake::new(
                EnterCircuitResult::Accepted {
                    mode: ExecutionMode::Normal,
                },
                ExitCircuitResult::Closed(stats),
            ),
            clock,
        );

        let _ = telemetry_engine.exit(ExecutionResult::Success, ExecutionMode::Normal);

        assert_eq!(
            processor.events(),
            [expected_event(
                "seatbelt.circuit_breaker.closed",
                Severity::Info,
                "test_pipeline",
                "test_strategy",
                "circuit_closed"
            )
            .dimension("resilience.circuit_breaker.state", "closed")
            .dimension("resilience.circuit_breaker.id", "test_id")
            .dimension("resilience.circuit_breaker.open.duration", 9_u64)
            .dimension("resilience.circuit_breaker.probes.total", 6_u32)
            .dimension("resilience.circuit_breaker.probes.succeeded", 1_u32)
            .dimension("resilience.circuit_breaker.probes.failed", 2_u32)
            .dimension("resilience.circuit_breaker.probes.abandoned", 3_u32)
            .dimension("resilience.circuit_breaker.probes.lost", 4_usize)
            .dimension("resilience.circuit_breaker.execs.lost", 5_usize)
            .dimension("resilience.circuit_breaker.rejections", 7_usize)
            .dimension("resilience.circuit_breaker.re_opened", 8_usize)]
        );
    }

    #[test]
    fn circuit_opened_ensure_telemetry() {
        let (processor, telemetry_engine) = create_engine(
            EngineFake::new(
                EnterCircuitResult::Accepted {
                    mode: ExecutionMode::Normal,
                },
                ExitCircuitResult::Opened(HealthInfo {
                    counts: ExecutionInfo::new(1, 2, 3),
                    status: HealthStatus::Unhealthy,
                }),
            ),
            Clock::new_frozen(),
        );

        let _ = telemetry_engine.exit(ExecutionResult::Failure, ExecutionMode::Normal);

        assert_eq!(
            processor.events(),
            [expected_event(
                "seatbelt.circuit_breaker.opened",
                Severity::Warn,
                "test_pipeline",
                "test_strategy",
                "circuit_opened"
            )
            .dimension("resilience.circuit_breaker.state", "open")
            .dimension("resilience.circuit_breaker.id", "test_id")
            .dimension("resilience.circuit_breaker.execs.total", 6_u32)
            .dimension("resilience.circuit_breaker.execs.succeeded", 1_u32)
            .dimension("resilience.circuit_breaker.execs.failed", 2_u32)
            .dimension("resilience.circuit_breaker.execs.abandoned", 3_u32)]
        );
    }

    #[test]
    fn exit_records_the_result_before_a_processor_panics() {
        let telemetry_engine = EngineTelemetry::new(
            CountingEngine::default(),
            TelemetryHelper {
                sink: panicking_sink(),
                ..telemetry()
            },
            Text::from("test_id"),
            Clock::new_frozen(),
        );

        let payload = catch_unwind(AssertUnwindSafe(|| {
            telemetry_engine.exit(ExecutionResult::Abandoned, ExecutionMode::Probe)
        }))
        .unwrap_err();

        assert_eq!(
            (payload.downcast_ref::<&str>(), telemetry_engine.inner.exits.load(Ordering::Relaxed)),
            (Some(&"seatbelt.circuit_breaker.probe"), 1)
        );
    }

    /// Counts the calls to `exit`.
    #[derive(Debug, Default)]
    struct CountingEngine {
        exits: AtomicUsize,
    }

    impl CircuitEngine for CountingEngine {
        fn enter(&self) -> EnterCircuitResult {
            EnterCircuitResult::Rejected
        }

        fn exit(&self, _: ExecutionResult, _: ExecutionMode) -> ExitCircuitResult {
            self.exits.fetch_add(1, Ordering::Relaxed);
            ExitCircuitResult::Unchanged
        }
    }

    fn create_engine(engine: EngineFake, clock: Clock) -> (MockProcessor, EngineTelemetry<EngineFake>) {
        let (sink, processor) = test_emitter(TEST_ID);
        let telemetry = TelemetryHelper {
            sink,
            pipeline_name: Text::from("test_pipeline"),
            strategy_name: Text::from("test_strategy"),
        };
        (processor, EngineTelemetry::new(engine, telemetry, Text::from("test_id"), clock))
    }
}
