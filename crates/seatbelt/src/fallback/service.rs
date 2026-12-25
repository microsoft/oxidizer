// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use std::borrow::Cow;
use std::fmt::Debug;
#[cfg(any(feature = "tower-service", test))]
use std::pin::Pin;
use std::sync::Arc;
#[cfg(any(feature = "tower-service", test))]
use std::task::{Context, Poll};

#[cfg(test)]
use futures::executor::block_on;
use layered::Service;
use observed::emit;

use super::telemetry::FallbackEvent;
use crate::ResilienceContext;
use crate::fallback::*;
use crate::typestates::NotSet;
use crate::utils::EnableIf;

/// Replaces invalid output from an inner service.
///
/// `Fallback` uses [`should_fallback`][FallbackLayer::should_fallback] to inspect output.
/// If the predicate returns `true`, a fallback action creates replacement output.
///
/// Call [`Fallback::layer`] to create a [`FallbackLayer`].
/// Use its builder methods to configure the fallback.
///
/// See the [fallback module] for examples.
///
/// [fallback module]: crate::fallback
#[derive(Debug)]
pub struct Fallback<In, Out, S> {
    pub(super) shared: Arc<FallbackShared<In, Out>>,
    pub(super) inner: S,
}

/// Shared configuration for [`Fallback`] middleware.
///
/// An `Arc` stores this value so that cloning the service is inexpensive.
#[derive(Debug)]
pub(crate) struct FallbackShared<In, Out> {
    pub(crate) enable_if: EnableIf<In>,
    pub(crate) should_fallback: ShouldFallback<Out>,
    pub(crate) fallback_action: FallbackAction<Out>,
    pub(crate) telemetry: crate::utils::TelemetryHelper,
}

impl<In, Out, S: Clone> Clone for Fallback<In, Out, S> {
    fn clone(&self) -> Self {
        Self {
            shared: Arc::clone(&self.shared),
            inner: self.inner.clone(),
        }
    }
}

impl<In, Out> Fallback<In, Out, ()> {
    /// Creates a [`FallbackLayer`] that configures fallback middleware.
    ///
    /// Set these required properties before you build a service:
    /// [`should_fallback`][FallbackLayer::should_fallback] and one of
    /// [`fallback`][FallbackLayer::fallback] /
    /// [`fallback_async`][FallbackLayer::fallback_async].
    ///
    /// The `name` identifies the fallback strategy in telemetry.
    /// The `context` provides configuration that middleware can share.
    ///
    /// # Example
    ///
    /// ```rust
    /// # use layered::{Execute, Stack};
    /// # use tick::Clock;
    /// # use seatbelt::ResilienceContext;
    /// use seatbelt::fallback::Fallback;
    ///
    /// # fn example(context: ResilienceContext<String, String>) {
    /// let fallback_layer = Fallback::layer("my_fallback", &context)
    ///     .should_fallback(|output: &String| output == "bad")
    ///     .fallback(|_output: String, _args| "replacement".to_string());
    /// # }
    /// ```
    ///
    /// See the [fallback module] for more examples.
    ///
    /// [fallback module]: crate::fallback
    pub fn layer(name: impl Into<Cow<'static, str>>, context: &ResilienceContext<In, Out>) -> FallbackLayer<In, Out, NotSet, NotSet> {
        FallbackLayer::new(name.into(), context)
    }
}

// IMPORTANT: The `layered::Service` impl below and the `tower_service::Service` impl further
// down in this file contain logic-equivalent orchestration code. Any change to the `execute`
// body MUST be mirrored in the `call` body, and vice versa. See crate-level AGENTS.md.
impl<In, Out, S> Service<In> for Fallback<In, Out, S>
where
    In: Send,
    Out: Send + 'static,
    S: Service<In, Out = Out>,
{
    type Out = Out;

    async fn execute(&self, input: In) -> Self::Out {
        if !self.shared.enable_if.call(&input) {
            return self.inner.execute(input).await;
        }

        let output = self.inner.execute(input).await;

        if !self.shared.should_fallback.call(&output) {
            return output;
        }

        self.shared.handle_fallback(output).await
    }
}

/// Future returned by [`Fallback`] when used as a tower [`Service`](tower_service::Service).
#[cfg(any(feature = "tower-service", test))]
pub struct FallbackFuture<Out> {
    inner: Pin<Box<dyn Future<Output = Out> + Send>>,
}

#[cfg(any(feature = "tower-service", test))]
impl<Out> Debug for FallbackFuture<Out> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FallbackFuture").finish_non_exhaustive()
    }
}

#[cfg(any(feature = "tower-service", test))]
impl<Out> Future for FallbackFuture<Out> {
    type Output = Out;

    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        self.inner.as_mut().poll(cx)
    }
}

// IMPORTANT: The `tower_service::Service` impl below and the `layered::Service` impl above
// contain logic-equivalent orchestration code. Any change to the `call` body MUST be mirrored
// in the `execute` body, and vice versa. See crate-level AGENTS.md.
#[cfg(any(feature = "tower-service", test))]
impl<Req, Res, Err, S> tower_service::Service<Req> for Fallback<Req, Result<Res, Err>, S>
where
    Err: Send + 'static,
    Req: Send + 'static,
    Res: Send + 'static,
    S: tower_service::Service<Req, Response = Res, Error = Err> + Send + Sync + 'static,
    S::Future: Send + 'static,
{
    type Response = Res;
    type Error = Err;
    type Future = FallbackFuture<Result<Res, Err>>;

    fn poll_ready(&mut self, cx: &mut Context<'_>) -> Poll<Result<(), Self::Error>> {
        self.inner.poll_ready(cx)
    }

    fn call(&mut self, req: Req) -> Self::Future {
        if !self.shared.enable_if.call(&req) {
            let future = self.inner.call(req);
            return FallbackFuture { inner: Box::pin(future) };
        }

        let shared = Arc::clone(&self.shared);
        let future = self.inner.call(req);

        FallbackFuture {
            inner: Box::pin(async move {
                let output = future.await;

                if !shared.should_fallback.call(&output) {
                    return output;
                }

                shared.handle_fallback(output).await
            }),
        }
    }
}

impl<In, Out: Send + 'static> FallbackShared<In, Out> {
    async fn handle_fallback(&self, output: Out) -> Out {
        let new_output = self.fallback_action.call(output, FallbackActionArgs {}).await;

        emit!(self.telemetry.sink, FallbackEvent::new(&self.telemetry));

        new_output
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
    fn fallback_emits_event() {
        block_on(async {
            let (sink, processor) = test_emitter(TEST_ID);
            let context = ResilienceContext::new(tick::Clock::new_frozen()).sink(sink).name("test_pipeline");

            let stack = (
                Fallback::layer("test_fallback", &context)
                    .should_fallback(|output: &String| output == "bad")
                    .fallback(|_output: String, _args| "replaced".to_string()),
                Execute::new(|_input: String| async { "bad".to_string() }),
            );

            let service = stack.into_service();
            let _ = service.execute("test".to_string()).await;

            assert_eq!(
                processor.events(),
                [expected_event(
                    "seatbelt.fallback",
                    Severity::Warn,
                    "invalid output, using fallback",
                    "test_pipeline",
                    "test_fallback",
                    "fallback"
                )]
            );
        });
    }

    #[test]
    fn fallback_future_debug_contains_struct_name() {
        let future = FallbackFuture::<String> {
            inner: Box::pin(async { "test".to_string() }),
        };
        let debug_output = format!("{future:?}");

        assert!(debug_output.contains("FallbackFuture"));
    }

    #[test]
    fn poll_ready_propagates_inner_error() {
        block_on(async {
            let context = crate::ResilienceContext::<String, Result<String, String>>::new(tick::Clock::new_frozen()).name("test");
            let layer = Fallback::layer("test_fallback", &context)
                .should_fallback(|output: &Result<String, String>| output.is_err())
                .fallback(|_output, _args| Ok("fallback".to_string()));

            let mut service = layer.layer(FailReadyService);

            poll_fn(|cx| tower_service::Service::poll_ready(&mut service, cx))
                .await
                .unwrap_err();
        });
    }
}
