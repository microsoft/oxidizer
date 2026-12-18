// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Runs [`HttpClient`] operations on the Arty runtime.
//!
//! Supply application-owned memory and telemetry with [`ArtyDeps::from_context`], then pass the
//! dependencies to [`HttpClient::builder_arty`]. For examples and demos, pass an Arty task
//! [`Context`](https://docs.rs/arty/latest/arty/struct.Context.html) directly to the builder or
//! [`HttpClient::new_arty`].
//!
//! Enable the `arty` feature and at least one TLS backend: `rustls` or `native-tls`.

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

/// Supplies application resources to an Arty [`HttpClient`].
///
/// Production services should create these dependencies with [`ArtyDeps::from_context`] and pass
/// them to [`HttpClient::builder_arty`]. This keeps the memory provider and telemetry sink under
/// application control.
///
/// The runtime and memory fields follow
/// [`ThreadAware`](https://docs.rs/thread_aware/latest/thread_aware/trait.ThreadAware.html)
/// relocation. An ordinary clone keeps the same Arty worker association.
///
/// Converting directly from `&Context` is a convenience path for examples and demos. It creates an
/// instance-local `GlobalPool` and uses the no-op `Sink::noop()` telemetry sink.
#[derive(Clone, ThreadAware)]
pub struct ArtyDeps {
    /// Supplies time for request operations.
    pub clock: Clock,
    /// Runs the client's Arty tasks.
    pub scheduler: Scheduler,
    /// Opens the client's network I/O resources.
    pub io: Io,
    /// Allocates request and response bodies.
    pub memory: OpaqueMemory,
    /// Receives telemetry from the client.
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
            scheduler: context.scheduler().clone(),
            io: context.io().clone(),
            memory: memory.into(),
            sink,
        }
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
    /// [`Context`](https://docs.rs/arty/latest/arty/struct.Context.html) directly is a convenience
    /// path for examples and demos.
    ///
    /// Each client uses the connection pools of its current Arty worker. Relocation moves the
    /// client to the destination worker's pools; cloning keeps the existing worker association.
    ///
    /// The bundled Arty transport uses default TCP socket settings.
    ///
    /// # Panics
    ///
    /// [`HttpClientBuilder::build`] panics if the dependencies do not belong to an available Arty
    /// worker, another Arty async worker uses the assigned I/O context, I/O driver creation fails,
    /// or TLS setup fails. Build on the current Arty task or on an external thread while that worker
    /// remains active.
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
            scheduler,
            io,
            memory,
            sink,
        } = deps.into();

        Self::builder_custom_internal(
            crate::constants::ARTY_RUNTIME_NAME,
            crate::constants::HYPER_TRANSPORT_NAME,
            crate::constants::MIO_IO_NAME,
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

    /// Creates an Arty client with default transport and pipeline settings.
    ///
    /// This convenience constructor is for examples and demos. A task
    /// [`Context`](https://docs.rs/arty/latest/arty/struct.Context.html) creates an instance-local
    /// `GlobalPool` and selects the no-op `Sink::noop()` telemetry sink. Existing dependencies keep
    /// their supplied resources.
    ///
    /// Production services should use [`HttpClient::builder_arty`] with
    /// [`ArtyDeps::from_context`] and application-owned dependencies.
    ///
    /// # Panics
    ///
    /// Panics if the dependencies do not belong to an available Arty worker, another Arty async
    /// worker uses the assigned I/O context, I/O driver creation fails, or TLS setup fails. Build on
    /// the current Arty task or on an external thread while that worker remains active.
    #[must_use]
    pub fn new_arty(deps: impl Into<ArtyDeps>) -> Self {
        Self::builder_arty(deps).build()
    }
}

/// Carries Arty services that follow the client to its current worker.
#[derive(Clone, Debug, ThreadAware)]
struct ArtyExtras {
    /// Worker-local Arty scheduler used to spawn asynchronous transport tasks.
    scheduler: Scheduler,
    /// Worker-local Arty I/O service used to obtain the I/O context for outbound connections.
    io: Io,
}

/// Builds the transport for one connection-pool slot on the current Arty worker.
fn build_arty_handler(cx: CustomContext<ArtyExtras>) -> fetch_hyper::HyperTransport {
    let scheduler = cx.extras.scheduler.clone();
    let mio_sink = cx.sink.clone();
    let context = cx
        .extras
        .io
        .context::<MioContext>(move || Ok(MioOptions::default().sink(mio_sink)))
        .expect("building an Arty client requires an active Arty worker with an available I/O driver");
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
    .client_attributes(cx.runtime, cx.transport, cx.io, cx.client_name)
    .build(tls_backend)
}
