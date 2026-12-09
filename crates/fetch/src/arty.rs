// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Arty runtime integration for [`HttpClient`].
//!
//! Create [`ArtyDeps`](crate::arty::ArtyDeps) from one
//! [`Context`](::arty::task::Context) value, a memory pool, and an
//! `observed` sink. This keeps the task scheduler, clock, and access to I/O
//! contexts assigned to that Arty worker.
//!
//! Enable the `arty` feature and one TLS feature. Use `rustls` for the default
//! TLS backend or `native-tls` for the platform TLS backend.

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

/// Dependencies for an Arty HTTP client.
///
/// Use [`from_context`](Self::from_context) to extract services from one Arty
/// task context. You can also construct this type from explicit services when
/// a dependency container already provides them.
#[derive(Debug, Clone, ThreadAware)]
pub struct ArtyDeps {
    /// Clock for request deadlines and connection timeouts.
    pub clock: Clock,
    /// Arty task scheduler for transport tasks and blocking DNS work.
    pub scheduler: Scheduler,
    /// Access to the Arty runtime's I/O contexts for the assigned worker.
    pub io: Io,
    /// Memory pool for HTTP bodies and internal allocations.
    pub global_pool: GlobalPool,
    /// Sink for `observed` telemetry.
    pub sink: Sink,
}

impl ArtyDeps {
    /// Combines services from one Arty task context with a memory pool and sink.
    #[must_use]
    pub fn from_context(context: &Context, global_pool: GlobalPool, sink: Sink) -> Self {
        Self {
            clock: context.clock().clone(),
            scheduler: context.scheduler().clone(),
            io: context.io().clone(),
            global_pool,
            sink,
        }
    }
}

impl From<&Context> for ArtyDeps {
    fn from(context: &Context) -> Self {
        Self::from_context(context, GlobalPool::new(), Sink::noop())
    }
}

impl HttpClient {
    /// Creates an HTTP client builder for the Arty runtime.
    ///
    /// The client creates one Hyper transport for each Arty worker. The
    /// connector uses Mio for socket I/O. Its context registers each socket
    /// directly on the calling worker.
    ///
    /// Enable the `arty` feature and one TLS feature to use this method.
    pub fn builder_arty(deps: impl Into<ArtyDeps>) -> HttpClientBuilder {
        let ArtyDeps {
            clock,
            scheduler,
            io,
            global_pool,
            sink,
        } = deps.into();

        Self::builder_custom_internal(
            crate::constants::ARTY_RUNTIME_NAME,
            crate::constants::HYPER_TRANSPORT_NAME,
            |cx| TransportHandler(build_arty_handler(cx).into()),
            Isolation::Isolated,
            CustomDeps {
                clock,
                memory: OpaqueMemory::new(global_pool),
                sink,
                extras: ArtyExtras { scheduler, io },
            },
        )
    }

    /// Creates an HTTP client for the Arty runtime.
    ///
    /// Use [`builder_arty`](Self::builder_arty) when the client needs custom
    /// Fetch settings.
    #[must_use]
    pub fn new_arty(deps: impl Into<ArtyDeps>) -> Self {
        Self::builder_arty(deps).build()
    }
}

#[derive(Clone, Debug, ThreadAware)]
/// Carries services from an Arty task context into the Fetch transport factory.
struct ArtyExtras {
    /// Arty task scheduler used for transport tasks and blocking DNS work.
    scheduler: Scheduler,
    /// Access to the Arty runtime's I/O contexts for the assigned worker.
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
