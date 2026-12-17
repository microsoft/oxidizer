// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use std::fmt::Debug;
use std::ops::ControlFlow;
#[cfg(any(feature = "tower-service", test))]
use std::pin::Pin;
use std::sync::Arc;
#[cfg(any(feature = "tower-service", test))]
use std::task::{Context, Poll};

use layered::Service;
use tick::Clock;

use super::*;
use crate::typestates::NotSet;
use crate::utils::EnableIf;

/// Blocks calls when an inner service fails too often.
///
/// `Breaker` wraps an inner [`Service`] and monitors its results.
/// The circuit opens when failures reach the configured threshold.
/// An open circuit blocks input while the downstream service recovers.
///
/// Call [`Breaker::layer`] to create a [`BreakerLayer`].
/// Use its builder methods to configure the circuit breaker.
///
/// See the [`breaker` module][crate::breaker] for examples.
#[derive(Debug)]
pub struct Breaker<In, Out, S> {
    pub(super) shared: Arc<BreakerShared<In, Out>>,
    pub(super) inner: S,
}

/// Shared configuration for [`Breaker`] middleware.
///
/// An `Arc` stores this value so that cloning the service is inexpensive.
#[derive(Debug)]
pub(crate) struct BreakerShared<In, Out> {
    pub(crate) clock: Clock,
    pub(crate) recovery: ShouldRecover<Out>,
    pub(crate) rejected_input: RejectedInput<In, Out>,
    pub(crate) enable_if: EnableIf<In>,
    pub(crate) engines: Engines,
    pub(crate) id_provider: Option<BreakerIdProvider<In>>,
    pub(crate) on_opened: Option<OnOpened<Out>>,
    pub(crate) on_closed: Option<OnClosed<Out>>,
    pub(crate) on_probing: Option<OnProbing<In>>,
}

impl<In, Out, S: Clone> Clone for Breaker<In, Out, S> {
    fn clone(&self) -> Self {
        Self {
            shared: Arc::clone(&self.shared),
            inner: self.inner.clone(),
        }
    }
}

impl<In, Out> Breaker<In, Out, ()> {
    /// Creates a circuit breaker layer with the specified name and context.
    ///
    /// Set the required properties on the returned [`BreakerLayer`] before you build a service.
    pub fn layer(
        name: impl Into<std::borrow::Cow<'static, str>>,
        context: &crate::ResilienceContext<In, Out>,
    ) -> BreakerLayer<In, Out, NotSet, NotSet> {
        BreakerLayer::new(name.into(), context)
    }
}

// IMPORTANT: The `layered::Service` impl below and the `tower_service::Service` impl further
// down in this file contain logic-equivalent orchestration code. Any change to the `execute`
// body MUST be mirrored in the `call` body, and vice versa. See crate-level AGENTS.md.
impl<In, Out: Send, S> Service<In> for Breaker<In, Out, S>
where
    In: Send,
    S: Service<In, Out = Out>,
{
    type Out = Out;

    async fn execute(&self, input: In) -> Self::Out {
        if !self.shared.enable_if.call(&input) {
            return self.inner.execute(input).await;
        }

        let breaker_id = self.shared.get_breaker_id(&input);
        let engine = self.shared.engines.get_engine(&breaker_id);

        let (input, mode) = match self.shared.before_execute(engine.as_ref(), input, &breaker_id) {
            ControlFlow::Continue(result) => result,
            ControlFlow::Break(output) => return output,
        };

        let mut guard = AbandonedGuard::new(Arc::clone(&self.shared), engine, breaker_id, mode);
        let output = self.inner.execute(input).await;
        guard.complete(&output);

        output
    }
}

/// Future returned by [`Breaker`] when used as a tower [`Service`](tower_service::Service).
#[cfg(any(feature = "tower-service", test))]
pub struct BreakerFuture<Out> {
    inner: Pin<Box<dyn Future<Output = Out> + Send>>,
}

#[cfg(any(feature = "tower-service", test))]
impl<Out> Debug for BreakerFuture<Out> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("BreakerFuture").finish_non_exhaustive()
    }
}

#[cfg(any(feature = "tower-service", test))]
impl<Out> Future for BreakerFuture<Out> {
    type Output = Out;

    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        self.inner.as_mut().poll(cx)
    }
}

// IMPORTANT: The `tower_service::Service` impl below and the `layered::Service` impl above
// contain logic-equivalent orchestration code. Any change to the `call` body MUST be mirrored
// in the `execute` body, and vice versa. See crate-level AGENTS.md.
#[cfg(any(feature = "tower-service", test))]
impl<Req, Res, Err, S> tower_service::Service<Req> for Breaker<Req, Result<Res, Err>, S>
where
    Err: Send + 'static,
    Req: Send + 'static,
    Res: Send + 'static,
    S: tower_service::Service<Req, Response = Res, Error = Err> + Send + Sync + 'static,
    S::Future: Send + 'static,
{
    type Response = Res;
    type Error = Err;
    type Future = BreakerFuture<Result<Res, Err>>;

    fn poll_ready(&mut self, cx: &mut Context<'_>) -> Poll<Result<(), Self::Error>> {
        self.inner.poll_ready(cx)
    }

    fn call(&mut self, req: Req) -> Self::Future {
        if !self.shared.enable_if.call(&req) {
            let future = self.inner.call(req);
            return BreakerFuture { inner: Box::pin(future) };
        }

        let breaker_id = self.shared.get_breaker_id(&req);
        let engine = self.shared.engines.get_engine(&breaker_id);

        let (input, mode) = match self.shared.before_execute(engine.as_ref(), req, &breaker_id) {
            ControlFlow::Continue(result) => result,
            ControlFlow::Break(output) => {
                return BreakerFuture {
                    inner: Box::pin(async move { output }),
                };
            }
        };

        // Construct the guard BEFORE building the inner future and move it into the returned future
        // so that dropping the future before it is ever polled still records the abandonment. `enter`
        // already ran synchronously above inside `before_execute`, so a pre-poll drop can
        // otherwise leak an accepted-but-never-exited execution. The guard owns the only handles it
        // needs, so the normal-completion `after_execute` runs through `complete`.
        let mut guard = AbandonedGuard::new(Arc::clone(&self.shared), engine, breaker_id, mode);
        let future = self.inner.call(input);

        BreakerFuture {
            inner: Box::pin(async move {
                let output = future.await;
                guard.complete(&output);
                output
            }),
        }
    }
}

impl<In, Out> BreakerShared<In, Out> {
    fn get_breaker_id(&self, input: &In) -> BreakerId {
        self.id_provider
            .as_ref()
            .map_or_else(BreakerId::default, |provider| provider.call(input))
    }

    fn before_execute(&self, engine: &impl CircuitEngine, mut input: In, breaker_id: &BreakerId) -> ControlFlow<Out, (In, ExecutionMode)> {
        match engine.enter() {
            EnterCircuitResult::Accepted { mode } => {
                if mode == ExecutionMode::Probe {
                    self.invoke_on_probing(&mut input, breaker_id);
                }
                ControlFlow::Continue((input, mode))
            }
            EnterCircuitResult::Rejected => ControlFlow::Break(self.rejected_input.call(input, RejectedInputArgs { breaker_id })),
        }
    }

    fn after_execute(&self, engine: &impl CircuitEngine, output: &Out, mode: ExecutionMode, breaker_id: &BreakerId) {
        let recovery = self.recovery.call(
            output,
            RecoveryArgs {
                breaker_id,
                clock: &self.clock,
            },
        );

        let execution_result = ExecutionResult::from_recovery(&recovery);

        match engine.exit(execution_result, mode) {
            ExitCircuitResult::Unchanged | ExitCircuitResult::Reopened => {}
            ExitCircuitResult::Opened(_health) => {
                self.invoke_on_opened(Some(output), breaker_id);
            }
            ExitCircuitResult::Closed { open_duration, .. } => {
                self.invoke_on_closed(output, breaker_id, open_duration);
            }
        }
    }

    fn invoke_on_probing(&self, input: &mut In, breaker_id: &BreakerId) {
        if let Some(on_probing) = &self.on_probing {
            on_probing.call(input, OnProbingArgs { breaker_id });
        }
    }

    fn invoke_on_opened(&self, output: Option<&Out>, breaker_id: &BreakerId) {
        if let Some(on_opened) = &self.on_opened {
            on_opened.call(output, OnOpenedArgs { breaker_id });
        }
    }

    fn invoke_on_closed(&self, output: &Out, breaker_id: &BreakerId, open_duration: std::time::Duration) {
        if let Some(on_closed) = &self.on_closed {
            on_closed.call(output, OnClosedArgs { breaker_id, open_duration });
        }
    }
}

/// Guard that records an *abandoned* execution if it is dropped before completing.
struct AbandonedGuard<In, Out> {
    shared: Arc<BreakerShared<In, Out>>,
    engine: Arc<Engine>,
    breaker_id: BreakerId,
    mode: ExecutionMode,
    armed: bool,
}

impl<In, Out> AbandonedGuard<In, Out> {
    fn new(shared: Arc<BreakerShared<In, Out>>, engine: Arc<Engine>, breaker_id: BreakerId, mode: ExecutionMode) -> Self {
        Self {
            shared,
            engine,
            breaker_id,
            mode,
            armed: true,
        }
    }

    /// Completes the guard on the normal execution path: it disarms the abandonment handling and
    /// runs the explicit `exit`/callback logic for the produced output.
    fn complete(&mut self, output: &Out) {
        self.armed = false;
        self.shared.after_execute(self.engine.as_ref(), output, self.mode, &self.breaker_id);
    }
}

impl<In, Out> Drop for AbandonedGuard<In, Out> {
    fn drop(&mut self) {
        // Record nothing while the thread panics, because a second panic in `exit`, in a processor or
        // in `on_opened` aborts the process.
        if !self.armed || std::thread::panicking() {
            return;
        }

        if let ExitCircuitResult::Opened(_health) = self.engine.exit(ExecutionResult::Abandoned, self.mode) {
            self.shared.invoke_on_opened(None, &self.breaker_id);
        }
    }
}

#[cfg_attr(coverage_nightly, coverage(off))]
#[cfg(test)]
mod tests {
    use std::future::poll_fn;
    use std::panic::{AssertUnwindSafe, catch_unwind};
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::{Duration, Instant};

    use futures::executor::block_on;
    use layered::{Execute, Layer, Service as _};
    use observed::metadata::EventDescription;
    use observed::processing::{EventProcessor, EventView};
    use observed::{FlushError, Severity, Sink, Value};
    use observed_testing::{MockProcessor, TEST_ID, test_emitter};
    use tick::{ClockControl, SimpleClock};

    use super::*;
    use crate::breaker::constants::DEFAULT_BREAK_DURATION;
    use crate::testing::{FailReadyService, expected_event, panicking_sink};
    use crate::typestates::Set;
    use crate::{RecoveryInfo, ResilienceContext};
    #[test]
    fn layer_ensure_defaults() {
        let context = ResilienceContext::<String, String>::new(Clock::new_frozen()).name("test_pipeline");
        let layer: BreakerLayer<String, String, NotSet, NotSet> = Breaker::layer("test_breaker", &context);
        let layer = layer
            .recovery_with(|_, _| RecoveryInfo::never())
            .rejected_input(|_, _| "rejected".to_string());

        let service = layer.layer(Execute::new(|value: String| async move { value }));
        assert_eq!(block_on(service.execute("accepted".to_owned())), "accepted");
    }
    #[test]
    fn before_execute_accepted() {
        let service = create_ready_breaker_layer(&Clock::new_frozen())
            .on_probing(|_, _| panic!("should not be called"))
            .layer(Execute::new(move |v: String| async move { v }));

        let engine = EngineFake::new(
            EnterCircuitResult::Accepted {
                mode: ExecutionMode::Normal,
            },
            ExitCircuitResult::Unchanged,
        );

        let result = service
            .shared
            .before_execute(&engine, "test".to_string(), &BreakerId::default())
            .continue_value()
            .unwrap();
        assert_eq!(result, ("test".to_string(), ExecutionMode::Normal));
    }
    #[test]
    fn before_execute_accepted_with_probing() {
        let probing_called = Arc::new(AtomicBool::new(false));
        let probing_called_clone = Arc::clone(&probing_called);

        let service = create_ready_breaker_layer(&Clock::new_frozen())
            .on_probing(move |value, _| {
                assert_eq!(value, "test");
                probing_called.store(true, std::sync::atomic::Ordering::SeqCst);
            })
            .layer(Execute::new(move |v: String| async move { v }));

        let engine = EngineFake::new(
            EnterCircuitResult::Accepted {
                mode: ExecutionMode::Probe,
            },
            ExitCircuitResult::Unchanged,
        );

        let result = service
            .shared
            .before_execute(&engine, "test".to_string(), &BreakerId::default())
            .continue_value()
            .unwrap();
        assert_eq!(result, ("test".to_string(), ExecutionMode::Probe));
        assert!(probing_called_clone.load(std::sync::atomic::Ordering::SeqCst));
    }
    #[test]
    fn before_execute_rejected() {
        let service = create_ready_breaker_layer(&Clock::new_frozen())
            .rejected_input(|_, _| "rejected".to_string())
            .layer(Execute::new(move |v: String| async move { v }));

        let engine = EngineFake::new(EnterCircuitResult::Rejected, ExitCircuitResult::Unchanged);

        let result = service
            .shared
            .before_execute(&engine, "test".to_string(), &BreakerId::default())
            .break_value()
            .unwrap();
        assert_eq!(result, "rejected");
    }
    #[test]
    fn after_execute_unchanged() {
        let service = create_ready_breaker_layer(&Clock::new_frozen())
            .on_opened(|_, _| panic!("should not be called"))
            .on_closed(|_, _| panic!("should not be called"))
            .layer(Execute::new(move |v: String| async move { v }));

        let engine = EngineFake::new(
            EnterCircuitResult::Accepted {
                mode: ExecutionMode::Normal,
            },
            ExitCircuitResult::Unchanged,
        );

        // This does not panic because no callback runs.
        service
            .shared
            .after_execute(&engine, &"success".to_string(), ExecutionMode::Normal, &BreakerId::default());
    }
    #[test]
    fn after_execute_reopened() {
        let service = create_ready_breaker_layer(&Clock::new_frozen())
            .on_opened(|_, _| panic!("should not be called"))
            .on_closed(|_, _| panic!("should not be called"))
            .layer(Execute::new(move |v: String| async move { v }));

        let engine = EngineFake::new(
            EnterCircuitResult::Accepted {
                mode: ExecutionMode::Normal,
            },
            ExitCircuitResult::Reopened,
        );

        // This does not panic because no callback runs.
        service
            .shared
            .after_execute(&engine, &"success".to_string(), ExecutionMode::Normal, &BreakerId::default());
    }
    #[test]
    fn after_execute_opened() {
        let opened_called = Arc::new(AtomicBool::new(false));
        let opened_called_clone = Arc::clone(&opened_called);

        let service = create_ready_breaker_layer(&Clock::new_frozen())
            .on_opened(move |output, _| {
                assert_eq!(output, Some(&"error_response".to_string()));
                opened_called.store(true, Ordering::SeqCst);
            })
            .on_closed(|_, _| panic!("on_closed should not be called"))
            .layer(Execute::new(move |v: String| async move { v }));

        let engine = EngineFake::new(
            EnterCircuitResult::Accepted {
                mode: ExecutionMode::Normal,
            },
            ExitCircuitResult::Opened(
                HealthEvaluator::new(1.0, 1, AbandonedPolicy::rate_threshold(1.0)).evaluate(ExecutionInfo::new(1, 1, 0)),
            ),
        );

        service
            .shared
            .after_execute(&engine, &"error_response".to_string(), ExecutionMode::Normal, &BreakerId::default());
        assert!(opened_called_clone.load(Ordering::SeqCst));
    }
    #[test]
    fn after_execute_closed() {
        let closed_called = Arc::new(AtomicBool::new(false));
        let closed_called_clone = Arc::clone(&closed_called);

        let service = create_ready_breaker_layer(&Clock::new_frozen())
            .on_opened(|_, _| panic!("on_opened should not be called"))
            .on_closed(move |output, _| {
                assert_eq!(output, "success_response");
                closed_called.store(true, Ordering::SeqCst);
            })
            .layer(Execute::new(move |v: String| async move { v }));

        let engine = EngineFake::new(
            EnterCircuitResult::Accepted {
                mode: ExecutionMode::Normal,
            },
            ExitCircuitResult::Closed {
                stats: Stats::new(Instant::now()),
                open_duration: Duration::ZERO,
            },
        );

        service.shared.after_execute(
            &engine,
            &"success_response".to_string(),
            ExecutionMode::Normal,
            &BreakerId::default(),
        );
        assert!(closed_called_clone.load(Ordering::SeqCst));
    }

    // The tokio runtime builds an IO driver (mio IOCP/epoll) under `--all-features`
    // feature unification (tokio `net`), which is unsupported under Miri.
    #[test]
    fn breaker_emits_events() {
        block_on(async {
            let (sink, processor) = test_emitter(TEST_ID);
            let clock_control = ClockControl::new();
            let context = ResilienceContext::<String, String>::new(clock_control.to_clock())
                .name("test_pipeline")
                .sink(sink);

            let service = Breaker::layer("test_breaker", &context)
                .min_throughput(3)
                .half_open_mode(HalfOpenMode::quick())
                .recovery_with(|output, _| {
                    if output.contains("success") {
                        RecoveryInfo::never()
                    } else {
                        RecoveryInfo::retry()
                    }
                })
                .rejected_input(|_, _| "rejected".to_string())
                .layer(Execute::new(|input: String| async move { input }));

            // Trip the circuit by generating failures.
            for _ in 0..3 {
                let _ = service.execute("fail".to_string()).await;
            }

            // The open circuit rejects the input.
            let _ = service.execute("test".to_string()).await;

            // Advance time past break duration to allow probing.
            clock_control.advance(DEFAULT_BREAK_DURATION);

            // Send a successful probe to close the circuit.
            let _ = service.execute("success".to_string()).await;

            let event = |name, severity, message, event_name, state| {
                expected_event(name, severity, message, "test_pipeline", "test_breaker", event_name)
                    .dimension("resilience.circuit_breaker.state", state)
                    .dimension("resilience.circuit_breaker.id", "default")
            };
            assert_eq!(
                processor.events(),
                [
                    event(
                        "seatbelt.circuit_breaker.opened",
                        Severity::Warn,
                        "circuit breaker opened because the failure rate reached the threshold",
                        "circuit_opened",
                        "open"
                    )
                    .dimension("resilience.circuit_breaker.execs.total", 3_u32)
                    .dimension("resilience.circuit_breaker.execs.succeeded", 0_u32)
                    .dimension("resilience.circuit_breaker.execs.failed", 3_u32)
                    .dimension("resilience.circuit_breaker.execs.abandoned", 0_u32),
                    event(
                        "seatbelt.circuit_breaker.rejected",
                        Severity::Warn,
                        "circuit breaker rejected the input",
                        "circuit_rejected",
                        "open"
                    ),
                    event(
                        "seatbelt.circuit_breaker.probe",
                        Severity::Info,
                        "circuit breaker probe ended",
                        "circuit_probe",
                        "half_open"
                    )
                    .dimension("resilience.circuit_breaker.probe.result", "success"),
                    event(
                        "seatbelt.circuit_breaker.closed",
                        Severity::Info,
                        "circuit breaker closed because probing succeeded",
                        "circuit_closed",
                        "closed"
                    )
                    .dimension("resilience.circuit_breaker.open.duration", 5_u64)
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
        });
    }

    #[test]
    fn dropped_call_passes_a_processor_panic_to_the_caller() {
        let context = ResilienceContext::<String, Result<String, String>>::new(Clock::new_frozen()).sink(panicking_sink());
        let mut service = Breaker::layer("test_breaker", &context)
            .recovery_with(|_, _| RecoveryInfo::never())
            .rejected_input(|_, _| Ok("rejected".to_string()))
            .min_throughput(1)
            .layer(Execute::new(|_: String| std::future::pending::<Result<String, String>>()));

        // Dropping the only call abandons it, and the abandoned call opens the circuit.
        let future = tower_service::Service::call(&mut service, "input".to_string());
        let payload = catch_unwind(AssertUnwindSafe(|| drop(future))).unwrap_err();

        assert_eq!(payload.downcast_ref::<&str>(), Some(&"seatbelt.circuit_breaker.opened"));
    }

    #[test]
    fn open_duration_does_not_include_the_time_of_the_probe_event() {
        let control = ClockControl::new();
        let closed = MockProcessor::with_filter(|description| description.name() == "seatbelt.circuit_breaker.closed");
        let sink = Sink::builder(TEST_ID)
            .clock(SimpleClock::new_frozen())
            .processors(vec![Arc::new(SlowProbeProcessor(control.clone())), Arc::new(closed.clone())])
            .build();
        let context = ResilienceContext::<String, String>::new(control.to_clock()).sink(sink);
        let on_closed_duration = Arc::new(Mutex::new(None));
        let on_closed_duration_clone = Arc::clone(&on_closed_duration);
        let service = Breaker::layer("test_breaker", &context)
            .recovery_with(|output: &String, _| {
                if output == "fail" {
                    RecoveryInfo::retry()
                } else {
                    RecoveryInfo::never()
                }
            })
            .rejected_input(|_, _| "rejected".to_string())
            .min_throughput(1)
            .half_open_mode(HalfOpenMode::quick())
            .on_closed(move |_, args| *on_closed_duration_clone.lock().unwrap() = Some(args.open_duration()))
            .layer(Execute::new(|input: String| async move { input }));

        // The failure opens the circuit, and the successful probe after the break duration closes it.
        block_on(service.execute("fail".to_string()));
        control.advance(DEFAULT_BREAK_DURATION);
        block_on(service.execute("success".to_string()));

        let open_duration = closed
            .single_event()
            .dimensions()
            .into_iter()
            .find(|(key, _)| key == "resilience.circuit_breaker.open.duration")
            .map(|(_, value)| value);
        assert_eq!(
            (open_duration, *on_closed_duration.lock().unwrap()),
            (Some(Value::from(DEFAULT_BREAK_DURATION.as_secs())), Some(DEFAULT_BREAK_DURATION))
        );
    }

    /// Advances the clock by one minute when it processes a probe event.
    struct SlowProbeProcessor(ClockControl);

    impl EventProcessor for SlowProbeProcessor {
        fn is_interested(&self, description: &EventDescription) -> bool {
            description.name() == "seatbelt.circuit_breaker.probe"
        }

        fn process(&self, _: &EventView<'_>) {
            self.0.advance(Duration::from_mins(1));
        }

        fn flush(&self) -> Result<(), FlushError> {
            Ok(())
        }
    }

    fn create_ready_breaker_layer(clock: &Clock) -> BreakerLayer<String, String, Set, Set> {
        let context = ResilienceContext::<String, String>::new(clock.clone()).name("test_pipeline");
        Breaker::layer("test_breaker", &context)
            .recovery_with(|output, _| {
                if output.contains("error") {
                    RecoveryInfo::retry()
                } else {
                    RecoveryInfo::never()
                }
            })
            .rejected_input(|_, _| "circuit is open".to_string())
    }
    #[test]
    fn breaker_future_debug_contains_type_name() {
        let future = BreakerFuture::<String> {
            inner: Box::pin(async { "test".to_string() }),
        };

        let debug_output = format!("{future:?}");

        assert!(debug_output.contains("BreakerFuture"));
    }
    #[test]
    fn poll_ready_propagates_inner_error() {
        block_on(async {
            let context = ResilienceContext::<String, Result<String, String>>::new(Clock::new_frozen()).name("test");
            let layer = Breaker::layer("test_breaker", &context)
                .recovery_with(|_, _| RecoveryInfo::never())
                .rejected_input(|_, _| Ok("rejected".to_string()));

            let mut service = layer.layer(FailReadyService);

            poll_fn(|cx| tower_service::Service::poll_ready(&mut service, cx))
                .await
                .unwrap_err();
        });
    }
}
