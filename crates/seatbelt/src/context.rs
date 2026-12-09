// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use std::borrow::Cow;

use observed::{Sink, Text};
use thread_aware::{Thread, ThreadAware};
use tick::Clock;

pub(crate) const DEFAULT_CONTEXT_NAME: &str = "default";

/// Holds shared data for a resilience pipeline.
///
/// Pass one `ResilienceContext` to all middleware in a pipeline.
/// The middleware then shares one clock and one telemetry configuration.
#[derive(Debug)]
#[non_exhaustive]
pub struct ResilienceContext<In, Out> {
    clock: Clock,
    name: Text,
    sink: Sink,
    _in: std::marker::PhantomData<fn() -> In>,
    _out: std::marker::PhantomData<fn() -> Out>,
}

impl<In, Out> ThreadAware for ResilienceContext<In, Out> {
    fn relocate(&mut self, source: Option<&Thread>, destination: &Thread) {
        self.clock.relocate(source, destination);
        // #[gamma::skip(stmt.delete_call, reason = "Sink's only field has thread_aware(skip), so its derived relocation is a no-op.")]
        self.sink.relocate(source, destination);
    }
}

impl<In, Out> ResilienceContext<In, Out> {
    /// Creates a context with a clock and the name `default`.
    pub fn new(clock: impl AsRef<Clock>) -> Self {
        Self {
            clock: clock.as_ref().clone(),
            name: Text::from(DEFAULT_CONTEXT_NAME),
            sink: Sink::noop(),
            _in: std::marker::PhantomData,
            _out: std::marker::PhantomData,
        }
    }

    /// Returns the clock for timing operations.
    #[must_use]
    #[cfg(any(
        feature = "retry",
        feature = "breaker",
        feature = "timeout",
        feature = "hedging",
        feature = "chaos-latency",
        test
    ))]
    pub(crate) fn get_clock(&self) -> &Clock {
        &self.clock
    }

    /// Sets the pipeline name for telemetry.
    ///
    /// Use `snake_case` for the name.
    #[must_use]
    pub fn name(mut self, name: impl Into<Cow<'static, str>>) -> Self {
        self.name = Text::from(name.into());
        self
    }

    /// Sets the `observed` sink that receives the telemetry events of the middleware.
    #[must_use]
    pub fn observed(mut self, sink: Sink) -> Self {
        self.sink = sink;
        self
    }

    #[cfg(any(
        feature = "retry",
        feature = "breaker",
        feature = "timeout",
        feature = "fallback",
        feature = "hedging",
        feature = "chaos-injection",
        feature = "chaos-latency",
        test
    ))]
    pub(crate) fn create_telemetry(&self, strategy_name: Cow<'static, str>) -> crate::utils::TelemetryHelper {
        crate::utils::TelemetryHelper {
            sink: self.sink.clone(),
            pipeline_name: self.name.clone(),
            strategy_name: Text::from(strategy_name),
        }
    }
}

impl<In, Out> Clone for ResilienceContext<In, Out> {
    fn clone(&self) -> Self {
        Self {
            clock: self.clock.clone(),
            name: self.name.clone(),
            sink: self.sink.clone(),
            _in: std::marker::PhantomData,
            _out: std::marker::PhantomData,
        }
    }
}

#[cfg_attr(coverage_nightly, coverage(off))]
#[cfg(test)]
mod tests {

    use super::*;

    #[test]
    fn context_can_be_relocated_between_numa_nodes() {
        let mut ctx = ResilienceContext::<(), ()>::new(tick::Clock::new_frozen());
        let (source, destination) = thread_aware::Relocator::between_numa_nodes().relocate(&mut ctx);

        assert_ne!(source.unwrap().numa_node(), destination.numa_node());
        let _ = ctx.get_clock().system_time();
    }

    #[test]
    fn test_new_with_clock_sets_default_pipeline_name() {
        let clock = tick::Clock::new_frozen();
        let ctx = ResilienceContext::<(), ()>::new(clock);
        let telemetry = ctx.create_telemetry("test".into());
        assert_eq!(telemetry.pipeline_name.as_str(), DEFAULT_CONTEXT_NAME);
        // Make sure that the clock is accessible. Relative timestamps do not need to be monotonic.
        let _ = ctx.get_clock().system_time();
    }

    #[test]
    fn test_name_with_custom_value_sets_name_and_is_owned() {
        let clock = tick::Clock::new_frozen();
        let ctx = ResilienceContext::<(), ()>::new(clock).name(String::from("custom_pipeline"));
        let telemetry = ctx.create_telemetry("test".into());
        assert_eq!(telemetry.pipeline_name.as_str(), "custom_pipeline");
        assert!(matches!(telemetry.pipeline_name, Text::Shared(_)));
    }
}
