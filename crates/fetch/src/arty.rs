// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Arty runtime integration for [`HttpClient`].
//!
//! Pass an Arty task [`Context`](::arty::task::Context), or explicit
//! [`ArtyDeps`](crate::arty::ArtyDeps), to create a client.
//!
//! Enable the `arty` feature and at least one TLS backend. Use `rustls` for the
//! default TLS backend or `native-tls` for the platform TLS backend.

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

/// Dependencies for HTTP operations on Arty.
///
/// Arty provides the clock, scheduler, and I/O service. The application owns the memory provider
/// and telemetry sink.
///
/// Production services should create dependencies with [`from_context`][Self::from_context],
/// supplying an application-owned memory provider and telemetry sink, and pass them to
/// [`HttpClient::builder_arty`]. Converting directly from `&Context` is a convenience path for
/// examples and demos that selects instance-local memory and no-op telemetry.
#[derive(Clone, ThreadAware)]
pub struct ArtyDeps {
    /// Clock for timing operations and timeouts.
    pub clock: Clock,
    /// Scheduler for asynchronous HTTP operations.
    pub scheduler: Scheduler,
    /// I/O service for network operations.
    pub io: Io,
    /// Memory provider for HTTP body allocations.
    pub memory: OpaqueMemory,
    /// Sink that receives `observed` telemetry.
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
    /// Creates dependencies from an Arty task context, memory provider and sink.
    ///
    /// The context supplies the clock, scheduler, and I/O service. The caller supplies the memory
    /// provider and telemetry sink retained by the dependencies.
    ///
    /// # Examples
    ///
    /// ```
    /// # #[cfg(all(feature = "arty", any(feature = "rustls", feature = "native-tls")))]
    /// # {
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
    /// # }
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

/// Creates convenience dependencies for examples and demos.
///
/// This conversion selects an instance-local memory provider and no-op telemetry. For production
/// services, pass application-owned memory and telemetry to [`ArtyDeps::from_context`], then pass
/// those dependencies to [`HttpClient::builder_arty`].
impl From<&Context> for ArtyDeps {
    fn from(context: &Context) -> Self {
        Self::from_context(context, GlobalPool::new(), Sink::noop())
    }
}

impl HttpClient {
    /// Creates an HTTP client builder for the Arty runtime.
    ///
    /// Production services should pass dependencies from [`ArtyDeps::from_context`]. Pass an Arty
    /// task context directly only for examples and demos. Enable the `arty` feature and at least one
    /// TLS backend (`rustls` or `native-tls`).
    ///
    /// A client built on or relocated to an Arty worker uses that worker's configured connection-pool
    /// slots. The client creates one transport for each slot. An ordinary clone continues to use its
    /// existing worker partition and pools.
    ///
    /// # Panics
    ///
    /// [`HttpClientBuilder::build`](crate::HttpClientBuilder::build) panics if the dependencies do
    /// not belong to an available Arty worker, if another Arty async worker accesses the assigned
    /// I/O context, or if I/O driver creation, TLS verifier initialization, or TLS backend
    /// construction fails. Use dependencies from the current Arty task, or build on an external
    /// thread while their assigned worker remains active. When transferring dependencies to
    /// another worker, use Arty-aware relocation; an ordinary clone retains the original worker
    /// assignment.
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

    /// Creates an HTTP client for the Arty runtime.
    ///
    /// This convenience constructor is for examples and demos. When given an `&Context`, it creates
    /// dependencies with instance-local memory and no-op telemetry. Production services should use
    /// [`builder_arty`](Self::builder_arty) with [`ArtyDeps::from_context`] and application-owned
    /// dependencies.
    ///
    /// # Panics
    ///
    /// Panics if the dependencies do not belong to an available Arty worker, if another Arty async
    /// worker accesses the assigned I/O context, or if I/O driver creation, TLS verifier
    /// initialization, or TLS backend construction fails. Use dependencies from the current
    /// task's [`Context`], or call from an external thread while their assigned worker remains
    /// active. When transferring dependencies to another worker, use Arty-aware relocation; an
    /// ordinary clone retains the original worker assignment.
    #[must_use]
    pub fn new_arty(deps: impl Into<ArtyDeps>) -> Self {
        Self::builder_arty(deps).build()
    }
}

#[derive(Clone, Debug, ThreadAware)]
/// Carries services from an Arty task context into the Fetch transport factory.
struct ArtyExtras {
    /// Scheduler for asynchronous transport tasks.
    scheduler: Scheduler,
    /// I/O service for transport connections.
    io: Io,
}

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
