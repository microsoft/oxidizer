// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Build an [`HttpClient`] around a custom transport.
//!
//! The transport handler performs the I/O for each request after the other pipeline handlers run.
//! Bundled transports, test fakes, and custom transports use the same integration types.
//!
//! [`create_builder`] returns an [`HttpClientBuilder`] for configuring the pipeline before calling
//! [`HttpClientBuilder::build`].

use std::borrow::Cow;
use std::fmt::Debug;

use bytesbuf::alloc::BufferAllocator;
use http_extensions::{HttpBodyBuilder, RequestHandler};
use observed::Sink;
use performables::arc::{Arc, PerThread};
use thread_aware::{ThreadAware, unaware};
use tick::Clock;

use crate::handlers::TransportHandler;
use crate::options::{ClientOptions, PoolIndex, TransportOptions};
use crate::tls::TlsOptions;
use crate::{HttpClient, HttpClientBuilder};

/// Threading model required by a custom transport.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ThreadAware)]
pub enum Isolation {
    /// Each runtime thread gets a pipeline. The factory runs once for each configured pool slot in
    /// that thread partition.
    Isolated,
    /// A single pipeline is shared across all runtime threads.
    Shared,
}

/// Names the runtime, transport, and I/O subsystem in client telemetry.
///
/// Use short, stable values because telemetry backends group request events by these labels.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TelemetryLabels {
    /// Async runtime name emitted as `fetch.runtime`.
    pub runtime: Cow<'static, str>,
    /// Transport name emitted as `fetch.transport`.
    pub transport: Cow<'static, str>,
    /// I/O subsystem name emitted as `fetch.io`.
    pub io: Cow<'static, str>,
}

/// Runtime-agnostic dependencies required by a custom-transport [`HttpClient`].
///
/// The caller supplies a [`Clock`](https://docs.rs/tick/latest/tick/struct.Clock.html), such as
/// `Clock::new_tokio()` or a controlled test clock. These dependencies do not select a runtime.
///
/// `Extras` defaults to `()`. It passes thread-aware dependencies to
/// [`CustomContext::extras`], such as a connection pool, credential provider, or runtime handle.
///
/// Request bodies and transport body builders use `allocator`.
/// Cloning dependencies clones the allocator handle.
#[derive(Debug, Clone, ThreadAware)]
pub struct CustomDeps<Extras = ()>
where
    Extras: ThreadAware + Send + Sync + Clone + 'static,
{
    /// Clock for timing operations and timeouts.
    pub clock: Clock,
    /// Allocator for HTTP body allocations.
    #[thread_aware(skip)]
    pub allocator: BufferAllocator,
    /// Sink for `observed` telemetry.
    pub sink: Sink,
    /// Extra dependencies copied to [`CustomContext::extras`].
    pub extras: Extras,
}

/// Per-pool-slot context handed to a user-supplied transport factory.
///
/// The client creates one [`CustomContext`] for each transport handler. It usually creates one for
/// each connection-pool slot on each thread. `Extras` is the same parameter as on [`CustomDeps`].
#[derive(Debug)]
#[non_exhaustive]
pub struct CustomContext<Extras = ()> {
    /// Builds response bodies with the client memory provider and response-body defaults.
    ///
    /// Use this builder for bodies that must inherit the options configured with
    /// [`HttpClientBuilder::response_body_options`](crate::HttpClientBuilder::response_body_options).
    /// A body built independently keeps its own policies.
    pub body_builder: HttpBodyBuilder,
    /// Clock for timing operations and timeouts inside the handler.
    pub clock: Clock,
    /// Sink for `observed` telemetry, cloned from [`CustomDeps::sink`].
    pub sink: Sink,
    /// Runtime name of the client: the `fetch.runtime` field of its events.
    pub runtime: Cow<'static, str>,
    /// Transport name of the client: the `fetch.transport` field of its events.
    pub transport: Cow<'static, str>,
    /// I/O subsystem name of the client: the `fetch.io` field of its events.
    pub io: Cow<'static, str>,
    /// Name of the client: the `http.client.name` field of its events.
    pub client_name: Cow<'static, str>,
    /// Index of the connection-pool slot that this handler serves.
    pub pool_index: PoolIndex,
    /// Caller-supplied extras, cloned from [`CustomDeps::extras`].
    pub extras: Extras,

    /// Transport-level options configured on the client.
    ///
    /// A custom transport can apply the connection timeout, keep-alive, supported HTTP versions,
    /// connection-pool size, and other transport options.
    pub options: TransportOptions,

    /// TLS configuration declared on the client.
    ///
    /// A custom HTTPS transport is responsible for applying these certificate, ALPN, and backend
    /// preferences. An HTTP-only transport can ignore them.
    pub tls: TlsOptions,
}

/// Creates a builder for an HTTP client backed by a custom transport handler.
///
/// `labels` identifies the client in telemetry through the `fetch.runtime`, `fetch.transport`, and
/// `fetch.io` fields of every request event. Use short, stable identifiers.
///
/// The client calls `factory` when it needs a handler for a pool slot. The factory receives the
/// slot [`CustomContext`] and returns the transport [`RequestHandler`]. The builder adds resilience,
/// telemetry, logging, and other pipeline layers above it.
///
/// `isolation` selects the transport threading model. See [`Isolation`].
///
/// `Extras` passes thread-aware dependencies from [`CustomDeps`] through [`CustomContext`] to
/// `factory`. Use the default `()` when the factory needs no extra dependencies.
///
/// Pass transport-specific options through `Extras`, not [`TransportOptions`]. This prevents a
/// transport from silently ignoring unsupported options.
///
/// The transport handler is responsible for TLS. It must negotiate TLS for `https://` requests.
/// For an HTTP-only transport, call [`HttpClientBuilder::insecure_allow_http`] and send only
/// `http://` requests.
///
/// # Examples
///
/// ```
/// # use fetch::custom::{create_builder, CustomContext, CustomDeps, Isolation, TelemetryLabels};
/// # use fetch::{HttpBodyBuilder, HttpError, HttpRequest, HttpResponse, HttpResponseBuilder};
/// # use http::StatusCode;
/// # use layered::Service;
/// /// Transport handler that ignores the request and returns a canned `200 OK`.
/// struct MyTransportHandler {
///     body_builder: HttpBodyBuilder,
/// }
///
/// impl Service<HttpRequest> for MyTransportHandler {
///     type Out = fetch::Result<HttpResponse>;
///
///     async fn execute(&self, _request: HttpRequest) -> Self::Out {
///         HttpResponseBuilder::new(&self.body_builder)
///             .status(StatusCode::OK)
///             .build()
///     }
/// }
///
/// # async fn example(deps: CustomDeps) -> Result<(), HttpError> {
/// let client = create_builder(
///     TelemetryLabels {
///         runtime: "my-runtime".into(),
///         transport: "my-transport".into(),
///         io: "my-io".into(),
///     },
///     |ctx: CustomContext| MyTransportHandler {
///         body_builder: ctx.body_builder,
///     },
///     Isolation::Shared,
///     deps,
/// )
/// .insecure_allow_http()
/// .build();
///
/// let response = client.get("http://example.com").fetch().await?;
/// assert_eq!(response.status(), StatusCode::OK);
/// # Ok(())
/// # }
/// ```
pub fn create_builder<F, R, Extras>(
    labels: TelemetryLabels,
    factory: F,
    isolation: Isolation,
    deps: impl Into<CustomDeps<Extras>>,
) -> HttpClientBuilder
where
    F: Fn(CustomContext<Extras>) -> R + Send + Sync + 'static,
    R: RequestHandler + 'static,
    Extras: ThreadAware + Send + Sync + Clone + 'static,
{
    // Erase the handler type once, then use the path shared with bundled transports.
    HttpClient::builder_custom_internal(labels, move |cx| TransportHandler::new(factory(cx)), isolation, deps.into())
}

impl HttpClient {
    /// Shared implementation used by the bundled Tokio and Arty transports.
    ///
    /// The transport factory receives a complete [`CustomContext`], including TLS options, and
    /// returns a type-erased [`TransportHandler`].
    pub(crate) fn builder_custom_internal<F, Extras>(
        labels: TelemetryLabels,
        factory: F,
        isolation: Isolation,
        deps: CustomDeps<Extras>,
    ) -> HttpClientBuilder
    where
        F: Fn(CustomContext<Extras>) -> TransportHandler + Send + Sync + 'static,
        Extras: ThreadAware + Send + Sync + Clone + 'static,
    {
        // Share the factory across threads. Copy `extras` into each new `CustomContext`.
        let factory = unaware(Arc::new(factory));
        // `new_with_data` takes a function pointer, which cannot capture the labels, so they go in
        // its data.
        let factory_labels = unaware(labels.clone());
        let runtime_name = labels.runtime;
        let transport_name = labels.transport;
        let io_name = labels.io;

        let transport = Transport {
            runtime_name,
            name: transport_name,
            io_name,
            clock: deps.clock.clone(),
            allocator: deps.allocator.clone(),
            sink: deps.sink.clone(),
            isolation,
            inner: Arc::new_with_data((deps, factory, factory_labels), |(deps, factory, labels)| {
                let transport: Box<dyn Fn(ClientOptions, PoolIndex) -> TransportHandler + Send + Sync> =
                    Box::new(move |options, pool_index| {
                        let context = CustomContext {
                            body_builder: create_body_builder(&deps.allocator, &deps.clock, &options),
                            clock: deps.clock.clone(),
                            sink: deps.sink.clone(),
                            runtime: labels.runtime.clone(),
                            transport: labels.transport.clone(),
                            io: labels.io.clone(),
                            client_name: options.client_name,
                            pool_index,
                            extras: deps.extras.clone(),
                            options: options.transport.clone(),
                            tls: options.tls.clone(),
                        };
                        factory(context)
                    });
                TransportFn::from(transport)
            }),
        };

        HttpClientBuilder::new(transport)
    }
}

type TransportFn = Arc<dyn Fn(ClientOptions, PoolIndex) -> TransportHandler + Send + Sync>;

#[derive(Clone, ThreadAware)]
pub(crate) struct Transport {
    #[thread_aware(skip)]
    runtime_name: Cow<'static, str>,
    #[thread_aware(skip)]
    name: Cow<'static, str>,
    #[thread_aware(skip)]
    io_name: Cow<'static, str>,
    inner: Arc<TransportFn, PerThread>,
    clock: Clock,
    #[thread_aware(skip)]
    allocator: BufferAllocator,
    sink: Sink,
    isolation: Isolation,
}

impl Transport {
    pub(crate) fn create_transport_handler(&self, options: ClientOptions, index: PoolIndex) -> TransportHandler {
        self.inner.as_ref()(options, index)
    }

    pub(crate) fn runtime(&self) -> &Cow<'static, str> {
        &self.runtime_name
    }

    pub(crate) fn name(&self) -> &Cow<'static, str> {
        &self.name
    }

    pub(crate) fn io(&self) -> &Cow<'static, str> {
        &self.io_name
    }

    pub(crate) fn clock(&self) -> &Clock {
        &self.clock
    }

    pub(crate) fn sink(&self) -> &Sink {
        &self.sink
    }

    pub(crate) fn isolation(&self) -> Isolation {
        self.isolation
    }

    pub(crate) fn create_body_builder(&self, options: &ClientOptions) -> HttpBodyBuilder {
        create_body_builder(&self.allocator, &self.clock, options)
    }
}

impl Debug for Transport {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct(std::any::type_name::<Self>())
            .field("runtime", &self.runtime_name)
            .field("transport", &self.name)
            .field("io", &self.io_name)
            .finish_non_exhaustive()
    }
}

pub(crate) fn create_body_builder(allocator: &BufferAllocator, clock: &Clock, options: &ClientOptions) -> HttpBodyBuilder {
    HttpBodyBuilder::new_in(allocator.clone(), clock).with_options(options.response_body_options)
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use std::panic::{RefUnwindSafe, UnwindSafe};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use http::StatusCode;
    use http_extensions::FakeHandler;
    use observed::Sink;
    use thread_aware::unaware;
    use tick::ClockControl;

    use super::{CustomContext, CustomDeps, Isolation, TelemetryLabels, create_builder};
    use crate::HttpResponseBuilder;
    use crate::pipeline::Pipeline;

    static_assertions::assert_impl_all!(
        TelemetryLabels: Send, Sync, Unpin, UnwindSafe, RefUnwindSafe
    );

    fn custom_deps() -> CustomDeps {
        CustomDeps {
            clock: ClockControl::new().to_clock(),
            allocator: bytesbuf::alloc::BufferAllocator::global(),
            sink: Sink::noop(),
            extras: (),
        }
    }

    fn ok_factory(_ctx: CustomContext) -> FakeHandler {
        FakeHandler::from_fn(|_req| HttpResponseBuilder::new_fake().status(StatusCode::OK).build())
    }

    #[test]
    fn create_builder_serves_requests_through_custom_pipeline() {
        futures::executor::block_on(async {
            // Select the minimal pipeline through the builder before sending a request.
            let client = create_builder(test_labels(), ok_factory, Isolation::Shared, custom_deps())
                .insecure_allow_http()
                .minimal_pipeline()
                .build();

            assert!(matches!(client.pipeline(), Pipeline::Minimal(_)));

            let response = client.get("http://example.com").fetch().await.unwrap();
            assert_eq!(response.status(), StatusCode::OK);
        });
    }

    #[test]
    fn isolated_runtime_uses_per_thread_handler() {
        futures::executor::block_on(async {
            // An isolated transport also serves requests in a single-thread runtime.
            let client = create_builder(test_labels(), ok_factory, Isolation::Isolated, custom_deps())
                .insecure_allow_http()
                .build();

            let response = client.get("http://example.com").fetch().await.unwrap();
            assert_eq!(response.status(), StatusCode::OK);
        });
    }

    #[test]
    fn extras_are_forwarded_to_factory() {
        futures::executor::block_on(async {
            // Wrap Arc<AtomicUsize> in unaware because derive cannot implement ThreadAware for it.
            let counter = Arc::new(AtomicUsize::new(0));
            let deps = CustomDeps {
                clock: ClockControl::new().to_clock(),
                allocator: bytesbuf::alloc::BufferAllocator::global(),
                sink: Sink::noop(),
                extras: unaware(Arc::clone(&counter)),
            };

            let client = create_builder(
                test_labels(),
                |ctx: CustomContext<thread_aware::Unaware<Arc<AtomicUsize>>>| {
                    // Reading extras proves that the factory received the value.
                    ctx.extras.fetch_add(1, Ordering::Relaxed);
                    FakeHandler::from_fn(|_req| HttpResponseBuilder::new_fake().status(StatusCode::OK).build())
                },
                Isolation::Shared,
                deps,
            )
            .insecure_allow_http()
            .build();

            let response = client.get("http://example.com").fetch().await.unwrap();
            assert_eq!(response.status(), StatusCode::OK);
            // Building a handler calls the factory at least once.
            assert!(counter.load(Ordering::Relaxed) >= 1);
        });
    }

    #[test]
    fn transport_has_type_name_debug_representation() {
        // Transport contains closures without Debug, so its Debug output uses the type name.
        let builder = create_builder(test_labels(), ok_factory, Isolation::Shared, custom_deps());

        let debug = format!("{builder:?}");
        assert!(debug.contains("Transport"));
    }

    /// Supplies fixed telemetry labels for custom-transport unit tests.
    fn test_labels() -> TelemetryLabels {
        TelemetryLabels {
            runtime: "test-runtime".into(),
            transport: "test".into(),
            io: "test-io".into(),
        }
    }
}
