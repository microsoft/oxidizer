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
use bytesbuf::mem::{GlobalPool, OpaqueMemory};
use fetch_hyper::HyperTransportBuilder;
use fetch_mio::{MioConnector, MioConnectorOptions};
use http_extensions::{HttpError, HttpRequest, HttpResponse};
use layered::Service;
use observed::Sink;
use thread_aware::ThreadAware;
use tick::Clock;

use crate::custom::{CustomContext, CustomDeps, Isolation, TelemetryLabels};
use crate::handlers::TransportHandler;
use crate::{HttpClient, HttpClientBuilder, RecoveryInfo};

/// Supplies application resources to an Arty [`HttpClient`].
///
/// Production services should create these dependencies with [`ArtyDeps::from_context`] and pass
/// them to [`HttpClient::builder_arty`]. This keeps the memory provider and telemetry sink under
/// application control.
///
/// The clock, worker services, and memory provider follow
/// [`ThreadAware`](https://docs.rs/thread_aware/latest/thread_aware/trait.ThreadAware.html)
/// relocation. The task context keeps the scheduler and I/O handle as one worker-bound unit. An
/// ordinary clone keeps the same Arty worker association.
///
/// Converting directly from `&Context` is a convenience path for examples and demos. It creates an
/// instance-local `GlobalPool` and uses the no-op `Sink::noop()` telemetry sink.
#[derive(Clone, ThreadAware)]
pub struct ArtyDeps {
    /// Supplies time for request operations.
    pub clock: Clock,
    /// Relocates the scheduler and I/O service together to the same runtime worker.
    context: Context,
    /// Allocates request and response bodies.
    pub memory: OpaqueMemory,
    /// Receives telemetry from the client.
    pub sink: Sink,
}

impl fmt::Debug for ArtyDeps {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct(type_name::<Self>())
            .field("clock", &self.clock)
            .field("context", &self.context)
            .field("sink", &self.sink)
            .finish_non_exhaustive()
    }
}

impl ArtyDeps {
    /// Creates Arty client dependencies with application-owned resources.
    ///
    /// The method takes the runtime services from `context` and keeps the supplied `memory` and
    /// `sink`. Use these dependencies with [`HttpClient::builder_arty`].
    ///
    /// # Examples
    ///
    /// ```
    /// use bytesbuf::mem::OpaqueMemory;
    /// use fetch::arty::ArtyDeps;
    /// use observed::Sink;
    ///
    /// fn application_deps(
    ///     context: &arty::task::Context,
    ///     memory: impl Into<OpaqueMemory>,
    ///     sink: Sink,
    /// ) -> ArtyDeps {
    ///     ArtyDeps::from_context(context, memory, sink)
    /// }
    /// ```
    #[must_use]
    pub fn from_context(context: &Context, memory: impl Into<OpaqueMemory>, sink: Sink) -> Self {
        Self {
            clock: context.clock().clone(),
            context: context.clone(),
            memory: memory.into(),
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
/// This convenience conversion creates an instance-local `GlobalPool` and selects the no-op
/// `Sink::noop()` telemetry sink. Production services should use [`ArtyDeps::from_context`] with
/// application-owned memory and telemetry.
impl From<&Context> for ArtyDeps {
    fn from(context: &Context) -> Self {
        Self::from_context(context, GlobalPool::new(), Sink::noop())
    }
}

impl HttpClient {
    /// Creates a client builder for the Arty runtime.
    ///
    /// Production services should pass [`ArtyDeps::from_context`] with application-owned memory and
    /// telemetry. Passing a task
    /// [`Context`](https://docs.rs/arty/latest/arty/task/struct.Context.html) directly is a convenience
    /// path for examples and demos.
    ///
    /// Each client uses the connection pools of its current Arty worker. Relocation moves the
    /// client to the destination worker's pools; cloning keeps the existing worker association.
    ///
    /// When construction runs on an Arty worker, the dependencies must belong to that same worker.
    /// Construction on a non-Arty thread dispatches I/O-context access to the active worker assigned
    /// to the dependencies.
    ///
    /// The bundled Arty transport does not expose TCP tuning. Its connector leaves send and receive
    /// buffer sizes at the operating-system defaults and enables `TCP_NODELAY`. See the
    /// [Mio connector design](https://github.com/microsoft/oxidizer/blob/main/crates/fetch_mio/docs/design.md).
    ///
    /// # Panics
    ///
    /// [`HttpClientBuilder::build`] panics if TLS setup fails. Driver construction can also panic as
    /// documented by
    /// [`Io::context`](https://docs.rs/arty/latest/arty/io/struct.Io.html#method.context) when the
    /// I/O provider runs directly on its Arty worker. Building does not panic when I/O-context
    /// lookup returns an error; requests made through that worker-local transport return a
    /// non-recoverable error with the I/O setup cause.
    ///
    /// On the first relocation to a worker without a cached transport partition, the client repeats
    /// transport setup. I/O-context unavailability then surfaces as a request failure, while TLS
    /// setup failure panics.
    ///
    /// To move dependencies or a client to another worker, use
    /// [`ThreadAware`](https://docs.rs/thread_aware/latest/thread_aware/trait.ThreadAware.html)
    /// relocation.
    ///
    /// # Examples
    ///
    /// ```
    /// use bytesbuf::mem::OpaqueMemory;
    /// use fetch::HttpClient;
    /// use fetch::arty::ArtyDeps;
    /// use observed::Sink;
    ///
    /// fn build_client(
    ///     context: &arty::task::Context,
    ///     memory: impl Into<OpaqueMemory>,
    ///     sink: Sink,
    /// ) -> HttpClient {
    ///     let deps = ArtyDeps::from_context(context, memory, sink);
    ///     HttpClient::builder_arty(deps).build()
    /// }
    /// ```
    pub fn builder_arty(deps: impl Into<ArtyDeps>) -> HttpClientBuilder {
        let ArtyDeps {
            clock,
            context,
            memory,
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
                memory,
                sink,
                extras: ArtyExtras { context },
            },
        )
    }

    /// Creates an Arty client with default transport and pipeline settings.
    ///
    /// This convenience constructor is for examples and demos. A task
    /// [`Context`](https://docs.rs/arty/latest/arty/task/struct.Context.html) creates an instance-local
    /// `GlobalPool` and selects the no-op `Sink::noop()` telemetry sink. Existing dependencies keep
    /// their supplied resources.
    ///
    /// Production services should use [`HttpClient::builder_arty`] with
    /// [`ArtyDeps::from_context`] and application-owned dependencies.
    ///
    /// See [`HttpClient::builder_arty`] for the worker-ownership requirement and setup failure
    /// behavior.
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
    let mio_sink = cx.sink.clone();
    let context = match cx.extras.context.io().context::<MioContext>(move || {
        // The first successful provider chooses the Mio driver telemetry sink for the entire
        // runtime. Every worker shares that selection; the per-client Hyper and Fetch sink below
        // remains independent.
        Ok(MioOptions::default().sink(mio_sink))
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

impl Service<HttpRequest> for FailedArtyTransport {
    type Out = crate::Result<HttpResponse>;

    async fn execute(&self, input: HttpRequest) -> Self::Out {
        Err(HttpError::other(Arc::clone(&self.error), RecoveryInfo::never(), crate::error_labels::LABEL_CONNECT).with_request(input))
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
        assert!(error.to_string().contains("Arty I/O unavailable"));
    }

    #[arty::test]
    async fn unavailable_mio_context_fails_requests_without_panicking(context: Context) {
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
}
