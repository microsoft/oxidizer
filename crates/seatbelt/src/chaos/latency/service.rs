// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use std::borrow::Cow;
use std::fmt::Debug;
#[cfg(any(feature = "tower-service", test))]
use std::pin::Pin;
#[cfg(test)]
use std::pin::pin;
use std::sync::Arc;
#[cfg(any(feature = "tower-service", test))]
use std::task::{Context, Poll};
use std::time::Duration;

#[cfg(test)]
use futures::FutureExt;
#[cfg(test)]
use futures::executor::block_on;
use layered::Service;
use observed::emit;

use super::telemetry::LatencyEvent;
use crate::ResilienceContext;
use crate::chaos::latency::*;
use crate::rnd::Rnd;
use crate::typestates::NotSet;
use crate::utils::EnableIf;

/// Adds latency at a configured rate before calling the inner service.
///
/// `Latency` compares a random number with the configured [`rate`][LatencyLayer::rate].
/// [`rate_with`][LatencyLayer::rate_with] can calculate the rate for each request.
/// When injection occurs, the middleware waits before it calls the inner service.
///
/// Call [`Latency::layer`] to create a [`LatencyLayer`].
/// Use its builder methods to configure latency.
///
/// See the [latency module] for examples.
///
/// [latency module]: crate::chaos::latency
#[derive(Debug)]
pub struct Latency<In, Out, S> {
    pub(super) shared: Arc<LatencyShared<In, Out>>,
    pub(super) inner: S,
}

/// Shared configuration for [`Latency`] middleware.
///
/// An `Arc` stores this value so that cloning the service is inexpensive.
#[derive(Debug)]
pub(crate) struct LatencyShared<In, Out> {
    pub(crate) clock: tick::Clock,
    pub(crate) rate: LatencyRate<In>,
    pub(crate) enable_if: EnableIf<In>,
    pub(crate) latency_duration: LatencyDuration<In>,
    pub(crate) rnd: Rnd,
    pub(crate) telemetry: crate::utils::TelemetryHelper,
    _out: std::marker::PhantomData<fn() -> Out>,
}

impl<In, Out, S: Clone> Clone for Latency<In, Out, S> {
    fn clone(&self) -> Self {
        Self {
            shared: Arc::clone(&self.shared),
            inner: self.inner.clone(),
        }
    }
}

impl<In, Out> Latency<In, Out, ()> {
    /// Creates a [`LatencyLayer`] that configures latency injection.
    ///
    /// Set these required properties before you build a service:
    /// [`rate`][LatencyLayer::rate] / [`rate_with`][LatencyLayer::rate_with]
    /// and one of
    /// [`latency`][LatencyLayer::latency] /
    /// [`latency_with`][LatencyLayer::latency_with] /
    /// [`latency_range`][LatencyLayer::latency_range].
    ///
    /// The `name` identifies the latency strategy in telemetry.
    /// The `context` provides configuration that middleware can share.
    ///
    /// # Example
    ///
    /// ```rust
    /// # use std::time::Duration;
    /// # use layered::{Execute, Stack};
    /// # use tick::Clock;
    /// # use seatbelt::ResilienceContext;
    /// use seatbelt::chaos::latency::Latency;
    ///
    /// # fn example(context: ResilienceContext<String, String>) {
    /// let latency_layer = Latency::layer("my_latency", &context)
    ///     .rate(0.1)
    ///     .latency(Duration::from_millis(200));
    /// # }
    /// ```
    ///
    /// See the [latency module] for more examples.
    ///
    /// [latency module]: crate::chaos::latency
    pub fn layer(name: impl Into<Cow<'static, str>>, context: &ResilienceContext<In, Out>) -> LatencyLayer<In, Out, NotSet, NotSet> {
        LatencyLayer::new(name.into(), context)
    }
}

// IMPORTANT: The `layered::Service` impl below and the `tower_service::Service` impl further
// down in this file contain logic-equivalent orchestration code. Any change to the `execute`
// body MUST be mirrored in the `call` body, and vice versa. See crate-level AGENTS.md.
impl<In, Out, S> Service<In> for Latency<In, Out, S>
where
    In: Send + 'static,
    Out: Send + 'static,
    S: Service<In, Out = Out>,
{
    type Out = Out;

    async fn execute(&self, input: In) -> Self::Out {
        if !self.shared.enable_if.call(&input) {
            return self.inner.execute(input).await;
        }

        if !self.shared.should_inject(&input) {
            return self.inner.execute(input).await;
        }

        let duration = self.shared.get_latency(&input);
        self.shared.handle_latency(duration);
        self.shared.clock.delay(duration).await;
        self.inner.execute(input).await
    }
}

/// Future returned by [`Latency`] when used as a tower [`Service`](tower_service::Service).
#[cfg(any(feature = "tower-service", test))]
pub struct LatencyFuture<Out> {
    inner: Pin<Box<dyn Future<Output = Out> + Send>>,
}

#[cfg(any(feature = "tower-service", test))]
impl<Out> Debug for LatencyFuture<Out> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LatencyFuture").finish_non_exhaustive()
    }
}

#[cfg(any(feature = "tower-service", test))]
impl<Out> Future for LatencyFuture<Out> {
    type Output = Out;

    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        self.inner.as_mut().poll(cx)
    }
}

// IMPORTANT: The `tower_service::Service` impl below and the `layered::Service` impl above
// contain logic-equivalent orchestration code. Any change to the `call` body MUST be mirrored
// in the `execute` body, and vice versa. See crate-level AGENTS.md.
#[cfg(any(feature = "tower-service", test))]
impl<Req, Res, Err, S> tower_service::Service<Req> for Latency<Req, Result<Res, Err>, S>
where
    Err: Send + 'static,
    Req: Send + 'static,
    Res: Send + 'static,
    S: tower_service::Service<Req, Response = Res, Error = Err> + Clone + Send + Sync + 'static,
    S::Future: Send + 'static,
{
    type Response = Res;
    type Error = Err;
    type Future = LatencyFuture<Result<Res, Err>>;

    fn poll_ready(&mut self, cx: &mut Context<'_>) -> Poll<Result<(), Self::Error>> {
        self.inner.poll_ready(cx)
    }

    fn call(&mut self, req: Req) -> Self::Future {
        if !self.shared.enable_if.call(&req) {
            let future = self.inner.call(req);
            return LatencyFuture { inner: Box::pin(future) };
        }

        if !self.shared.should_inject(&req) {
            let future = self.inner.call(req);
            return LatencyFuture { inner: Box::pin(future) };
        }

        let duration = self.shared.get_latency(&req);
        self.shared.handle_latency(duration);

        let shared = Arc::clone(&self.shared);
        let mut inner = self.inner.clone();

        LatencyFuture {
            inner: Box::pin(async move {
                shared.clock.delay(duration).await;
                inner.call(req).await
            }),
        }
    }
}

impl<In: Send + 'static, Out: Send + 'static> LatencyShared<In, Out> {
    fn should_inject(&self, input: &In) -> bool {
        let rate = self.rate.call(input, LatencyRateArgs {}).clamp(0.0, 1.0);
        self.rnd.next_f64() < rate
    }

    fn get_latency(&self, input: &In) -> Duration {
        self.latency_duration.call(input, LatencyDurationArgs {})
    }

    fn handle_latency(&self, duration: Duration) {
        emit!(self.telemetry.sink, LatencyEvent::new(&self.telemetry, duration));
    }
}

/// Creates [`LatencyShared`] for [`LatencyLayer::layer`].
impl<In, Out> LatencyShared<In, Out> {
    pub(super) fn new(
        clock: tick::Clock,
        rate: LatencyRate<In>,
        enable_if: EnableIf<In>,
        latency_duration: LatencyDuration<In>,
        rnd: Rnd,
        telemetry: crate::utils::TelemetryHelper,
    ) -> Self {
        Self {
            clock,
            rate,
            enable_if,
            latency_duration,
            rnd,
            telemetry,
            _out: std::marker::PhantomData,
        }
    }
}

#[cfg_attr(coverage_nightly, coverage(off))]
#[cfg(test)]
mod tests {
    use std::future::poll_fn;

    use layered::{Execute, Layer, Stack};
    use observed::Severity;
    use observed_testing::{TEST_ID, test_emitter};

    use super::*;
    use crate::testing::{FailReadyService, expected_event};

    #[test]
    fn latency_zero_random_boundary_does_not_inject_zero_rate() {
        let clock = tick::ClockControl::new().to_clock();
        let context = ResilienceContext::<(), ()>::new(&clock);
        let shared: LatencyShared<(), ()> = LatencyShared::new(
            clock,
            LatencyRate::new(|(): &(), _| 0.0),
            EnableIf::new(true),
            LatencyDuration::new(|(): &(), _| Duration::from_millis(1)),
            Rnd::new_fixed(0.0),
            context.create_telemetry("boundary".into()),
        );
        assert!(matches!(&shared.rnd, Rnd::Test(_)));
        assert!(!shared.should_inject(&()));
    }

    #[cfg_attr(miri, ignore)]
    #[tokio::test]
    async fn nonempty_latency_range_applies_sampled_duration() {
        let clock = tick::ClockControl::default().auto_advance_timers(true).to_clock();
        let context = ResilienceContext::new(&clock);
        let mut layer = Latency::layer("test_latency", &context).rate(1.0);
        layer.rnd = Rnd::new_fixed(0.5);
        let layer = layer.latency_range(Duration::from_millis(100)..Duration::from_millis(500));
        let stack = (layer, Execute::new(|input: String| async move { input }));
        let service = stack.into_service();
        let stopwatch = clock.stopwatch();

        let output = service.execute("original".to_string()).await;

        assert_eq!(output, "original".to_string());
        assert_eq!(stopwatch.elapsed(), Duration::from_millis(300));
    }

    // `block_on` and a controlled clock avoid starting Tokio's native I/O driver
    // under Miri with `--all-features`.
    #[test]
    fn latency_emits_event() {
        block_on(async {
            let (sink, processor) = test_emitter(TEST_ID);
            let clock = tick::ClockControl::default().auto_advance(Duration::from_millis(200)).to_clock();
            let context = ResilienceContext::new(&clock).sink(sink).name("test_pipeline");

            let stack = (
                Latency::layer("test_latency", &context)
                    .rate(1.0)
                    .latency(Duration::from_millis(100)),
                Execute::new(|input: String| async move { input }),
            );

            let service = stack.into_service();
            let _ = service.execute("test".to_string()).await;

            assert_eq!(
                processor.events(),
                [expected_event(
                    "seatbelt.chaos.latency",
                    Severity::Warn,
                    "chaos latency delays the call",
                    "test_pipeline",
                    "test_latency",
                    "chaos_latency"
                )
                .dimension("resilience.latency.ms", 100_u64)]
            );
        });
    }

    #[test]
    fn latency_future_returns_inner_output() {
        let future = LatencyFuture::<String> {
            inner: Box::pin(async { "test".to_string() }),
        };

        assert_eq!(block_on(future), "test");
    }

    #[test]
    fn no_latency_when_rnd_equals_rate() {
        let clock = tick::Clock::new_frozen();
        let context = ResilienceContext::new(&clock).name("boundary_test");

        let mut layer = Latency::layer("boundary_latency", &context)
            .rate(0.5)
            .latency(Duration::from_millis(100));

        // rnd returns exactly the rate value: 0.5 < 0.5 is false, so no latency.
        layer.rnd = crate::rnd::Rnd::new_fixed(0.5);

        let stack = (layer, Execute::new(|input: String| async move { input }));

        let service = stack.into_service();
        let future = service.execute("original".to_string());
        let output = pin!(future).now_or_never();
        assert_eq!(output, Some("original".to_string()));
    }

    #[test]
    fn poll_ready_propagates_inner_error() {
        block_on(async {
            let context = crate::ResilienceContext::<String, Result<String, String>>::new(tick::Clock::new_frozen()).name("test");
            let layer = Latency::layer("test_latency", &context)
                .rate(0.5)
                .latency(Duration::from_millis(100));

            let mut service = layer.layer(FailReadyService);

            poll_fn(|cx| tower_service::Service::poll_ready(&mut service, cx))
                .await
                .unwrap_err();
        });
    }
}
