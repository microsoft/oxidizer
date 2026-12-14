// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Arty runtime integration for [`HttpClient`].
//!
//! Pass an Arty task [`Context`](::arty::task::Context), or explicit
//! [`ArtyDeps`](crate::arty::ArtyDeps), to create a client.
//!
//! Enable the `arty` feature and at least one TLS backend. Use `rustls` for the
//! default TLS backend or `native-tls` for the platform TLS backend.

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
/// It contains the clock, scheduler, I/O service, memory provider and `observed`
/// sink.
///
/// Production services should create dependencies with [`from_context`][Self::from_context],
/// supplying an application-owned memory provider and telemetry sink, and pass them to
/// [`HttpClient::builder_arty`]. Converting directly from `&Context` is a convenience path for
/// examples and demos that creates an instance-local [`GlobalPool`] and [`Sink::noop()`].
#[derive(Debug, Clone, ThreadAware)]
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

impl ArtyDeps {
    /// Creates dependencies from an Arty task context, memory provider and sink.
    ///
    /// # Examples
    ///
    /// ```
    /// # #[cfg(all(feature = "arty", any(feature = "rustls", feature = "native-tls")))]
    /// # {
    /// use bytesbuf::mem::{GlobalPool, OpaqueMemory};
    /// use fetch::arty::ArtyDeps;
    /// use observed::Sink;
    ///
    /// #[arty::main]
    /// async fn main(context: arty::task::Context) {
    ///     let memory = OpaqueMemory::new(GlobalPool::new());
    ///     let _deps = ArtyDeps::from_context(&context, memory, Sink::noop());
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
/// This conversion creates an instance-local [`GlobalPool`] and uses [`Sink::noop()`]. For production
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
    /// an instance-local [`GlobalPool`] and uses [`Sink::noop()`]. Production services should use
    /// [`builder_arty`](Self::builder_arty) with [`ArtyDeps::from_context`] and application-owned
    /// dependencies.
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
