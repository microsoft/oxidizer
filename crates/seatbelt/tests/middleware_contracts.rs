// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Frozen-clock middleware contracts, shared by layered and tower services.

#![cfg(all(
    feature = "retry",
    feature = "timeout",
    feature = "hedging",
    feature = "chaos-latency",
    feature = "tower-service"
))]

use std::future::{pending, poll_fn};
use std::pin::pin;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll, Waker};
use std::time::Duration;

use futures::executor::block_on;
use layered::{Execute, Service, Stack};
use observed::Severity;
use observed_testing::{ExpectedEvent, TEST_ID, test_emitter};
use rstest::rstest;
use seatbelt::chaos::latency::Latency;
use seatbelt::hedging::{Hedging, HedgingConfig};
use seatbelt::retry::{Backoff, Retry};
use seatbelt::timeout::Timeout;
use seatbelt::{RecoveryInfo, ResilienceContext};
use tick::ClockControl;
use tower_service::Service as TowerService;

#[global_allocator]
#[cfg(not(miri))]
static ALLOCATOR: alloc_tracker::Allocator<std::alloc::System> = alloc_tracker::Allocator::system();

#[cfg(feature = "breaker")]
#[rstest]
#[case::layered(false)]
#[case::tower(true)]
fn breaker_counts_only_live_abandonment_and_bypasses_disabled_inputs(#[case] tower: bool) {
    use seatbelt::breaker::{AbandonedPolicy, Breaker};

    let clock = ClockControl::new().to_clock();
    let context = ResilienceContext::new(&clock);
    let opened = Arc::new(AtomicUsize::new(0));
    let captured = Arc::clone(&opened);
    let recovered = Arc::new(AtomicUsize::new(0));
    let recovery = Arc::clone(&recovered);
    let stack = (
        Breaker::layer("abandon", &context)
            .enable_if(|input: &u32| *input != 0)
            .recovery_with(move |_: &Result<u32, String>, _| {
                recovery.fetch_add(1, Ordering::Relaxed);
                RecoveryInfo::never()
            })
            .rejected_input(|_, _| Err("rejected".to_owned()))
            .abandoned_policy(AbandonedPolicy::as_failures())
            .min_throughput(1)
            .failure_threshold(0.1)
            .on_opened(move |output: Option<&Result<u32, String>>, _| {
                assert!(output.is_none());
                captured.fetch_add(1, Ordering::Relaxed);
            }),
        Execute::new(|input| async move {
            if input == 2 {
                pending::<()>().await;
            }
            Ok::<_, String>(input)
        }),
    );
    let mut service = stack.into_service();
    assert_eq!(block_on(execute(&mut service, 0, tower)), Ok(0));
    assert_eq!(recovered.load(Ordering::Relaxed), 0);
    assert_eq!(block_on(execute(&mut service, 1, tower)), Ok(1));
    assert_eq!(opened.load(Ordering::Relaxed), 0);
    assert_eq!(recovered.load(Ordering::Relaxed), 1);
    {
        let mut future = pin!(execute(&mut service, 2, tower));
        assert_eq!(future.as_mut().poll(&mut Context::from_waker(Waker::noop())), Poll::Pending);
    }
    assert_eq!(opened.load(Ordering::Relaxed), 1);
    assert_eq!(block_on(execute(&mut service, 3, tower)), Err("rejected".to_owned()));
    assert_eq!(recovered.load(Ordering::Relaxed), 1);
}

#[cfg(feature = "breaker")]
#[rstest]
#[case::layered(false)]
#[case::tower(true)]
fn breaker_unwinding_inner_does_not_record_abandonment_or_open_circuit(#[case] tower: bool) {
    use seatbelt::breaker::{AbandonedPolicy, Breaker};

    let clock = ClockControl::new().to_clock();
    let context = ResilienceContext::new(&clock);
    let opened = Arc::new(AtomicUsize::new(0));
    let captured = Arc::clone(&opened);
    let stack = (
        Breaker::layer("unwind", &context)
            .recovery_with(|_: &Result<u32, String>, _| RecoveryInfo::never())
            .rejected_input(|_, _| Err("rejected".to_owned()))
            .abandoned_policy(AbandonedPolicy::as_failures())
            .min_throughput(1)
            .on_opened(move |_, _| {
                captured.fetch_add(1, Ordering::Relaxed);
            }),
        Execute::new(|input| async move {
            assert_ne!(input, 1, "controlled inner failure");
            Ok::<_, String>(input)
        }),
    );
    let mut service = stack.into_service();
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| block_on(execute(&mut service, 1, tower)))).unwrap_err();
    assert_eq!(opened.load(Ordering::Relaxed), 0);
    assert_eq!(block_on(execute(&mut service, 0, tower)), Ok(0));
}

#[cfg(all(feature = "serde", feature = "breaker"))]
#[test]
fn abandoned_policy_wrong_threshold_type_is_a_deserialization_error() {
    serde_json::from_str::<seatbelt::breaker::AbandonedPolicy>(r#"{"rate_threshold":"not-a-number"}"#).unwrap_err();
}

#[rstest]
#[case::layered(false)]
#[case::tower(true)]
fn zero_base_exponential_jitter_stays_zero_past_float_overflow(#[case] tower: bool) {
    let control = ClockControl::new().auto_advance_timers(true);
    let clock = control.to_clock();
    let started = clock.instant();
    let context = ResilienceContext::new(&clock);
    let calls = Arc::new(AtomicUsize::new(0));
    let captured = Arc::clone(&calls);
    let stack = (
        Retry::layer("zero_overflow", &context)
            .clone_input()
            .recovery_with(|_: &Result<u32, String>, _| RecoveryInfo::retry())
            .base_delay(Duration::ZERO)
            .backoff(Backoff::Exponential)
            .use_jitter(true)
            .max_retry_attempts(1100),
        Execute::new(move |input| {
            captured.fetch_add(1, Ordering::Relaxed);
            async move { Ok::<_, String>(input) }
        }),
    );
    assert_eq!(block_on(execute(&mut stack.into_service(), 7, tower)), Ok(7));
    assert_eq!(calls.load(Ordering::Relaxed), 1101);
    assert_eq!(clock.instant(), started);
}

async fn execute<S>(service: &mut S, input: u32, tower: bool) -> Result<u32, String>
where
    S: Service<u32, Out = Result<u32, String>> + TowerService<u32, Response = u32, Error = String>,
    S::Future: Send,
{
    if tower {
        poll_fn(|cx| service.poll_ready(cx)).await?;
        service.call(input).await
    } else {
        service.execute(input).await
    }
}

#[rstest]
#[case::layered(false)]
#[case::tower(true)]
fn retry_previous_recovery_and_restore_only_without_clone(#[case] tower: bool) {
    let clock = ClockControl::new().auto_advance_timers(true).to_clock();
    let history = Arc::new(Mutex::new(Vec::new()));
    let captured = Arc::clone(&history);
    let restores = Arc::new(AtomicUsize::new(0));
    let restored = Arc::clone(&restores);
    let context = ResilienceContext::new(&clock);
    let stack = (
        Retry::layer("history", &context)
            .clone_input_with(move |input: &mut u32, args| {
                captured
                    .lock()
                    .unwrap()
                    .push((args.attempt().index(), args.previous_recovery().map(RecoveryInfo::get_delay)));
                Some(*input)
            })
            .restore_input(move |_: &mut Result<u32, String>, _| {
                restored.fetch_add(1, Ordering::Relaxed);
                Some(99)
            })
            .recovery_with(|_: &Result<u32, String>, args| {
                RecoveryInfo::retry().delay(Duration::from_millis(u64::from(args.attempt().index()) + 3))
            })
            .max_retry_attempts(2),
        Execute::new(|input| async move { Ok::<_, String>(input) }),
    );
    assert_eq!(block_on(execute(&mut stack.into_service(), 7, tower)), Ok(7));
    assert_eq!(restores.load(Ordering::Relaxed), 0);
    assert_eq!(
        *history.lock().unwrap(),
        [
            (0, None),
            (1, Some(Some(Duration::from_millis(3)))),
            (2, Some(Some(Duration::from_millis(4)))),
        ]
    );
}

#[rstest]
#[case::layered(false)]
#[case::tower(true)]
fn retry_disabled_and_nonrecoverable_stop_without_extra_calls(#[case] tower: bool) {
    for (enabled, recovery, unavailable, expected_calls) in [
        (false, RecoveryInfo::retry(), true, 1),
        (true, RecoveryInfo::never(), true, 1),
        (true, RecoveryInfo::unavailable(), false, 1),
        (true, RecoveryInfo::unavailable(), true, 3),
    ] {
        let clock = ClockControl::new().to_clock();
        let calls = Arc::new(AtomicUsize::new(0));
        let count = Arc::clone(&calls);
        let context = ResilienceContext::new(&clock);
        let stack = (
            Retry::layer("stop", &context)
                .clone_input()
                .enable_if(move |_: &u32| enabled)
                .recovery_with(move |_: &Result<u32, String>, _| recovery.clone())
                .handle_unavailable(unavailable)
                .base_delay(Duration::ZERO)
                .max_retry_attempts(2),
            Execute::new(move |input| {
                count.fetch_add(1, Ordering::Relaxed);
                async move { Ok::<_, String>(input) }
            }),
        );
        assert_eq!(block_on(execute(&mut stack.into_service(), 7, tower)), Ok(7));
        assert_eq!(calls.load(Ordering::Relaxed), expected_calls);
    }
}

#[rstest]
#[case::layered(false)]
#[case::tower(true)]
fn backoff_zero_and_capped_progression_are_exact(#[case] tower: bool) {
    for (backoff, base, expected) in [
        (Backoff::Exponential, Duration::ZERO, [0, 0, 0, 0]),
        (Backoff::Linear, Duration::from_millis(3), [3, 6, 7, 7]),
        (Backoff::Exponential, Duration::from_millis(3), [3, 6, 7, 7]),
    ] {
        let clock = ClockControl::new().auto_advance_timers(true).to_clock();
        let delays = Arc::new(Mutex::new(Vec::new()));
        let captured = Arc::clone(&delays);
        let context = ResilienceContext::new(&clock);
        let stack = (
            Retry::layer("backoff", &context)
                .clone_input()
                .recovery_with(|_: &Result<u32, String>, _| RecoveryInfo::retry())
                .base_delay(base)
                .backoff(backoff)
                .max_delay(Duration::from_millis(7))
                .use_jitter(false)
                .max_retry_attempts(4)
                .on_retry(move |_, args| captured.lock().unwrap().push(args.retry_delay().as_millis())),
            Execute::new(|input| async move { Ok::<_, String>(input) }),
        );
        assert_eq!(block_on(execute(&mut stack.into_service(), 7, tower)), Ok(7));
        assert_eq!(*delays.lock().unwrap(), expected);
    }
}

#[rstest]
#[case::layered(false)]
#[case::tower(true)]
fn timeout_predicate_controls_deadline_and_drops_pending_inner(#[case] tower: bool) {
    struct OnDrop(Arc<AtomicUsize>);
    impl Drop for OnDrop {
        fn drop(&mut self) {
            self.0.fetch_add(1, Ordering::Relaxed);
        }
    }
    for enabled in [false, true] {
        let control = ClockControl::new();
        let clock = control.to_clock();
        let drops = Arc::new(AtomicUsize::new(0));
        let captured = Arc::clone(&drops);
        let context = ResilienceContext::new(&clock);
        let stack = (
            Timeout::layer("deadline", &context)
                .timeout_output(|_| Err::<u32, String>(String::from("deadline")))
                .timeout(Duration::from_millis(5))
                .enable_if(move |_: &u32| enabled),
            Execute::new(move |_| {
                let guard = OnDrop(Arc::clone(&captured));
                async move {
                    let _guard = guard;
                    pending::<Result<u32, String>>().await
                }
            }),
        );
        let mut service = stack.into_service();
        {
            let mut future = pin!(execute(&mut service, 7, tower));
            let mut cx = Context::from_waker(Waker::noop());
            assert!(future.as_mut().poll(&mut cx).is_pending());
            control.advance(Duration::from_millis(4));
            assert!(future.as_mut().poll(&mut cx).is_pending());
            assert_eq!(drops.load(Ordering::Relaxed), 0);
            control.advance(Duration::from_millis(1));
            if enabled {
                assert_eq!(future.as_mut().poll(&mut cx), Poll::Ready(Err(String::from("deadline"))));
                assert_eq!(drops.load(Ordering::Relaxed), 1);
            } else {
                assert!(future.as_mut().poll(&mut cx).is_pending());
                assert_eq!(drops.load(Ordering::Relaxed), 0);
            }
        }
        assert_eq!(drops.load(Ordering::Relaxed), 1);
    }
}

#[rstest]
#[case::layered(false)]
#[case::tower(true)]
fn latency_bypass_and_zero_rate_do_not_advance_clock(#[case] tower: bool) {
    for (enabled, rate, expected) in [(false, 1.0, 0), (true, 0.0, 0), (true, 1.0, 7)] {
        let clock = ClockControl::new().auto_advance_timers(true).to_clock();
        let context = ResilienceContext::new(&clock);
        let stack = (
            Latency::layer("latency", &context)
                .enable_if(move |_: &u32| enabled)
                .rate(rate)
                .latency(Duration::from_millis(7)),
            Execute::new(|input| async move { Ok::<_, String>(input) }),
        );
        let start = clock.instant();
        assert_eq!(block_on(execute(&mut stack.into_service(), 7, tower)), Ok(7));
        assert_eq!(clock.instant().duration_since(start), Duration::from_millis(expected));
    }
}

#[rstest]
#[case::layered(false)]
#[case::tower(true)]
fn delayed_hedges_report_distinct_attempts_and_configured_delays(#[case] tower: bool) {
    let control = ClockControl::new();
    let clock = control.to_clock();
    let executions = Arc::new(Mutex::new(Vec::new()));
    let captured = Arc::clone(&executions);
    let recovery_attempts = Arc::new(Mutex::new(Vec::new()));
    let recovered = Arc::clone(&recovery_attempts);
    let inner_clock = clock.clone();
    let context = ResilienceContext::new(&clock);
    let stack = (
        Hedging::layer("hedges", &context)
            .config(&HedgingConfig::default())
            .clone_input()
            .hedging_delay_with(|_: &u32, args| Duration::from_millis(u64::from(args.attempt().index()) * 3))
            .on_execute(move |input: &mut u32, args| {
                *input = args.attempt().index();
                captured.lock().unwrap().push((args.attempt().index(), args.delay()));
            })
            .recovery_with(move |_: &Result<u32, String>, args| {
                recovered.lock().unwrap().push(args.attempt().index());
                RecoveryInfo::never()
            })
            .max_hedged_attempts(2),
        Execute::new(move |input| {
            let clock = inner_clock.clone();
            async move {
                if input < 2 {
                    pending::<()>().await;
                } else {
                    clock.delay(Duration::from_millis(1)).await;
                }
                Ok::<_, String>(input)
            }
        }),
    );
    let mut service = stack.into_service();
    let mut future = pin!(execute(&mut service, 0, tower));
    let mut cx = Context::from_waker(Waker::noop());
    assert!(future.as_mut().poll(&mut cx).is_pending());
    control.advance(Duration::from_millis(3));
    assert!(future.as_mut().poll(&mut cx).is_pending());
    control.advance(Duration::from_millis(6));
    assert!(future.as_mut().poll(&mut cx).is_pending());
    control.advance(Duration::from_millis(1));
    assert_eq!(future.as_mut().poll(&mut cx), Poll::Ready(Ok(2)));
    assert_eq!(
        *executions.lock().unwrap(),
        [(0, Duration::ZERO), (1, Duration::from_millis(3)), (2, Duration::from_millis(6)),]
    );
    assert_eq!(*recovery_attempts.lock().unwrap(), [2]);
}

#[rstest]
#[case::layered(false)]
#[case::tower(true)]
fn ready_recoverable_hedges_launch_next_attempt_without_waiting(#[case] tower: bool) {
    for handle_unavailable in [false, true] {
        let clock = ClockControl::new().auto_advance_timers(true).to_clock();
        let start = clock.instant();
        let context = ResilienceContext::new(&clock);
        let attempts = Arc::new(Mutex::new(Vec::new()));
        let captured = Arc::clone(&attempts);
        let stack = (
            Hedging::layer("immediate", &context)
                .clone_input()
                .handle_unavailable(handle_unavailable)
                .hedging_delay(Duration::from_secs(30))
                .on_execute(|input: &mut u32, args| *input = args.attempt().index())
                .recovery_with(move |output: &Result<u32, String>, args| {
                    captured.lock().unwrap().push(args.attempt().index());
                    if output == &Ok(0) {
                        RecoveryInfo::unavailable()
                    } else {
                        RecoveryInfo::never()
                    }
                })
                .max_hedged_attempts(2),
            Execute::new(|input| async move { Ok::<_, String>(input) }),
        );
        assert_eq!(
            block_on(execute(&mut stack.into_service(), 0, tower)),
            Ok(u32::from(handle_unavailable))
        );
        assert_eq!(*attempts.lock().unwrap(), if handle_unavailable { vec![0, 1] } else { vec![0] });
        assert_eq!(clock.instant(), start);
    }
}

/// Returns the expected event `name`, with the message `message`, of the strategy `strategy_name` in
/// the pipeline `pipeline`.
fn expected_event(name: &str, severity: Severity, message: &str, strategy_name: &'static str, event_name: &'static str) -> ExpectedEvent {
    ExpectedEvent::new(name, severity)
        .body(message)
        .dimension("resilience.pipeline.name", "pipeline")
        .dimension("resilience.strategy.name", strategy_name)
        .dimension("resilience.event.name", event_name)
        .metric()
}

#[cfg(all(feature = "breaker", feature = "fallback", feature = "chaos-injection"))]
#[rstest]
#[case::layered(false)]
#[case::tower(true)]
fn all_middleware_events_reach_the_context_sink_and_hedge_recovery_is_not_abandoned(#[case] tower: bool) {
    use seatbelt::breaker::{Breaker, HalfOpenMode};
    use seatbelt::chaos::injection::Injection;
    use seatbelt::fallback::Fallback;

    let (sink, processor) = test_emitter(TEST_ID);
    let control = ClockControl::new().auto_advance_timers(true);
    let clock = control.to_clock();
    let context = ResilienceContext::new(&clock).name("pipeline").sink(sink);
    let fallback = (
        Fallback::layer("fixture-fallback-strategy", &context)
            .should_fallback(|_: &Result<u32, String>| true)
            .fallback(|_, _| Ok::<_, String>(11)),
        Execute::new(|input| async move { Ok::<_, String>(input) }),
    );
    assert_eq!(block_on(execute(&mut fallback.into_service(), 7, tower)), Ok(11));
    let injection = (
        Injection::layer("fixture-injection-strategy", &context)
            .rate(1.0)
            .output_with(|_, _| Ok::<_, String>(13)),
        Execute::new(|_| async move { panic!("full-rate injection must bypass the inner service") }),
    );
    assert_eq!(block_on(execute(&mut injection.into_service(), 7, tower)), Ok(13));
    let timeout = (
        Timeout::layer("fixture-timeout-strategy", &context)
            .timeout(Duration::from_millis(1))
            .timeout_output(|_| Err("deadline".to_owned())),
        Execute::new(|_: u32| pending::<Result<u32, String>>()),
    );
    assert_eq!(block_on(execute(&mut timeout.into_service(), 7, tower)), Err("deadline".to_owned()));
    let hedging = (
        Hedging::layer("fixture-hedging-strategy", &context)
            .clone_input()
            .on_execute(|input: &mut u32, args| *input = args.attempt().index())
            .recovery_with(|out: &Result<u32, String>, _| {
                if out == &Ok(0) {
                    RecoveryInfo::retry()
                } else {
                    RecoveryInfo::never()
                }
            })
            .max_hedged_attempts(1),
        Execute::new(|input| async move { Ok::<_, String>(input) }),
    );
    assert_eq!(block_on(execute(&mut hedging.into_service(), 0, tower)), Ok(1));
    let breaker = (
        Breaker::layer("fixture-breaker-strategy", &context)
            .recovery_with(|out: &Result<u32, String>, _| {
                if out == &Ok(0) {
                    RecoveryInfo::retry()
                } else {
                    RecoveryInfo::never()
                }
            })
            .rejected_input(|_, _| Err("rejected".to_owned()))
            .min_throughput(1)
            .break_duration(Duration::from_secs(1))
            .half_open_mode(HalfOpenMode::quick()),
        Execute::new(|input| async move { Ok::<_, String>(input) }),
    );
    let mut breaker = breaker.into_service();
    assert_eq!(block_on(execute(&mut breaker, 0, tower)), Ok(0));
    assert_eq!(block_on(execute(&mut breaker, 1, tower)), Err("rejected".to_owned()));
    control.advance(Duration::from_secs(1));
    assert_eq!(block_on(execute(&mut breaker, 1, tower)), Ok(1));

    let breaker_event = |name, severity, message, event_name, state| {
        expected_event(name, severity, message, "fixture-breaker-strategy", event_name)
            .dimension("resilience.circuit_breaker.state", state)
            .dimension("resilience.circuit_breaker.id", "default")
    };
    assert_eq!(
        processor.events(),
        [
            expected_event(
                "seatbelt.fallback",
                Severity::Warn,
                "invalid output, using fallback",
                "fixture-fallback-strategy",
                "fallback"
            ),
            expected_event(
                "seatbelt.chaos.injection",
                Severity::Warn,
                "chaos injection returned an output without calling the service",
                "fixture-injection-strategy",
                "chaos_injection"
            ),
            expected_event(
                "seatbelt.timeout",
                Severity::Warn,
                "operation timed out",
                "fixture-timeout-strategy",
                "timeout"
            )
            .dimension("resilience.timeout.ms", 1_u64),
            expected_event(
                "seatbelt.hedging",
                Severity::Info,
                "attempt failed or was abandoned",
                "fixture-hedging-strategy",
                "hedging"
            )
            .dimension("resilience.attempt.index", 0_u32)
            .dimension("resilience.attempt.is_last", false)
            .dimension("resilience.attempt.recovery.kind", "retry")
            .dimension("resilience.hedging.delay", 0.0_f64),
            breaker_event(
                "seatbelt.circuit_breaker.opened",
                Severity::Warn,
                "circuit breaker opened because the failure rate reached the threshold",
                "circuit_opened",
                "open"
            )
            .dimension("resilience.circuit_breaker.execs.total", 1_u32)
            .dimension("resilience.circuit_breaker.execs.succeeded", 0_u32)
            .dimension("resilience.circuit_breaker.execs.failed", 1_u32)
            .dimension("resilience.circuit_breaker.execs.abandoned", 0_u32),
            breaker_event(
                "seatbelt.circuit_breaker.rejected",
                Severity::Warn,
                "circuit breaker rejected the input",
                "circuit_rejected",
                "open"
            ),
            breaker_event(
                "seatbelt.circuit_breaker.probe",
                Severity::Info,
                "circuit breaker probe ended",
                "circuit_probe",
                "half_open"
            )
            .dimension("resilience.circuit_breaker.probe.result", "success"),
            breaker_event(
                "seatbelt.circuit_breaker.closed",
                Severity::Info,
                "circuit breaker closed because probing succeeded",
                "circuit_closed",
                "closed"
            )
            .dimension("resilience.circuit_breaker.open.duration", 1_u64)
            .dimension("resilience.circuit_breaker.probes.total", 1_u32)
            .dimension("resilience.circuit_breaker.probes.succeeded", 1_u32)
            .dimension("resilience.circuit_breaker.probes.failed", 0_u32)
            .dimension("resilience.circuit_breaker.probes.abandoned", 0_u32)
            .dimension("resilience.circuit_breaker.probes.lost", 0_usize)
            .dimension("resilience.circuit_breaker.execs.lost", 0_usize)
            .dimension("resilience.circuit_breaker.rejections", 1_usize)
            .dimension("resilience.circuit_breaker.re_opened", 0_usize),
        ]
    );
}

#[rstest]
#[case::layered(false)]
#[case::tower(true)]
fn retry_and_latency_events_reach_the_context_sink(#[case] tower: bool) {
    let (sink, processor) = test_emitter(TEST_ID);
    let clock = ClockControl::new().auto_advance_timers(true).to_clock();
    let context = ResilienceContext::new(&clock).name("pipeline").sink(sink);
    let retry = (
        Retry::layer("fixture-retry-strategy", &context)
            .clone_input()
            .recovery_with(|_: &Result<u32, String>, _| RecoveryInfo::retry())
            .base_delay(Duration::ZERO)
            .max_retry_attempts(1),
        Execute::new(|input| async move { Ok::<_, String>(input) }),
    );
    assert_eq!(block_on(execute(&mut retry.into_service(), 7, tower)), Ok(7));
    let latency = (
        Latency::layer("fixture-latency-strategy", &context)
            .rate(1.0)
            .latency(Duration::from_millis(7)),
        Execute::new(|input| async move { Ok::<_, String>(input) }),
    );
    assert_eq!(block_on(execute(&mut latency.into_service(), 7, tower)), Ok(7));

    let retry_event = |index: u32, is_last: bool| {
        expected_event(
            "seatbelt.retry",
            Severity::Warn,
            "attempt failed",
            "fixture-retry-strategy",
            "retry",
        )
        .dimension("resilience.attempt.index", index)
        .dimension("resilience.attempt.is_last", is_last)
        .dimension("resilience.attempt.recovery.kind", "retry")
        .dimension("resilience.retry.delay", 0.0_f64)
    };
    assert_eq!(
        processor.events(),
        [
            retry_event(0, false),
            retry_event(1, true),
            expected_event(
                "seatbelt.chaos.latency",
                Severity::Warn,
                "chaos latency delays the call",
                "fixture-latency-strategy",
                "chaos_latency"
            )
            .dimension("resilience.latency.ms", 7_u64),
        ]
    );
}

#[cfg(all(feature = "breaker", feature = "fallback", feature = "chaos-injection"))]
#[cfg(test)]
fn measure_allocations<T>(operation: impl FnOnce() -> T) -> (T, u64) {
    let session = alloc_tracker::Session::new().no_stdout().no_file();
    let measurement = session.operation("event");
    let result = {
        let _span = measurement.measure_thread().iterations(1);
        operation()
    };
    let allocations = session.to_report().operations().next().unwrap().1.total_allocations_count();
    (result, allocations)
}

#[cfg(all(feature = "breaker", feature = "fallback", feature = "chaos-injection"))]
#[cfg(test)]
fn event_contracts(
    context: &ResilienceContext<u32, Result<u32, String>>,
    control: &ClockControl,
    tower: bool,
    owned_names: bool,
) -> Vec<u64> {
    use std::borrow::Cow;

    use seatbelt::breaker::{Breaker, HalfOpenMode};
    use seatbelt::chaos::injection::Injection;
    use seatbelt::fallback::Fallback;

    let name = |name: &'static str| {
        if owned_names {
            Cow::Owned(name.to_owned())
        } else {
            Cow::Borrowed(name)
        }
    };
    let mut allocations = Vec::new();
    macro_rules! run {
        ($service:expr, $input:expr, $expected:expr) => {{
            let service = $service;
            let (output, count) = measure_allocations(|| block_on(execute(service, $input, tower)));
            assert_eq!(output, $expected);
            allocations.push(count);
        }};
    }
    let fallback = (
        Fallback::layer(name("fallback"), context)
            .should_fallback(|_: &Result<u32, String>| true)
            .fallback(|_, _| Ok::<_, String>(11)),
        Execute::new(|input| async move { Ok::<_, String>(input) }),
    );
    run!(&mut fallback.into_service(), 7, Ok(11));
    let injection = (
        Injection::layer(name("injection"), context)
            .rate(1.0)
            .output_with(|_, _| Ok::<_, String>(13)),
        Execute::new(|_| async move { panic!("full-rate injection must bypass the inner service") }),
    );
    run!(&mut injection.into_service(), 7, Ok(13));
    let timeout = (
        Timeout::layer(name("timeout"), context)
            .timeout(Duration::from_millis(1))
            .timeout_output(|_| Err("deadline".to_owned())),
        Execute::new(|_: u32| pending::<Result<u32, String>>()),
    );
    run!(&mut timeout.into_service(), 7, Err("deadline".to_owned()));
    let hedging = (
        Hedging::layer(name("hedging"), context)
            .clone_input()
            .on_execute(|input: &mut u32, args| *input = args.attempt().index())
            .recovery_with(|out: &Result<u32, String>, _| {
                if out == &Ok(0) {
                    RecoveryInfo::retry()
                } else {
                    RecoveryInfo::never()
                }
            })
            .max_hedged_attempts(1),
        Execute::new(|input| async move { Ok::<_, String>(input) }),
    );
    run!(&mut hedging.into_service(), 0, Ok(1));
    let breaker = (
        Breaker::layer(name("breaker"), context)
            .recovery_with(|out: &Result<u32, String>, _| {
                if out == &Ok(0) {
                    RecoveryInfo::retry()
                } else {
                    RecoveryInfo::never()
                }
            })
            .rejected_input(|_, _| Err("rejected".to_owned()))
            .min_throughput(1)
            .break_duration(Duration::from_secs(1))
            .half_open_mode(HalfOpenMode::quick()),
        Execute::new(|input| async move { Ok::<_, String>(input) }),
    );
    let mut breaker = breaker.into_service();
    run!(&mut breaker, 0, Ok(0));
    run!(&mut breaker, 1, Err("rejected".to_owned()));
    control.advance(Duration::from_secs(1));
    run!(&mut breaker, 1, Ok(1));
    let retry = (
        Retry::layer(name("retry"), context)
            .clone_input()
            .recovery_with(|_: &Result<u32, String>, _| RecoveryInfo::retry())
            .base_delay(Duration::ZERO)
            .max_retry_attempts(1),
        Execute::new(|input| async move { Ok::<_, String>(input) }),
    );
    run!(&mut retry.into_service(), 7, Ok(7));
    let latency = (
        Latency::layer(name("latency"), context).rate(1.0).latency(Duration::from_millis(7)),
        Execute::new(|input| async move { Ok::<_, String>(input) }),
    );
    run!(&mut latency.into_service(), 7, Ok(7));
    allocations
}

#[cfg(all(feature = "breaker", feature = "fallback", feature = "chaos-injection"))]
#[rstest]
#[case::layered(false)]
#[case::tower(true)]
#[cfg_attr(miri, ignore = "native tests cover allocation counts; middleware behavior retains Miri coverage")]
fn noop_sink_does_not_allocate_clones_of_owned_telemetry_names(#[case] tower: bool) {
    let warm_control = ClockControl::new().auto_advance_timers(true);
    let warm_context = ResilienceContext::new(warm_control.to_clock()).name("pipeline");
    event_contracts(&warm_context, &warm_control, tower, false);
    let mut counts = Vec::new();
    for owned in [false, true] {
        let control = ClockControl::new().auto_advance_timers(true);
        let name = if owned {
            std::borrow::Cow::Owned("pipeline".to_owned())
        } else {
            std::borrow::Cow::Borrowed("pipeline")
        };
        let context = ResilienceContext::new(control.to_clock()).name(name);
        counts.push(event_contracts(&context, &control, tower, owned));
    }
    assert_eq!(counts[0].len(), 9);
    // The middleware shares owned names, so they cost no allocations per call.
    assert_eq!(counts[1], counts[0]);
}
