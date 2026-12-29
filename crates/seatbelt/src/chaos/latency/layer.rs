// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use std::borrow::Cow;
use std::marker::PhantomData;
use std::ops::Range;
use std::sync::Arc;
use std::time::Duration;

use layered::Layer;

use crate::ResilienceContext;
use crate::chaos::latency::*;
use crate::rnd::Rnd;
use crate::typestates::{NotSet, Set};
use crate::utils::{EnableIf, TelemetryHelper};

/// Configures latency injection middleware.
///
/// [`Latency::layer`](crate::chaos::latency::Latency::layer) creates this builder.
/// Its type state makes these properties required:
///
/// - [`rate`][LatencyLayer::rate] or [`rate_with`][LatencyLayer::rate_with]:
///   sets the injection rate.
/// - [`latency`][LatencyLayer::latency], [`latency_with`][LatencyLayer::latency_with], or
///   [`latency_range`][LatencyLayer::latency_range]:
///   sets the delay.
///
/// See the [latency module][crate::chaos::latency] for examples.
///
/// # Type state
///
/// - `S1` records whether the injection rate is set.
/// - `S2` records whether the delay is set.
#[derive(Debug)]
pub struct LatencyLayer<In, Out, S1 = Set, S2 = Set> {
    context: ResilienceContext<In, Out>,
    rate: Option<LatencyRate<In>>,
    latency_duration: Option<LatencyDuration<In>>,
    enable_if: EnableIf<In>,
    telemetry: TelemetryHelper,
    pub(crate) rnd: Rnd,
    _state: PhantomData<fn(In, S1, S2) -> Out>,
}

impl<In, Out> LatencyLayer<In, Out, NotSet, NotSet> {
    #[must_use]
    pub(crate) fn new(name: Cow<'static, str>, context: &ResilienceContext<In, Out>) -> Self {
        Self {
            context: context.clone(),
            rate: None,
            latency_duration: None,
            enable_if: EnableIf::default(),
            telemetry: context.create_telemetry(name),
            rnd: Rnd::default(),
            _state: PhantomData,
        }
    }
}

impl<In, Out, S1, S2> LatencyLayer<In, Out, S1, S2> {
    /// Sets a callback that calculates the injection rate for each request.
    ///
    /// The function receives the input and [`LatencyRateArgs`].
    /// It returns a value in `[0.0, 1.0]`.
    /// Values outside the range are clamped.
    ///
    /// The rate can depend on the request or external state.
    #[must_use]
    pub fn rate_with(mut self, rate_fn: impl Fn(&In, LatencyRateArgs) -> f64 + Send + Sync + 'static) -> LatencyLayer<In, Out, Set, S2> {
        self.rate = Some(LatencyRate::new(rate_fn));
        self.into_state::<Set, S2>()
    }

    /// Sets the rate for adding latency before the inner service call.
    ///
    /// The value is clamped to `[0.0, 1.0]`.
    #[must_use]
    pub fn rate(self, rate: f64) -> LatencyLayer<In, Out, Set, S2> {
        let clamped = rate.clamp(0.0, 1.0);
        self.rate_with(move |_, _| clamped)
    }

    /// Sets a callback that calculates the delay for each request.
    ///
    /// The function receives the input and [`LatencyDurationArgs`].
    /// It returns the delay before the inner service call.
    #[must_use]
    pub fn latency_with(
        mut self,
        latency_fn: impl Fn(&In, LatencyDurationArgs) -> Duration + Send + Sync + 'static,
    ) -> LatencyLayer<In, Out, S1, Set> {
        self.latency_duration = Some(LatencyDuration::new(latency_fn));
        self.into_state::<S1, Set>()
    }

    /// Sets a fixed delay before the inner service call.
    #[must_use]
    pub fn latency(self, duration: Duration) -> LatencyLayer<In, Out, S1, Set> {
        self.latency_with(move |_, _| duration)
    }

    /// Selects a uniform random delay from the given range.
    ///
    /// The range is `[range.start, range.end)`.
    /// Equal bounds act like [`latency(range.start)`][LatencyLayer::latency].
    ///
    /// # Panics
    ///
    /// Panics if `range.start > range.end`.
    #[must_use]
    pub fn latency_range(mut self, range: Range<Duration>) -> LatencyLayer<In, Out, S1, Set> {
        let span = range.end.checked_sub(range.start).expect("latency_range requires start <= end");

        if span == Duration::ZERO {
            return self.latency(range.start);
        }

        let rnd = self.rnd.clone();

        self.latency_duration = Some(LatencyDuration::new(move |_, _| range.start + span.mul_f64(rnd.next_f64())));
        self.into_state::<S1, Set>()
    }

    /// Applies a [`LatencyConfig`] to this layer.
    ///
    /// This sets the [`rate`][LatencyLayer::rate],
    /// [`latency`][LatencyLayer::latency] (or
    /// [`latency_range`][LatencyLayer::latency_range] when
    /// [`max_latency`][LatencyConfig::max_latency] is set), and
    /// [`enable`][LatencyLayer::enable] properties from the configuration.
    ///
    /// If `max_latency` is not greater than `latency`, the layer uses a fixed delay.
    ///
    /// One `config()` call sets both type state parameters to [`Set`].
    #[must_use]
    pub fn config(self, config: &LatencyConfig) -> LatencyLayer<In, Out, Set, Set> {
        let with_rate = self.rate(config.rate).enable(config.enabled);
        match config.max_latency {
            // #[gamma::skip(relational.gt_to_ge, reason = "latency_range with equal bounds delegates to the same fixed latency.")]
            Some(max) if max > config.latency => with_rate.latency_range(config.latency..max),
            _ => with_rate.latency(config.latency),
        }
    }

    /// Enables latency middleware when a condition is true.
    ///
    /// If the condition is false, the request runs without added latency.
    /// The `is_enabled` function receives the input.
    ///
    /// Default: Enabled
    #[must_use]
    pub fn enable_if(mut self, is_enabled: impl Fn(&In) -> bool + Send + Sync + 'static) -> Self {
        self.enable_if = EnableIf::custom(is_enabled);
        self
    }

    /// Enables or disables the latency middleware.
    ///
    /// If disabled, requests run without added latency.
    /// This call replaces the previous condition.
    #[must_use]
    pub fn enable(mut self, enabled: bool) -> Self {
        self.enable_if = EnableIf::new(enabled);
        self
    }
}

impl<In, Out, S> Layer<S> for LatencyLayer<In, Out, Set, Set> {
    type Service = Latency<In, Out, S>;

    fn layer(&self, inner: S) -> Self::Service {
        let shared = LatencyShared::new(
            self.context.get_clock().clone(),
            self.rate.clone().expect("enforced by the type state pattern"),
            self.enable_if.clone(),
            self.latency_duration.clone().expect("enforced by the type state pattern"),
            self.rnd.clone(),
            self.telemetry.clone(),
        );

        Latency {
            shared: Arc::new(shared),
            inner,
        }
    }
}

impl<In, Out, S1, S2> LatencyLayer<In, Out, S1, S2> {
    fn into_state<T1, T2>(self) -> LatencyLayer<In, Out, T1, T2> {
        LatencyLayer {
            context: self.context,
            rate: self.rate,
            latency_duration: self.latency_duration,
            enable_if: self.enable_if,
            telemetry: self.telemetry,
            rnd: self.rnd,
            _state: PhantomData,
        }
    }
}

#[cfg_attr(coverage_nightly, coverage(off))]
#[cfg(test)]
#[expect(
    clippy::float_cmp,
    reason = "exact float comparisons are intentional in these clamping/boundary tests"
)]
mod tests {
    use std::fmt::Debug;

    use layered::Execute;
    use tick::Clock;

    use super::*;

    #[test]
    fn equal_latency_bounds_do_not_consume_random_stream() {
        let count = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let captured = std::sync::Arc::clone(&count);
        let context = create_test_context();
        let mut layer = LatencyLayer::new("equal".into(), &context);
        layer.rnd = Rnd::new_function(move || {
            captured.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            0.5
        });
        let duration = Duration::from_millis(7);
        let layer = layer.latency_range(duration..duration);
        assert_eq!(
            layer.latency_duration.unwrap().call(&"input".to_owned(), LatencyDurationArgs {}),
            duration
        );
        assert_eq!(count.load(std::sync::atomic::Ordering::Relaxed), 0);
    }

    #[test]
    fn new_needs_rate_and_latency() {
        let context = create_test_context();
        let layer: LatencyLayer<_, _, NotSet, NotSet> = LatencyLayer::new("test_latency".into(), &context);

        assert!(layer.rate.is_none());
        assert!(layer.latency_duration.is_none());
    }

    #[test]
    fn rate_ensure_set_correctly() {
        let context = create_test_context();
        let layer: LatencyLayer<_, _, Set, NotSet> = LatencyLayer::new("test".into(), &context).rate(0.5);

        assert!(layer.rate.is_some());
    }

    #[test]
    fn rate_clamps_below_zero() {
        let context = create_test_context();
        let layer: LatencyLayer<_, _, Set, NotSet> = LatencyLayer::new("test".into(), &context).rate(-0.1);
        let rate = layer.rate.unwrap().call(&"test".to_string(), LatencyRateArgs {});
        assert_eq!(rate, 0.0);
    }

    #[test]
    fn rate_clamps_above_one() {
        let context = create_test_context();
        let layer: LatencyLayer<_, _, Set, NotSet> = LatencyLayer::new("test".into(), &context).rate(1.1);
        let rate = layer.rate.unwrap().call(&"test".to_string(), LatencyRateArgs {});
        assert_eq!(rate, 1.0);
    }

    #[test]
    fn rate_boundary_zero_ok() {
        let context = create_test_context();
        let layer: LatencyLayer<_, _, Set, NotSet> = LatencyLayer::new("test".into(), &context).rate(0.0);
        let rate = layer.rate.unwrap().call(&"test".to_string(), LatencyRateArgs {});
        assert_eq!(rate, 0.0);
    }

    #[test]
    fn rate_boundary_one_ok() {
        let context = create_test_context();
        let layer: LatencyLayer<_, _, Set, NotSet> = LatencyLayer::new("test".into(), &context).rate(1.0);
        let rate = layer.rate.unwrap().call(&"test".to_string(), LatencyRateArgs {});
        assert_eq!(rate, 1.0);
    }

    #[test]
    fn latency_with_ensure_set_correctly() {
        let context = create_test_context();
        let layer: LatencyLayer<_, _, NotSet, Set> =
            LatencyLayer::new("test".into(), &context).latency_with(|_input, _args| Duration::from_millis(100));

        assert!(layer.latency_duration.is_some());
    }

    #[test]
    fn latency_ensure_set_correctly() {
        let context = create_test_context();
        let layer: LatencyLayer<_, _, NotSet, Set> = LatencyLayer::new("test".into(), &context).latency(Duration::from_millis(100));

        assert!(layer.latency_duration.is_some());
    }

    #[test]
    fn latency_range_ensure_set_correctly() {
        let context = create_test_context();
        let layer: LatencyLayer<_, _, NotSet, Set> =
            LatencyLayer::new("test".into(), &context).latency_range(Duration::from_millis(100)..Duration::from_millis(500));

        assert!(layer.latency_duration.is_some());
    }

    #[test]
    #[should_panic(expected = "latency_range requires start <= end")]
    fn latency_range_panics_on_invalid_range() {
        let context = create_test_context();
        let _layer: LatencyLayer<_, _, NotSet, Set> =
            LatencyLayer::new("test".into(), &context).latency_range(Duration::from_millis(500)..Duration::from_millis(100));
    }

    #[test]
    fn latency_range_equal_bounds_delegates_to_latency() {
        let context = create_test_context();
        let layer: LatencyLayer<_, _, NotSet, Set> =
            LatencyLayer::new("test".into(), &context).latency_range(Duration::from_millis(100)..Duration::from_millis(100));

        assert!(layer.latency_duration.is_some());
        let duration = layer.latency_duration.unwrap().call(&"test".to_string(), LatencyDurationArgs {});
        assert_eq!(duration, Duration::from_millis(100));
    }

    #[test]
    fn latency_range_non_equal_bounds_uses_random_duration() {
        let context = create_test_context();
        let mut layer: LatencyLayer<String, String, NotSet, NotSet> = LatencyLayer::new("test".into(), &context);
        layer.rnd = Rnd::new_fixed(0.5);
        let layer: LatencyLayer<_, _, NotSet, Set> = layer.latency_range(Duration::from_millis(100)..Duration::from_millis(500));

        assert!(layer.latency_duration.is_some());
        let duration = layer.latency_duration.unwrap().call(&"test".to_string(), LatencyDurationArgs {});
        // With rnd fixed at 0.5: start(100ms) + span(400ms) * 0.5 = 300ms
        assert_eq!(duration, Duration::from_millis(300));
    }

    #[test]
    fn config_applies_all_settings() {
        let context = create_test_context();
        let config = LatencyConfig {
            enabled: false,
            rate: 0.75,
            latency: Duration::from_millis(200),
            max_latency: None,
        };
        let layer: LatencyLayer<_, _, Set, Set> = LatencyLayer::new("test".into(), &context).config(&config);

        assert!(!layer.enable_if.call(&"input".to_owned()));
        assert_eq!(layer.rate.unwrap().call(&"input".to_owned(), LatencyRateArgs {}), 0.75);
        assert_eq!(
            layer.latency_duration.unwrap().call(&"input".to_owned(), LatencyDurationArgs {}),
            Duration::from_millis(200)
        );
    }

    #[test]
    fn config_with_max_latency_applies_range() {
        let context = create_test_context();
        let mut layer: LatencyLayer<String, String, NotSet, NotSet> = LatencyLayer::new("test".into(), &context);
        layer.rnd = Rnd::new_fixed(0.5);
        let config = LatencyConfig {
            enabled: true,
            rate: 0.5,
            latency: Duration::from_millis(100),
            max_latency: Some(Duration::from_millis(500)),
        };
        let layer: LatencyLayer<_, _, Set, Set> = layer.config(&config);

        // With rnd fixed at 0.5: start(100ms) + span(400ms) * 0.5 = 300ms
        let duration = layer.latency_duration.unwrap().call(&"test".to_string(), LatencyDurationArgs {});
        assert_eq!(duration, Duration::from_millis(300));
    }

    #[test]
    fn config_with_max_latency_equal_to_latency_uses_fixed() {
        let context = create_test_context();
        let config = LatencyConfig {
            enabled: true,
            rate: 0.5,
            latency: Duration::from_millis(100),
            max_latency: Some(Duration::from_millis(100)),
        };
        let layer: LatencyLayer<_, _, Set, Set> = LatencyLayer::new("test".into(), &context).config(&config);

        let duration = layer.latency_duration.unwrap().call(&"test".to_string(), LatencyDurationArgs {});
        assert_eq!(duration, Duration::from_millis(100));
    }

    #[test]
    fn config_with_max_latency_less_than_latency_uses_fixed() {
        let context = create_test_context();
        let config = LatencyConfig {
            enabled: true,
            rate: 0.5,
            latency: Duration::from_millis(200),
            max_latency: Some(Duration::from_millis(50)),
        };
        let layer: LatencyLayer<_, _, Set, Set> = LatencyLayer::new("test".into(), &context).config(&config);

        let duration = layer.latency_duration.unwrap().call(&"test".to_string(), LatencyDurationArgs {});
        assert_eq!(duration, Duration::from_millis(200));
    }

    #[test]
    fn enable_if_ok() {
        let layer: LatencyLayer<_, _, Set, Set> = create_ready_layer().enable_if(|input| matches!(input.as_ref(), "enable"));

        assert!(layer.enable_if.call(&"enable".to_string()));
        assert!(!layer.enable_if.call(&"disable".to_string()));
    }

    #[test]
    fn enable_false_ok() {
        let layer: LatencyLayer<_, _, Set, Set> = create_ready_layer().enable(false);

        assert!(!layer.enable_if.call(&"whatever".to_string()));
    }

    #[test]
    fn enable_true_ok() {
        let layer: LatencyLayer<_, _, Set, Set> = create_ready_layer().enable(false).enable(true);

        assert!(layer.enable_if.call(&"whatever".to_string()));
    }

    #[test]
    fn rate_when_ready_ok() {
        let layer: LatencyLayer<_, _, Set, Set> = create_ready_layer().rate(0.99);

        let rate = layer.rate.unwrap().call(&"test".to_string(), LatencyRateArgs {});
        assert_eq!(rate, 0.99);
    }

    #[test]
    fn rate_with_ensure_set_correctly() {
        let context = create_test_context();
        let layer: LatencyLayer<_, _, Set, NotSet> = LatencyLayer::new("test".into(), &context).rate_with(|_input, _args| 0.42);

        assert!(layer.rate.is_some());
    }

    #[test]
    fn rate_with_receives_input() {
        let context = create_test_context();
        let layer: LatencyLayer<_, _, Set, NotSet> =
            LatencyLayer::new("test".into(), &context).rate_with(|input, _args| if input.starts_with("high") { 1.0 } else { 0.0 });

        let rate_fn = layer.rate.unwrap();
        assert_eq!(rate_fn.call(&"high_priority".to_string(), LatencyRateArgs {}), 1.0);
        assert_eq!(rate_fn.call(&"low_priority".to_string(), LatencyRateArgs {}), 0.0);
    }

    #[test]
    fn rate_with_when_ready_ok() {
        let layer: LatencyLayer<_, _, Set, Set> = create_ready_layer().rate_with(|_, _| 0.75);

        assert!(layer.rate.is_some());
    }

    #[test]
    fn latency_with_when_ready_ok() {
        let layer: LatencyLayer<_, _, Set, Set> = create_ready_layer().latency_with(|_, _| Duration::from_millis(50));

        assert!(layer.latency_duration.is_some());
    }

    #[test]
    fn layer_ok() {
        let _layered = create_ready_layer().layer(Execute::new(|input: String| async move { input }));
    }

    #[test]
    fn static_assertions() {
        static_assertions::assert_impl_all!(LatencyLayer<String, String, Set, Set>: Layer<String>);
        static_assertions::assert_not_impl_all!(LatencyLayer<String, String, Set, NotSet>: Layer<String>);
        static_assertions::assert_not_impl_all!(LatencyLayer<String, String, NotSet, Set>: Layer<String>);
        static_assertions::assert_impl_all!(LatencyLayer<String, String, Set, Set>: Debug);
    }

    fn create_test_context() -> ResilienceContext<String, String> {
        ResilienceContext::new(Clock::new_frozen()).name("test_pipeline")
    }

    fn create_ready_layer() -> LatencyLayer<String, String, Set, Set> {
        LatencyLayer::new("test".into(), &create_test_context())
            .rate(0.5)
            .latency(Duration::from_millis(100))
    }
}
