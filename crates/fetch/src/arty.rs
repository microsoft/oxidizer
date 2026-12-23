// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Runs [`HttpClient`] operations on the Arty runtime.
//!
//! Supply application-owned memory and telemetry with [`ArtyDeps::from_context`], then pass the
//! dependencies to [`HttpClient::builder_arty`]. For examples and demos, pass an Arty task
//! [`Context`](https://docs.rs/arty/latest/arty/task/struct.Context.html) directly to the builder or
//! [`HttpClient::new_arty`].
//!
//! Enable the `arty` feature and at least one TLS backend: `rustls` or `native-tls`.

use std::any::type_name;
use std::error::Error as StdError;
use std::fmt;
use std::sync::Arc;

use anyspawn::Spawner;
use arty::io::Io;
use arty::task::{Context, Scheduler};
use arty_mio::{MioContext, MioOptions};
use bytesbuf::alloc::BufferAllocator;
use fetch_hyper::HyperTransportBuilder;
use fetch_mio::{MioConnector, MioConnectorOptions};
use layered::Service;
use observed::Sink;
use thread_aware::ThreadAware;
use tick::Clock;

use crate::custom::{CustomContext, CustomDeps, Isolation, TelemetryLabels};
use crate::handlers::TransportHandler;
use crate::{HttpClient, HttpClientBuilder, HttpError, HttpRequest, HttpResponse, RecoveryInfo};

/// Supplies application resources to an Arty [`HttpClient`].
///
/// Production services should create these dependencies with [`ArtyDeps::from_context`] or
/// [`ArtyDeps::from_context_in`] and pass them to [`HttpClient::builder_arty`]. This keeps the
/// allocator and telemetry sink under application control.
///
/// The clock and worker services follow
/// [`ThreadAware`](https://docs.rs/thread_aware/latest/thread_aware/trait.ThreadAware.html)
/// relocation. The task context keeps the scheduler and I/O handle as one worker-bound unit. An
/// ordinary clone keeps the same Arty worker association.
///
/// Converting directly from `&Context` is a convenience path for examples and demos. It uses
/// [`BufferAllocator::global()`] and the no-op `Sink::noop()` telemetry sink for this client's
/// Fetch and Hyper telemetry.
///
/// If this conversion initializes Mio first, its no-op sink also becomes the Mio driver's sink for
/// the whole Arty runtime. A later client cannot replace that runtime-wide selection.
#[derive(Clone, ThreadAware)]
pub struct ArtyDeps {
    /// Supplies time for request operations.
    pub clock: Clock,
    /// Relocates the scheduler and I/O service together to the same runtime worker.
    context: Context,
    /// Allocates request and response bodies.
    #[thread_aware(skip)]
    pub allocator: BufferAllocator,
    /// Receives this client's Fetch and Hyper telemetry.
    ///
    /// The sink is also offered to the Mio driver if this client performs its first successful
    /// initialization. The first successful initialization selects the driver sink for the whole
    /// Arty runtime. Later clients cannot replace that selection.
    pub sink: Sink,
}

impl fmt::Debug for ArtyDeps {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct(type_name::<Self>())
            .field("clock", &self.clock)
            .field("worker", &self.context.thread().id())
            .field("sink", &self.sink)
            .finish_non_exhaustive()
    }
}

impl ArtyDeps {
    /// Creates Arty client dependencies with application-owned resources using the global allocator.
    ///
    /// The method takes the runtime services from `context` and keeps the supplied `sink`. Use
    /// [`from_context_in`](Self::from_context_in) to supply a custom [`BufferAllocator`].
    ///
    /// # Examples
    ///
    /// ```
    /// use fetch::arty::ArtyDeps;
    /// use observed::Sink;
    ///
    /// fn application_deps(context: &arty::task::Context, sink: Sink) -> ArtyDeps {
    ///     ArtyDeps::from_context(context, sink)
    /// }
    /// ```
    #[must_use]
    pub fn from_context(context: &Context, sink: Sink) -> Self {
        Self::from_context_in(context, BufferAllocator::global(), sink)
    }

    /// Creates Arty client dependencies with an application-owned allocator and telemetry sink.
    ///
    /// The method takes the runtime services from `context` and keeps the supplied `allocator` and
    /// `sink`. Use these dependencies with [`HttpClient::builder_arty`].
    ///
    /// # Examples
    ///
    /// ```
    /// use bytesbuf::alloc::BufferAllocator;
    /// use fetch::arty::ArtyDeps;
    /// use observed::Sink;
    ///
    /// fn application_deps(
    ///     context: &arty::task::Context,
    ///     allocator: impl Into<BufferAllocator>,
    ///     sink: Sink,
    /// ) -> ArtyDeps {
    ///     ArtyDeps::from_context_in(context, allocator, sink)
    /// }
    /// ```
    #[must_use]
    pub fn from_context_in(context: &Context, allocator: impl Into<BufferAllocator>, sink: Sink) -> Self {
        Self {
            clock: context.clock().clone(),
            context: context.clone(),
            allocator: allocator.into(),
            sink,
        }
    }

    /// Returns the Arty scheduler paired with this value's I/O service.
    #[must_use]
    #[inline]
    pub fn scheduler(&self) -> &Scheduler {
        self.context.scheduler()
    }

    /// Returns the Arty I/O service paired with this value's scheduler.
    #[must_use]
    #[inline]
    pub fn io(&self) -> &Io {
        self.context.io()
    }
}

/// Creates example and demo dependencies from an Arty task context.
///
/// This convenience conversion uses [`BufferAllocator::global()`] and selects the no-op
/// `Sink::noop()` telemetry sink. Production services should use [`ArtyDeps::from_context`] or
/// [`ArtyDeps::from_context_in`] with application-owned resources.
impl From<&Context> for ArtyDeps {
    fn from(context: &Context) -> Self {
        Self::from_context(context, Sink::noop())
    }
}

impl HttpClient {
    /// Creates a client builder for the Arty runtime.
    ///
    /// Production services should pass [`ArtyDeps::from_context`] or [`ArtyDeps::from_context_in`]
    /// with application-owned resources. Passing a task
    /// [`Context`](https://docs.rs/arty/latest/arty/task/struct.Context.html) directly is a convenience
    /// path for examples and demos.
    ///
    /// Each client uses the connection pools of its current Arty worker. Relocation to another
    /// active worker in the same Arty runtime uses that worker's pools; cloning keeps the existing
    /// worker association.
    ///
    /// When construction runs on an Arty worker, the dependencies must belong to that same worker.
    /// Construction on a non-Arty thread sends one I/O-context lookup per configured connection
    /// pool slot to the active worker assigned to the dependencies. The calling thread waits for
    /// each result. When the client has multiple pool slots, construct it on the assigned worker to
    /// avoid those repeated round trips.
    ///
    /// The bundled Arty transport does not expose TCP tuning. Its connector leaves send and receive
    /// buffer sizes at the operating-system defaults and enables `TCP_NODELAY`.
    ///
    /// # Panics
    ///
    /// [`HttpClientBuilder::build`] panics if TLS setup fails. A driver-constructor panic also
    /// propagates when `Io::context` runs directly on its assigned Arty worker. If the lookup
    /// returns an I/O-context error instead, building stores that failure and requests made through
    /// that worker-local transport return a non-recoverable error with the setup cause.
    ///
    /// On the first relocation to a worker without a cached transport partition, the client repeats
    /// transport setup. The same rules apply: a returned I/O-context error surfaces on requests,
    /// while a direct driver-constructor panic or TLS setup failure propagates from construction.
    ///
    /// To move dependencies or a client to another worker, use
    /// [`ThreadAware`](https://docs.rs/thread_aware/latest/thread_aware/trait.ThreadAware.html)
    /// relocation.
    ///
    /// # Examples
    ///
    /// ```
    /// use fetch::HttpClient;
    /// use fetch::arty::ArtyDeps;
    /// use observed::Sink;
    ///
    /// fn build_client(context: &arty::task::Context, sink: Sink) -> HttpClient {
    ///     let deps = ArtyDeps::from_context(context, sink);
    ///     HttpClient::builder_arty(deps).build()
    /// }
    /// ```
    pub fn builder_arty(deps: impl Into<ArtyDeps>) -> HttpClientBuilder {
        let ArtyDeps {
            clock,
            context,
            allocator,
            sink,
        } = deps.into();

        Self::builder_custom_internal(
            TelemetryLabels {
                runtime: crate::constants::ARTY_RUNTIME_NAME.into(),
                transport: crate::constants::HYPER_TRANSPORT_NAME.into(),
                io: crate::constants::MIO_IO_NAME.into(),
            },
            build_arty_handler,
            // Arty relocates the scheduler and I/O service together through the task context.
            // Build in each isolated partition so the transport factory consumes those worker-local
            // services.
            Isolation::Isolated,
            CustomDeps {
                clock,
                allocator,
                sink,
                extras: ArtyExtras { context },
            },
        )
    }

    /// Creates an Arty client with default transport and pipeline settings.
    ///
    /// This convenience constructor is for examples and demos. A task
    /// [`Context`](https://docs.rs/arty/latest/arty/task/struct.Context.html) uses
    /// [`BufferAllocator::global()`] and the no-op `Sink::noop()` for this client's Fetch and
    /// Hyper telemetry. If this call initializes Mio, the no-op sink becomes the runtime-wide Mio
    /// driver sink. Existing dependencies keep their supplied resources.
    ///
    /// Production services should use [`HttpClient::builder_arty`] with
    /// [`ArtyDeps::from_context`] or [`ArtyDeps::from_context_in`] and application-owned
    /// dependencies.
    ///
    /// See [`HttpClient::builder_arty`] for the worker-ownership requirement and setup failure
    /// behavior.
    #[inline]
    #[must_use]
    pub fn new_arty(deps: impl Into<ArtyDeps>) -> Self {
        Self::builder_arty(deps).build()
    }
}

/// Carries Arty services that follow the client to its current worker.
#[derive(Clone, Debug, ThreadAware)]
struct ArtyExtras {
    /// Relocates the worker-local scheduler and I/O service as one runtime-bound pair.
    context: Context,
}

/// Builds the transport for one connection-pool slot on the current Arty worker.
fn build_arty_handler(cx: CustomContext<ArtyExtras>) -> TransportHandler {
    let scheduler = cx.extras.context.scheduler().clone();
    let context = match cx.extras.context.io().context::<MioContext>({
        let sink = cx.sink.clone();
        move || {
            // The first successful provider chooses the Mio driver telemetry sink for the entire
            // runtime. Every worker shares that selection; the per-client Hyper and Fetch sink
            // below remains independent.
            Ok(MioOptions::default().sink(sink))
        }
    }) {
        Ok(context) => context,
        Err(error) => {
            return TransportHandler::new(FailedArtyTransport { error: Arc::new(error) });
        }
    };
    let connector = MioConnector::new(context, scheduler.clone(), cx.clock.clone(), MioConnectorOptions::default());
    let tls_backend = crate::tls::build_tls_backend(&cx.options, cx.tls);

    TransportHandler::new(
        HyperTransportBuilder::new(
            connector,
            Spawner::new_arty(scheduler),
            cx.clock,
            cx.body_builder,
            cx.options,
            cx.sink,
        )
        .pool_index(cx.pool_index)
        .client_attributes(cx.runtime, cx.transport, cx.io, cx.client_name)
        .build(tls_backend),
    )
}

/// Preserves one worker-local Arty I/O setup failure for its requests.
///
/// The custom transport factory cannot report an error, so this handler converts the stored setup
/// failure into a fresh non-recoverable HTTP error for every request.
#[derive(Debug)]
struct FailedArtyTransport {
    /// Shared source retained because every request must receive an independently owned error.
    error: Arc<dyn StdError + Send + Sync>,
}

/// Adds Fetch's failed Arty I/O setup operation to the upstream error chain.
#[ohno::error]
#[display("could not obtain the Arty worker I/O context")]
struct ArtyIoContextError;

impl Service<HttpRequest> for FailedArtyTransport {
    type Out = crate::Result<HttpResponse>;

    async fn execute(&self, input: HttpRequest) -> Self::Out {
        let error = ArtyIoContextError::caused_by(Arc::clone(&self.error));
        Err(HttpError::other(error, RecoveryInfo::never(), crate::error_labels::LABEL_CONNECT).with_request(input))
    }
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use std::io;
    use std::sync::Arc;

    use arty::task::Context;
    use futures::executor::block_on;
    use http_extensions::HttpRequestBuilder;
    use layered::Service;
    use ohno::Labeled;
    use seatbelt::Recovery;

    use super::{FailedArtyTransport, HttpClient, MioContext};

    #[test]
    fn failed_transport_returns_error_without_panicking() {
        let transport = FailedArtyTransport {
            error: Arc::new(io::Error::other("Arty I/O unavailable")),
        };
        let request = HttpRequestBuilder::new_fake().get("https://example.test/").build().unwrap();

        let mut error = block_on(transport.execute(request)).unwrap_err();

        assert_eq!(error.label(), "connect");
        assert_eq!(error.recovery(), seatbelt::RecoveryInfo::never());
        assert_eq!(error.take_request().unwrap().uri().to_string(), "https://example.test/");
        // This intentionally checks the private diagnostic context; the public error contract
        // does not promise the exact chain shape.
        assert!(error.to_string().contains("could not obtain the Arty worker I/O context"));
        assert!(error.to_string().contains("Arty I/O unavailable"));
    }

    #[arty::test]
    async fn unavailable_mio_context_fails_requests_without_panicking(context: Context) {
        // Io::context attempts each context type only once per runtime. This forced failure must
        // precede client construction so the client's later provider cannot initialize Mio and
        // requests instead exercise the unavailable-context path.
        let error = context
            .io()
            .context::<MioContext>(|| Err(io::Error::other("Mio options unavailable").into()))
            .err()
            .unwrap();
        assert!(error.to_string().contains("Mio options unavailable"));

        let client = HttpClient::builder_arty(&context).insecure_allow_http().build();
        let request = client.get("http://example.test/unavailable").fetch();
        let mut error = request.await.unwrap_err();

        assert_eq!(error.label(), "connect");
        assert_eq!(error.recovery(), seatbelt::RecoveryInfo::never());
        assert_eq!(error.take_request().unwrap().uri().to_string(), "http://example.test/unavailable");
    }

    #[cfg_attr(miri, ignore = "Arty TLS setup initializes native crypto libraries")]
    #[arty::test]
    async fn explicit_tls_backends_build_through_arty(context: Context) {
        _ = HttpClient::builder_arty(&context)
            .tls_options(crate::tls::TlsOptions::builder_rustls().build())
            .build();
        _ = HttpClient::builder_arty(&context)
            .tls_options(crate::tls::TlsOptions::builder_native_tls().build())
            .build();
    }
}
