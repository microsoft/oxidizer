// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Arty runtime integration for [`HttpClient`].
//!
//! The bundled Arty transport uses Arty's scheduler and I/O services directly, without Tokio or a
//! Tokio compatibility layer.
//!
//! Production services construct [`ArtyDeps`] with [`ArtyDeps::from_context`], supplying an
//! application-owned memory provider and telemetry sink, and pass the dependencies to
//! [`HttpClient::builder_arty`]. Examples and demos may pass an Arty task
//! [`Context`](https://docs.rs/arty/latest/arty/struct.Context.html) directly to [`HttpClient::new_arty`] or
//! [`HttpClient::builder_arty`].
//!
//! This module requires the `arty` feature and at least one TLS backend: `rustls` (or its `tls`
//! alias) for the default backend, or `native-tls` for the platform backend.

use std::any::type_name;
use std::fmt;

use anyspawn::Spawner;
use arty::io::Io;
use arty::task::{Context, Scheduler};
use arty_mio::{MioContext, MioOptions};
use bytesbuf::mem::{GlobalPool, OpaqueMemory};
use fetch_hyper::HyperTransportBuilder;
use fetch_mio::{MioConnector, MioConnectorOptions};
use observed::Sink;
use thread_aware::ThreadAware;
use tick::Clock;

use crate::custom::{CustomContext, CustomDeps, Isolation};
use crate::handlers::TransportHandler;
use crate::{HttpClient, HttpClientBuilder};

/// Dependencies for running [`HttpClient`] operations on the Arty runtime.
///
/// Arty supplies the clock, scheduler, and I/O service from the task [`Context`](https://docs.rs/arty/latest/arty/struct.Context.html). The application
/// owns and supplies the memory provider and telemetry sink.
///
/// Cloning these dependencies clones the memory provider and runtime handles. Thread-aware
/// relocation through [`ThreadAware`](https://docs.rs/thread_aware/latest/thread_aware/trait.ThreadAware.html) forwards to those fields so worker-local services and the
/// memory provider move to the destination worker.
///
/// Production services should create these dependencies with [`ArtyDeps::from_context`], supplying
/// an application-owned memory provider and telemetry sink, and pass them to
/// [`HttpClient::builder_arty`]. Converting directly from `&Context` is a convenience path for
/// examples and demos that creates an instance-local `GlobalPool` memory provider and selects the
/// no-op `Sink::noop()` telemetry sink.
#[derive(Clone, ThreadAware)]
pub struct ArtyDeps {
    /// Clock used for request timing, retries, and timeouts.
    pub clock: Clock,
    /// Arty scheduler used to drive asynchronous HTTP operations.
    pub scheduler: Scheduler,
    /// Arty I/O service used for outbound network operations.
    pub io: Io,
    /// Memory provider used for HTTP request and response body allocations.
    pub memory: OpaqueMemory,
    /// Telemetry sink that receives `observed` events.
    pub sink: Sink,
}

impl fmt::Debug for ArtyDeps {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct(type_name::<Self>())
            .field("clock", &self.clock)
            .field("scheduler", &self.scheduler)
            .field("io", &self.io)
            .field("sink", &self.sink)
            .finish_non_exhaustive()
    }
}

impl ArtyDeps {
    /// Creates [`ArtyDeps`] from an Arty task [`Context`](https://docs.rs/arty/latest/arty/struct.Context.html).
    ///
    /// This pairs Arty's clock, scheduler, and I/O service with the caller's memory provider and
    /// telemetry sink. It is the recommended constructor for production services when combined with
    /// [`HttpClient::builder_arty`].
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
            scheduler: context.scheduler().clone(),
            io: context.io().clone(),
            memory: memory.into(),
            sink,
        }
    }
}

/// Converts an Arty task context into dependencies for examples and demos.
///
/// This convenience conversion extracts the clock, scheduler, and I/O service from `context`,
/// creates an instance-local `GlobalPool` memory provider, and selects the no-op `Sink::noop()`
/// telemetry sink. Production services should use [`ArtyDeps::from_context`] with application-owned
/// memory and telemetry, then pass the dependencies to [`HttpClient::builder_arty`].
impl From<&Context> for ArtyDeps {
    fn from(context: &Context) -> Self {
        Self::from_context(context, GlobalPool::new(), Sink::noop())
    }
}

impl HttpClient {
    /// Creates an [`HttpClientBuilder`] configured for the Arty runtime.
    ///
    /// The builder uses Arty's scheduler and I/O services directly, without Tokio or a Tokio
    /// compatibility layer. It is available when the `arty` feature and at least one TLS backend
    /// (`rustls` or `native-tls`) are enabled.
    ///
    /// Production services should pass dependencies created with [`ArtyDeps::from_context`] and
    /// application-owned memory and telemetry. Passing an Arty task [`Context`](https://docs.rs/arty/latest/arty/struct.Context.html) directly is a
    /// convenience path for examples and demos.
    ///
    /// A client built on or relocated to an Arty worker uses isolated per-worker pipelines and that
    /// worker's configured connection-pool slots, with one transport per slot. Pools on different
    /// workers do not share connections. An ordinary clone continues to use its existing worker
    /// partition and pools.
    ///
    /// The Arty builder uses default TCP socket settings and does not expose TCP socket tuning.
    ///
    /// # Panics
    ///
    /// [`HttpClientBuilder::build`] panics if the supplied dependencies do not belong to an active,
    /// available Arty worker; another Arty async worker accesses the assigned I/O context; I/O
    /// driver creation fails; or TLS certificate verifier initialization or TLS backend
    /// construction fails.
    ///
    /// Supply dependencies from the current Arty task's [`Context`](https://docs.rs/arty/latest/arty/struct.Context.html), or build on an external thread
    /// while the assigned worker remains active. When transferring dependencies or a client to
    /// another worker, use Arty-aware relocation through [`ThreadAware`](https://docs.rs/thread_aware/latest/thread_aware/trait.ThreadAware.html) rather than an ordinary
    /// clone.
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
            scheduler,
            io,
            memory,
            sink,
        } = deps.into();

        Self::builder_custom_internal(
            crate::constants::ARTY_RUNTIME_NAME,
            crate::constants::HYPER_TRANSPORT_NAME,
            |cx| TransportHandler(build_arty_handler(cx).into()),
            // Arty relocates I/O and scheduler services to each worker. Build in each isolated
            // partition so the transport factory consumes those worker-local services.
            Isolation::Isolated,
            CustomDeps {
                clock,
                memory,
                sink,
                extras: ArtyExtras { scheduler, io },
            },
        )
    }

    /// Creates an [`HttpClient`] for the Arty runtime with default transport and pipeline settings.
    ///
    /// This is a convenience constructor for examples and demos. When given `&Context`, it creates an
    /// instance-local `GlobalPool` memory provider and uses the no-op `Sink::noop()` telemetry sink.
    /// When given existing [`ArtyDeps`], it retains the caller-supplied memory provider and
    /// telemetry sink.
    ///
    /// Production services should use [`HttpClient::builder_arty`] with
    /// [`ArtyDeps::from_context`] and application-owned dependencies.
    ///
    /// # Panics
    ///
    /// Panics if the dependencies do not belong to an active, available Arty worker; another Arty
    /// async worker accesses the assigned I/O context; or I/O driver creation, TLS certificate
    /// verifier initialization, or TLS backend construction fails.
    ///
    /// Pass dependencies from the current task's [`Context`](https://docs.rs/arty/latest/arty/struct.Context.html), or call from an external thread while
    /// the assigned worker remains active. Use Arty-aware relocation through [`ThreadAware`](https://docs.rs/thread_aware/latest/thread_aware/trait.ThreadAware.html) when
    /// moving dependencies or clients to another worker.
    #[must_use]
    pub fn new_arty(deps: impl Into<ArtyDeps>) -> Self {
        Self::builder_arty(deps).build()
    }
}

/// Carries worker-relocatable Arty services through [`CustomDeps::extras`] into
/// `build_arty_handler`, keeping [`CustomDeps`] runtime-agnostic.
#[derive(Clone, Debug, ThreadAware)]
struct ArtyExtras {
    /// Worker-local Arty scheduler used to spawn asynchronous transport tasks.
    scheduler: Scheduler,
    /// Worker-local Arty I/O service used to obtain the I/O context for outbound connections.
    io: Io,
}

/// Builds one per-pool-slot transport inside an isolated worker partition, binding that worker's
/// `MioContext`, `MioConnector`, Arty task spawner, and TLS backend into a `HyperTransport`.
fn build_arty_handler(cx: CustomContext<ArtyExtras>) -> fetch_hyper::HyperTransport {
    let scheduler = cx.extras.scheduler.clone();
    let context = cx.extras.io.context::<MioContext>(&MioOptions::default().sink(cx.sink.clone()));
    let connector = MioConnector::new(context, scheduler.clone(), cx.clock.clone(), MioConnectorOptions::default());
    let tls_backend = crate::tls::build_tls_backend(&cx.options, cx.tls);

    HyperTransportBuilder::new(
        connector,
        Spawner::new_arty(scheduler),
        cx.clock,
        cx.body_builder,
        cx.options,
        cx.sink,
    )
    .pool_index(cx.pool_index)
    .client_attributes(cx.runtime, cx.transport, cx.client_name)
    .build(tls_backend)
}
