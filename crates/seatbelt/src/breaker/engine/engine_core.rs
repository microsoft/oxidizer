// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use std::sync::Mutex;
use std::time::{Duration, Instant};

use tick::Clock;

use super::{EngineOptions, EnterCircuitResult, ExitCircuitResult};
use crate::breaker::constants::ERR_POISONED_LOCK;
use crate::breaker::engine::probing::{AllowProbeResult, Probes, ProbingResult};
use crate::breaker::{CircuitEngine, ExecutionInfo, ExecutionMode, ExecutionResult, HealthMetrics, HealthStatus};

/// Engine that manages the state of the circuit breaker.
#[derive(Debug)]
pub(crate) struct EngineCore {
    state: Mutex<State>,
    options: EngineOptions,
    clock: Clock,
}

impl EngineCore {
    pub(crate) fn new(options: EngineOptions, clock: Clock) -> Self {
        Self {
            state: Mutex::new(State::Closed {
                health: options.health_metrics_builder.build(),
            }),
            options,
            clock,
        }
    }
}

impl CircuitEngine for EngineCore {
    fn enter(&self) -> EnterCircuitResult {
        let now = self.clock.instant();

        // NOTE: Remember to execute all expensive operations (like time checks) outside the lock.
        self.state.lock().expect(ERR_POISONED_LOCK).enter(now, &self.options)
    }

    fn exit(&self, result: ExecutionResult, mode: ExecutionMode) -> ExitCircuitResult {
        let now = self.clock.instant();

        // NOTE: Remember to execute all expensive operations (like time checks) outside the lock.
        self.state.lock().expect(ERR_POISONED_LOCK).exit(result, mode, now, &self.options)
    }
}

#[derive(Debug)]
enum State {
    Closed { health: HealthMetrics },
    Open { open_until: Instant, stats: Stats },
    HalfOpen { probes: Probes, stats: Stats },
}

impl State {
    fn enter(&mut self, now: Instant, settings: &EngineOptions) -> EnterCircuitResult {
        self.enter_with(now, settings, Probes::allow_probe)
    }

    fn enter_with(
        &mut self,
        now: Instant,
        settings: &EngineOptions,
        mut allow_probe: impl FnMut(&mut Probes, Instant) -> AllowProbeResult,
    ) -> EnterCircuitResult {
        match self {
            Self::Closed { .. } => EnterCircuitResult::Accepted {
                mode: ExecutionMode::Normal,
            },
            Self::Open { open_until, stats } => {
                if now >= *open_until {
                    let mut probes = Probes::new(&settings.probes);
                    let allow = allow_probe(&mut probes, now);
                    stats.record_allow_result(allow);

                    *self = Self::HalfOpen {
                        probes,
                        stats: stats.clone(),
                    };
                    EnterCircuitResult::from(allow)
                } else {
                    stats.rejected = stats.rejected.saturating_add(1);
                    EnterCircuitResult::Rejected
                }
            }
            Self::HalfOpen { probes, stats: info } => {
                let allow = allow_probe(probes, now);
                info.record_allow_result(allow);
                EnterCircuitResult::from(allow)
            }
        }
    }

    fn exit(&mut self, result: ExecutionResult, mode: ExecutionMode, now: Instant, settings: &EngineOptions) -> ExitCircuitResult {
        match self {
            Self::Closed { health } => {
                // A `Probe` result here is stale: the caller entered while we were `HalfOpen` and
                // the circuit has since closed. Ignoring it keeps the health window measuring only
                // post-recovery normal traffic.
                if mode == ExecutionMode::Probe {
                    return ExitCircuitResult::Unchanged;
                }

                // first, record the result and evaluate the health metrics
                health.record(result, now);
                let health = health.health_info();

                // decide the next state based on health status
                match health.status {
                    // Health is good, remain in a closed state
                    HealthStatus::Healthy => ExitCircuitResult::Unchanged,
                    // Health is poor, transition to Open state
                    HealthStatus::Unhealthy => {
                        *self = Self::Open {
                            open_until: now + settings.break_duration,
                            stats: Stats::new(now),
                        };
                        ExitCircuitResult::Opened(health)
                    }
                }
            }
            Self::Open { stats, .. } => {
                // Record a lost result for statistics purposes. Any execution -- a probe or a normal
                // execution admitted earlier -- can land here if the circuit (re)entered the open
                // state between its enter and exit, so its result can no longer be acted upon. We
                // keep the two counts separate so telemetry can distinguish lost probes (delayed
                // recovery signal) from lost normal executions (general thread interleaving).
                match mode {
                    ExecutionMode::Probe => stats.probes_lost = stats.probes_lost.saturating_add(1),
                    ExecutionMode::Normal => stats.executions_lost = stats.executions_lost.saturating_add(1),
                }

                // In open state, we don't process results. This can happen when multiple threads are involved and
                // the state of circuit breaker changes between enter and exit calls since these are separate
                // method calls that can interleave with other threads. Ignore the result.
                ExitCircuitResult::Unchanged
            }
            Self::HalfOpen { probes, stats } => {
                // A `Normal` result here is stale: the caller entered while we were `Closed` and
                // the circuit has since opened and moved to half-open. Treating it as a probe can
                // let unrelated traffic decide recovery. Under `AbandonedPolicy::as_failures`,
                // a stale cancellation can reopen the circuit. Account for it as a
                // lost execution so it is still surfaced via `circuit_breaker.execs.lost` when
                // the circuit eventually closes.
                if mode == ExecutionMode::Normal {
                    stats.executions_lost = stats.executions_lost.saturating_add(1);
                    return ExitCircuitResult::Unchanged;
                }

                // Record the result of the probe (abandoned probes are tracked separately). How an
                // abandoned probe affects the recovery decision is handled inside the probe itself,
                // honoring the configured `AbandonedPolicy`.
                stats.record_probe_execution_result(result);

                match probes.record(result, now) {
                    ProbingResult::Success => {
                        let stats = stats.clone();
                        let open_duration = stats.opened_duration(now);

                        *self = Self::Closed {
                            health: settings.health_metrics_builder.build(),
                        };

                        ExitCircuitResult::Closed { stats, open_duration }
                    }
                    ProbingResult::Failure => {
                        stats.re_opened = stats.re_opened.saturating_add(1);

                        *self = Self::Open {
                            open_until: now + settings.break_duration,
                            stats: stats.clone(),
                        };

                        ExitCircuitResult::Reopened
                    }
                    ProbingResult::Pending => ExitCircuitResult::Unchanged,
                }
            }
        }
    }
}

#[derive(Debug, Clone)]
pub(crate) struct Stats {
    pub probes: ExecutionInfo,
    /// Probe-mode executions whose results arrived after the circuit had already moved out of
    /// `HalfOpen`. They can no longer influence the recovery decision.
    pub probes_lost: usize,
    /// Normal-mode executions whose results arrived after the circuit had transitioned to a state
    /// that cannot act on them (`Open`, or `HalfOpen` after a re-open).
    pub executions_lost: usize,
    pub opened_at: Instant,
    pub re_opened: usize,
    pub rejected: usize,
}

impl Stats {
    pub(crate) fn new(opened_at: Instant) -> Self {
        Self {
            opened_at,
            probes: ExecutionInfo::default(),
            probes_lost: 0,
            executions_lost: 0,
            rejected: 0,
            re_opened: 0,
        }
    }

    pub(crate) fn opened_duration(&self, now: Instant) -> Duration {
        now.saturating_duration_since(self.opened_at)
    }

    fn record_allow_result(&mut self, allow: AllowProbeResult) {
        if allow != AllowProbeResult::Accepted {
            self.rejected = self.rejected.saturating_add(1);
        }
    }

    fn record_probe_execution_result(&mut self, result: ExecutionResult) {
        // Successes, failures and abandoned probes are all tallied in `probes`; how an abandoned
        // probe affects the recovery decision is governed by the configured `AbandonedPolicy`
        // (see `Probe::record`).
        self.probes.record(result);
    }
}

#[cfg_attr(coverage_nightly, coverage(off))]
#[cfg(test)]
mod tests {
    use std::ops::Deref;

    use tick::ClockControl;

    use super::*;
    use crate::breaker::engine::probing::ProbesOptions;
    use crate::breaker::{AbandonedPolicy, HealthMetricsBuilder};

    #[test]
    fn open_to_half_open_retains_the_rejected_initial_probe_in_its_statistics() {
        use crate::breaker::engine::probing::{HealthProbeOptions, ProbeOptions};

        let now = Clock::new_frozen().instant();
        let mut settings = create_test_settings();
        settings.probes = ProbesOptions::new([ProbeOptions::HealthProbe(HealthProbeOptions::new(
            Duration::from_secs(2),
            0.5,
            0.5,
            AbandonedPolicy::default(),
        ))]);
        let mut state = State::Open {
            open_until: now,
            stats: Stats::new(now),
        };
        let mut decisions = 0;
        assert!(matches!(
            state.enter_with(now, &settings, |_, sampled_at| {
                decisions += 1;
                assert_eq!(sampled_at, now);
                AllowProbeResult::Rejected
            }),
            EnterCircuitResult::Rejected
        ));
        assert_eq!(decisions, 1);
        let State::HalfOpen { stats, .. } = state else {
            panic!("an expired open state must construct its configured probe");
        };
        assert_eq!(stats.rejected, 1);
    }

    #[test]
    fn half_open_rejections_increment_private_statistics_for_every_denied_probe() {
        let control = ClockControl::new();
        let engine = EngineCore::new(create_test_settings(), control.to_clock());
        open_engine(&engine);
        control.advance(Duration::from_secs(5));
        assert!(matches!(
            engine.enter(),
            EnterCircuitResult::Accepted {
                mode: ExecutionMode::Probe
            }
        ));
        for expected in 1..=2 {
            assert!(matches!(engine.enter(), EnterCircuitResult::Rejected));
            let state = engine.state.lock().unwrap();
            let State::HalfOpen { stats, .. } = &*state else {
                panic!("an in-progress probe must leave the engine half-open");
            };
            assert_eq!(stats.rejected, expected);
        }
    }

    fn create_test_settings() -> EngineOptions {
        EngineOptions {
            break_duration: Duration::from_secs(5),
            health_metrics_builder: HealthMetricsBuilder::new(
                Duration::from_secs(30),
                0.1, // 10% failure threshold
                10,  // minimum 10 requests
                AbandonedPolicy::default(),
            ),
            probes: ProbesOptions::quick(Duration::from_secs(2), &AbandonedPolicy::default()),
        }
    }

    fn create_test_engine() -> EngineCore {
        let settings = create_test_settings();
        let clock = Clock::new_frozen();
        EngineCore::new(settings, clock)
    }

    fn open_engine(engine: &EngineCore) {
        const MAX_ATTEMPTS: usize = 1000;

        for _attempt in 0..MAX_ATTEMPTS {
            engine.enter();
            let result = engine.exit(ExecutionResult::Failure, ExecutionMode::Normal);
            if matches!(result, ExitCircuitResult::Opened(_)) {
                return;
            }
        }

        panic!("failed to open the circuit after {MAX_ATTEMPTS} attempts");
    }

    #[test]
    fn new_with_valid_settings_creates_closed_state() {
        let engine = create_test_engine();

        // The state is private. Use enter() to make sure that the engine starts closed.
        let result = engine.enter();
        assert!(matches!(
            result,
            EnterCircuitResult::Accepted {
                mode: ExecutionMode::Normal
            }
        ));
    }

    #[test]
    fn enter_when_closed_accepts_request() {
        let engine = create_test_engine();

        let result = engine.enter();

        assert!(matches!(
            result,
            EnterCircuitResult::Accepted {
                mode: ExecutionMode::Normal
            }
        ));
    }

    #[test]
    fn enter_when_open_before_timeout_rejects_request() {
        let engine = create_test_engine();
        open_engine(&engine);

        // Verify circuit is now open
        let result = engine.enter();
        assert!(matches!(result, EnterCircuitResult::Rejected));
    }

    #[test]
    fn enter_when_open_after_timeout_transitions_to_half_open() {
        let settings = create_test_settings();
        let control = ClockControl::new();
        let clock = control.to_clock();
        let engine = EngineCore::new(settings, clock);

        // Force circuit to open
        open_engine(&engine);

        // Advance time beyond break duration
        control.advance(Duration::from_secs(6));

        let result = engine.enter();
        assert!(matches!(
            result,
            EnterCircuitResult::Accepted {
                mode: ExecutionMode::Probe
            }
        ));
    }

    #[test]
    fn enter_when_half_open_within_break_duration_rejects_request() {
        let settings = create_test_settings();
        let control = ClockControl::new();
        let clock = control.to_clock();
        let engine = EngineCore::new(settings, clock);

        // Force to open then half-open
        open_engine(&engine);
        control.advance(Duration::from_secs(6));
        engine.enter(); // Transitions to half-open

        // Try entering again immediately (within break duration)
        let result = engine.enter();
        assert!(matches!(result, EnterCircuitResult::Rejected));
    }

    #[test]
    fn enter_when_half_open_after_break_duration_resets_half_open_timer() {
        let settings = create_test_settings();
        let control = ClockControl::new();
        let clock = control.to_clock();
        let engine = EngineCore::new(settings, clock);

        // Force to open then half-open
        open_engine(&engine);
        control.advance(Duration::from_secs(6));
        engine.enter(); // Transitions to half-open

        // Advance time beyond break duration while in half-open
        control.advance(Duration::from_secs(6));

        let result = engine.enter();
        assert!(matches!(
            result,
            EnterCircuitResult::Accepted {
                mode: ExecutionMode::Probe
            }
        ));
    }

    #[test]
    fn exit_when_closed_with_success_remains_unchanged() {
        let engine = create_test_engine();
        engine.enter();

        let result = engine.exit(ExecutionResult::Success, ExecutionMode::Normal);

        assert!(matches!(result, ExitCircuitResult::Unchanged));
    }

    #[test]
    fn exit_when_closed_with_enough_failures_opens_circuit() {
        let settings = EngineOptions {
            break_duration: Duration::from_secs(5),
            health_metrics_builder: HealthMetricsBuilder::new(
                Duration::from_secs(30),
                0.1, // 10% failure threshold
                20,  // minimum 20 requests (higher than default 10 for this test)
                AbandonedPolicy::default(),
            ),
            probes: ProbesOptions::quick(Duration::from_secs(2), &AbandonedPolicy::default()),
        };
        let clock = Clock::new_frozen();
        let engine = EngineCore::new(settings, clock);

        // Record 19 successes and 3 failures = 22 total requests with ~13.6% failure rate
        for _ in 0..19 {
            engine.enter();
            engine.exit(ExecutionResult::Success, ExecutionMode::Normal);
        }
        for _ in 0..2 {
            engine.enter();
            engine.exit(ExecutionResult::Failure, ExecutionMode::Normal);
        }

        // One more failure to trigger opening: 3 failures out of 22 total = ~13.6% > 10%
        engine.enter();
        let result = engine.exit(ExecutionResult::Failure, ExecutionMode::Normal);

        assert!(matches!(result, ExitCircuitResult::Opened(_)));
    }

    #[test]
    fn exit_when_closed_with_insufficient_failures_remains_unchanged() {
        let engine = create_test_engine();

        // Record some failures but not enough to reach a threshold (need at least 10 requests)
        for _ in 0..5 {
            engine.enter();
            engine.exit(ExecutionResult::Failure, ExecutionMode::Normal);
        }

        engine.enter();
        let result = engine.exit(ExecutionResult::Failure, ExecutionMode::Normal);

        assert!(matches!(result, ExitCircuitResult::Unchanged));
    }

    #[test]
    fn exit_when_open_ignores_result() {
        let engine = create_test_engine();
        open_engine(&engine);

        // Try to record success in open state
        let result = engine.exit(ExecutionResult::Success, ExecutionMode::Normal);
        assert!(matches!(result, ExitCircuitResult::Unchanged));

        if let State::Open { stats, .. } = engine.state.lock().unwrap().deref() {
            assert_eq!(stats.executions_lost, 1);
            assert_eq!(stats.probes_lost, 0);
        } else {
            panic!("expected engine to be in Open state");
        }
    }

    #[test]
    fn exit_when_half_open_with_success_closes_circuit() {
        let settings = create_test_settings();
        let control = ClockControl::new();
        let clock = control.to_clock();
        let engine = EngineCore::new(settings, clock);

        // Force to open then half-open
        open_engine(&engine);
        control.advance(Duration::from_secs(6));
        engine.enter(); // Transitions to half-open

        let result = engine.exit(ExecutionResult::Success, ExecutionMode::Probe);

        assert!(matches!(result, ExitCircuitResult::Closed { stats, .. } if stats.probes.succeeded == 1));
    }

    #[test]
    fn exit_when_half_open_with_failure_reopens_circuit() {
        let settings = create_test_settings();
        let control = ClockControl::new();
        let clock = control.to_clock();
        let engine = EngineCore::new(settings, clock);

        // Force to open then half-open
        open_engine(&engine);
        control.advance(Duration::from_secs(6));
        engine.enter(); // Transitions to half-open

        let result = engine.exit(ExecutionResult::Failure, ExecutionMode::Probe);

        assert!(matches!(result, ExitCircuitResult::Reopened));
    }

    #[test]
    fn exit_when_half_open_with_abandoned_keeps_circuit_half_open() {
        let settings = create_test_settings();
        let control = ClockControl::new();
        let clock = control.to_clock();
        let engine = EngineCore::new(settings, clock);

        // Force to open then half-open
        open_engine(&engine);
        control.advance(Duration::from_secs(6));
        engine.enter(); // Transitions to half-open

        // Under the default `rate_threshold(1.0)` policy an abandoned probe is inconclusive: it
        // cannot confirm recovery, but it must not re-open the circuit either, otherwise a high
        // rate of abandoned executions (e.g. immediate hedging cancelling the in-flight probe)
        // can keep the circuit open and block recovery.
        let result = engine.exit(ExecutionResult::Abandoned, ExecutionMode::Probe);

        assert!(matches!(result, ExitCircuitResult::Unchanged));

        if let State::HalfOpen { stats, .. } = engine.state.lock().unwrap().deref() {
            assert_eq!(stats.probes.abandoned, 1);
            assert_eq!(stats.probes.failed, 0);
            assert_eq!(stats.probes.succeeded, 0);
        } else {
            panic!("expected engine to remain in HalfOpen state");
        }
    }

    #[test]
    fn exit_when_half_open_with_abandoned_reopens_under_as_failures_policy() {
        let settings = EngineOptions {
            break_duration: Duration::from_secs(5),
            health_metrics_builder: HealthMetricsBuilder::new(Duration::from_secs(30), 0.1, 10, AbandonedPolicy::default()),
            probes: ProbesOptions::quick(Duration::from_secs(2), &AbandonedPolicy::as_failures()),
        };
        let control = ClockControl::new();
        let clock = control.to_clock();
        let engine = EngineCore::new(settings, clock);

        // Force to open then half-open
        open_engine(&engine);
        control.advance(Duration::from_secs(6));
        engine.enter(); // Transitions to half-open

        // With the `as_failures` policy an abandoned probe is treated as a definitive failure and
        // re-opens the circuit.
        let result = engine.exit(ExecutionResult::Abandoned, ExecutionMode::Probe);

        assert!(matches!(result, ExitCircuitResult::Reopened));
        assert!(matches!(engine.state.lock().unwrap().deref(), State::Open { .. }));
    }

    #[test]
    fn exit_when_half_open_abandoned_then_success_closes_circuit() {
        let settings = create_test_settings();
        let control = ClockControl::new();
        let clock = control.to_clock();
        let engine = EngineCore::new(settings, clock);

        // Force to open then half-open
        open_engine(&engine);
        control.advance(Duration::from_secs(6));
        engine.enter(); // Transitions to half-open

        // An abandoned probe leaves the circuit half-open and a fresh probe can still recover it.
        assert!(matches!(
            engine.exit(ExecutionResult::Abandoned, ExecutionMode::Probe),
            ExitCircuitResult::Unchanged
        ));

        // After the probe cool-down a new probe is allowed and a success closes the circuit.
        control.advance(Duration::from_secs(3));
        engine.enter();
        assert!(matches!(
            engine.exit(ExecutionResult::Success, ExecutionMode::Probe),
            ExitCircuitResult::Closed { .. }
        ));

        assert!(matches!(engine.state.lock().unwrap().deref(), State::Closed { .. }));
    }

    #[test]
    fn exit_when_closed_with_abandoned_opens_only_without_successes() {
        let settings = EngineOptions {
            break_duration: Duration::from_secs(5),
            health_metrics_builder: HealthMetricsBuilder::new(Duration::from_secs(30), 0.1, 3, AbandonedPolicy::default()),
            probes: ProbesOptions::quick(Duration::from_secs(2), &AbandonedPolicy::default()),
        };
        let clock = Clock::new_frozen();
        let engine = EngineCore::new(settings, clock);

        // The first two abandoned executions are below the minimum throughput.
        engine.enter();
        assert!(matches!(
            engine.exit(ExecutionResult::Abandoned, ExecutionMode::Normal),
            ExitCircuitResult::Unchanged
        ));
        engine.enter();
        assert!(matches!(
            engine.exit(ExecutionResult::Abandoned, ExecutionMode::Normal),
            ExitCircuitResult::Unchanged
        ));

        // The third abandoned execution (still no successes) opens the circuit.
        engine.enter();
        assert!(matches!(
            engine.exit(ExecutionResult::Abandoned, ExecutionMode::Normal),
            ExitCircuitResult::Opened(_)
        ));
    }

    #[test]
    fn exit_when_closed_with_abandoned_ignored_when_successes_present() {
        let settings = EngineOptions {
            break_duration: Duration::from_secs(5),
            health_metrics_builder: HealthMetricsBuilder::new(Duration::from_secs(30), 0.1, 3, AbandonedPolicy::default()),
            probes: ProbesOptions::quick(Duration::from_secs(2), &AbandonedPolicy::default()),
        };
        let clock = Clock::new_frozen();
        let engine = EngineCore::new(settings, clock);

        // A single success means abandoned executions are ignored from then on.
        engine.enter();
        engine.exit(ExecutionResult::Success, ExecutionMode::Normal);

        for _ in 0..10 {
            engine.enter();
            assert!(matches!(
                engine.exit(ExecutionResult::Abandoned, ExecutionMode::Normal),
                ExitCircuitResult::Unchanged
            ));
        }
    }

    #[test]
    fn circuit_breaker_full_cycle() {
        let settings = create_test_settings();
        let control = ClockControl::new();
        let clock = control.to_clock();
        let engine = EngineCore::new(settings, clock);

        // Start in closed state
        let result = engine.enter();
        assert!(matches!(
            result,
            EnterCircuitResult::Accepted {
                mode: ExecutionMode::Normal
            }
        ));

        // Force to open state
        open_engine(&engine);

        // Verify open state rejects requests
        let result = engine.enter();
        assert!(matches!(result, EnterCircuitResult::Rejected));

        // Advance time to allow transition to half-open
        control.advance(Duration::from_secs(6));
        let result = engine.enter();
        assert!(matches!(
            result,
            EnterCircuitResult::Accepted {
                mode: ExecutionMode::Probe
            }
        ));

        // Successful probe closes the circuit
        let result = engine.exit(ExecutionResult::Success, ExecutionMode::Probe);

        if let ExitCircuitResult::Closed { stats, .. } = &result {
            assert_eq!(stats.probes.succeeded, 1);
            assert_eq!(stats.rejected, 1);
            assert_eq!(stats.probes.failed, 0);
            assert_eq!(stats.probes_lost, 0);
            assert_eq!(stats.re_opened, 0);
        } else {
            panic!("expected circuit to close after successful probe");
        }

        // Verify back to normal operation
        let result = engine.enter();
        assert!(matches!(
            result,
            EnterCircuitResult::Accepted {
                mode: ExecutionMode::Normal
            }
        ));
    }

    #[test]
    fn circuit_breaker_half_open_failure_cycle() {
        let settings = create_test_settings();
        let control = ClockControl::new();
        let clock = control.to_clock();
        let engine = EngineCore::new(settings, clock);

        // Force to open state
        open_engine(&engine);

        // Transition to half-open
        control.advance(Duration::from_secs(6));
        engine.enter();

        // Failed probe reopens circuit
        let result = engine.exit(ExecutionResult::Failure, ExecutionMode::Probe);
        assert!(matches!(result, ExitCircuitResult::Reopened));

        // Verify circuit is open again
        let result = engine.enter();
        assert!(matches!(result, EnterCircuitResult::Rejected));

        // Transition to half-open
        control.advance(Duration::from_secs(6));
        engine.enter();

        let result = engine.exit(ExecutionResult::Success, ExecutionMode::Probe);

        if let ExitCircuitResult::Closed { stats, .. } = &result {
            assert_eq!(stats.probes.succeeded, 1);
            assert_eq!(stats.rejected, 1);
            assert_eq!(stats.probes.failed, 1);
            assert_eq!(stats.probes_lost, 0);
            assert_eq!(stats.re_opened, 1);
        } else {
            panic!("expected circuit to close after successful probe");
        }
    }

    #[test]
    fn concurrent_enter_exit_operations() {
        let engine = create_test_engine();

        // Simulate operations where enter and exit are called separately
        // (though each method call is atomic due to the internal mutex)
        engine.enter();
        let result1 = engine.exit(ExecutionResult::Success, ExecutionMode::Normal);

        engine.enter();
        let result2 = engine.exit(ExecutionResult::Failure, ExecutionMode::Normal);

        // Both operations complete without a panic.
        assert!(matches!(result1, ExitCircuitResult::Unchanged));
        assert!(matches!(result2, ExitCircuitResult::Unchanged));
    }

    #[test]
    fn engine_with_custom_break_duration() {
        let settings = EngineOptions {
            break_duration: Duration::from_millis(100),
            health_metrics_builder: HealthMetricsBuilder::new(Duration::from_secs(30), 0.1, 50, AbandonedPolicy::default()),
            probes: ProbesOptions::quick(Duration::from_secs(2), &AbandonedPolicy::default()),
        };
        let control = ClockControl::new();
        let clock = control.to_clock();
        let engine = EngineCore::new(settings, clock);

        // Force to open state
        open_engine(&engine);

        // Verify still rejected just before timeout
        control.advance(Duration::from_millis(99));
        let result = engine.enter();
        assert!(matches!(result, EnterCircuitResult::Rejected));

        // Verify accepted just after timeout
        control.advance(Duration::from_millis(2));
        let result = engine.enter();
        assert!(matches!(
            result,
            EnterCircuitResult::Accepted {
                mode: ExecutionMode::Probe
            }
        ));
    }

    #[test]
    fn engine_with_custom_failure_threshold() {
        let settings = EngineOptions {
            break_duration: Duration::from_secs(5),
            health_metrics_builder: HealthMetricsBuilder::new(
                Duration::from_secs(30),
                0.5, // 50% failure threshold
                10,  // minimum 10 requests
                AbandonedPolicy::default(),
            ),
            probes: ProbesOptions::quick(Duration::from_secs(2), &AbandonedPolicy::default()),
        };
        let control = ClockControl::new();
        let clock = control.to_clock();
        let engine = EngineCore::new(settings, clock);

        // Record 6 failures and 4 successes (60% failure rate, 10 total requests)
        for _ in 0..6 {
            engine.enter();
            engine.exit(ExecutionResult::Failure, ExecutionMode::Normal);
        }
        for _ in 0..3 {
            engine.enter();
            engine.exit(ExecutionResult::Success, ExecutionMode::Normal);
        }

        // Add one more failure to make it 7 failures out of 10 (70% > 50% threshold)
        engine.enter();
        let result = engine.exit(ExecutionResult::Failure, ExecutionMode::Normal);

        assert!(matches!(result, ExitCircuitResult::Opened(_)));
    }

    #[test]
    fn stats_record_probe_execution_result_increments_correctly() {
        let mut stats = Stats::new(Instant::now());

        stats.record_probe_execution_result(ExecutionResult::Success);
        assert_eq!(stats.probes.succeeded, 1);
        assert_eq!(stats.probes.failed, 0);

        stats.record_probe_execution_result(ExecutionResult::Failure);
        assert_eq!(stats.probes.succeeded, 1);
        assert_eq!(stats.probes.failed, 1);
    }

    #[test]
    fn stats_record_allow_result_increments_correctly() {
        let mut stats = Stats::new(Instant::now());

        stats.record_allow_result(AllowProbeResult::Accepted);
        assert_eq!(stats.rejected, 0);

        stats.record_allow_result(AllowProbeResult::Rejected);
        assert_eq!(stats.rejected, 1);
    }

    #[test]
    fn stats_opened_for_calculates_duration_correctly() {
        let opened_at = Instant::now();
        let stats = Stats::new(opened_at);

        // Simulate some time passing
        let later = opened_at + Duration::from_secs(10);

        assert_eq!(stats.opened_duration(later), Duration::from_secs(10));
    }

    #[test]
    fn exit_when_half_open_with_pending_probe_returns_unchanged() {
        use crate::breaker::engine::probing::{HealthProbeOptions, ProbeOptions};

        let settings = EngineOptions {
            break_duration: Duration::from_secs(5),
            health_metrics_builder: HealthMetricsBuilder::new(Duration::from_secs(30), 0.1, 10, AbandonedPolicy::default()),
            // Use a HealthProbe with long sampling duration so it returns Pending
            probes: ProbesOptions::new([ProbeOptions::HealthProbe(HealthProbeOptions::new(
                Duration::from_mins(1),
                0.2,
                1.0,
                AbandonedPolicy::default(),
            ))]),
        };
        let control = ClockControl::new();
        let clock = control.to_clock();
        let engine = EngineCore::new(settings, clock);

        // Force to open state
        open_engine(&engine);

        // Advance time to transition to half-open
        control.advance(Duration::from_secs(6));
        engine.enter();

        // Record success. HealthProbe is still sampling, so this returns Unchanged.
        let result = engine.exit(ExecutionResult::Success, ExecutionMode::Probe);
        assert!(matches!(result, ExitCircuitResult::Unchanged));
    }

    #[test]
    fn exit_when_open_with_probe_mode_increments_probes_lost() {
        // A probe admitted while half-open whose result lands after a re-open is counted as a
        // lost probe, not a lost normal execution.
        let engine = create_test_engine();
        open_engine(&engine);

        let result = engine.exit(ExecutionResult::Success, ExecutionMode::Probe);
        assert!(matches!(result, ExitCircuitResult::Unchanged));

        if let State::Open { stats, .. } = engine.state.lock().unwrap().deref() {
            assert_eq!(stats.probes_lost, 1);
            assert_eq!(stats.executions_lost, 0);
        } else {
            panic!("expected engine to be in Open state");
        }
    }

    #[test]
    fn exit_when_half_open_ignores_stale_normal_result() {
        // Simulates the closed -> open -> half-open transition happening between `enter` (which
        // returned `Normal`) and `exit` on a separate thread. The stale `Normal` result must not
        // be treated as a probe.
        let settings = create_test_settings();
        let control = ClockControl::new();
        let clock = control.to_clock();
        let engine = EngineCore::new(settings, clock);

        // Drive the circuit into half-open state.
        open_engine(&engine);
        control.advance(Duration::from_secs(6));
        engine.enter(); // Transitions to half-open.

        // A stale `Normal` failure must not re-open the circuit.
        let result = engine.exit(ExecutionResult::Failure, ExecutionMode::Normal);
        assert!(matches!(result, ExitCircuitResult::Unchanged));

        // Probe statistics must remain untouched so recovery is still possible, but the stale
        // execution must be counted as a lost execution so it surfaces in telemetry on the next
        // `Closed`.
        if let State::HalfOpen { stats, .. } = engine.state.lock().unwrap().deref() {
            assert_eq!(stats.probes.failed, 0);
            assert_eq!(stats.probes.succeeded, 0);
            assert_eq!(stats.probes.abandoned, 0);
            assert_eq!(stats.executions_lost, 1);
            assert_eq!(stats.probes_lost, 0);
        } else {
            panic!("expected engine to remain in HalfOpen state");
        }

        // A subsequent legitimate probe success still closes the circuit and carries the lost
        // count through to the reported stats.
        let result = engine.exit(ExecutionResult::Success, ExecutionMode::Probe);
        if let ExitCircuitResult::Closed { stats, .. } = result {
            assert_eq!(stats.executions_lost, 1);
            assert_eq!(stats.probes_lost, 0);
            assert_eq!(stats.probes.succeeded, 1);
        } else {
            panic!("expected circuit to close after legitimate probe success");
        }
    }

    #[test]
    fn exit_when_half_open_ignores_stale_normal_abandoned_under_as_failures() {
        // Regression: with `AbandonedPolicy::as_failures`, a stale `Normal` cancellation arriving
        // during half-open must not be processed as a failed probe and re-open the circuit.
        let settings = EngineOptions {
            break_duration: Duration::from_secs(5),
            health_metrics_builder: HealthMetricsBuilder::new(Duration::from_secs(30), 0.1, 10, AbandonedPolicy::default()),
            probes: ProbesOptions::quick(Duration::from_secs(2), &AbandonedPolicy::as_failures()),
        };
        let control = ClockControl::new();
        let clock = control.to_clock();
        let engine = EngineCore::new(settings, clock);

        open_engine(&engine);
        control.advance(Duration::from_secs(6));
        engine.enter(); // Transitions to half-open.

        let result = engine.exit(ExecutionResult::Abandoned, ExecutionMode::Normal);
        assert!(matches!(result, ExitCircuitResult::Unchanged));
        if let State::HalfOpen { stats, .. } = engine.state.lock().unwrap().deref() {
            assert_eq!(stats.executions_lost, 1);
            assert_eq!(stats.probes_lost, 0);
            assert_eq!(stats.probes.abandoned, 0);
        } else {
            panic!("expected engine to remain in HalfOpen state");
        }
    }

    #[test]
    fn exit_when_closed_ignores_stale_probe_result() {
        // Simulates the half-open -> closed transition happening between `enter` (which returned
        // `Probe`) and `exit` on a separate thread. The stale `Probe` result must not feed into
        // the post-recovery health metrics.
        let settings = EngineOptions {
            break_duration: Duration::from_secs(5),
            health_metrics_builder: HealthMetricsBuilder::new(
                Duration::from_secs(30),
                0.1, // 10% failure threshold
                3,   // small minimum so a single failure could matter
                AbandonedPolicy::default(),
            ),
            probes: ProbesOptions::quick(Duration::from_secs(2), &AbandonedPolicy::default()),
        };
        let clock = Clock::new_frozen();
        let engine = EngineCore::new(settings, clock);

        // The engine starts closed; a stale `Probe` failure arriving here must be ignored.
        engine.enter();
        let result = engine.exit(ExecutionResult::Failure, ExecutionMode::Probe);
        assert!(matches!(result, ExitCircuitResult::Unchanged));

        // The health window must not have recorded the stale probe, so a few more failures still
        // sit below the minimum throughput and the circuit stays closed.
        for _ in 0..2 {
            engine.enter();
            let result = engine.exit(ExecutionResult::Failure, ExecutionMode::Normal);
            assert!(matches!(result, ExitCircuitResult::Unchanged));
        }
        assert!(matches!(engine.state.lock().unwrap().deref(), State::Closed { .. }));
    }
}
