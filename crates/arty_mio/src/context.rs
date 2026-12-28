// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Provides the application-facing context that registers Mio sources.

use std::any::type_name;
use std::fmt;
use std::panic::{RefUnwindSafe, UnwindSafe};

use arty_io_core::{DriverError, DriverOptions, IoContext};
use mio::Interest;
use mio::event::Source;
use observed::Sink;
use performables::arc::Arc;

use crate::driver::MioDriver;
use crate::error::{ContextNotAttached, DuplicateWorkerDriver};
use crate::registration::register;
use crate::worker::WorkerState;
use crate::{MioOptions, RegisterError, Registered, telemetry};

/// Registers Mio sources with an Arty worker driver.
///
/// Each worker receives its own `MioContext` bound directly to that worker's
/// driver when Arty calls [`IoContext::driver`]. Store the
/// `arty::io::ContextHandle<MioContext>` returned by `arty::io::Io::context`
/// inside `ThreadAware` endpoints and clients so relocating them to another
/// worker in the same runtime automatically initializes and attaches that
/// worker's driver. Relocation affects later registrations only. Existing
/// [`Registered`] values stay with their original driver.
///
/// # Examples
///
/// ```no_run
/// use arty::io::ContextHandle;
/// use arty::task::Context;
/// use arty_mio::{MioContext, MioOptions};
///
/// fn context_from_task(
///     context: &Context,
/// ) -> Result<ContextHandle<MioContext>, arty::runtime::Error> {
///     context
///         .io()
///         .context::<MioContext>(|| Ok(MioOptions::default()))
/// }
/// ```
#[derive(Clone)]
pub struct MioContext {
    /// Receives context and driver lifecycle events.
    sink: Sink,
    /// Retains this worker's driver once `IoContext::driver` succeeds.
    worker: Option<Arc<WorkerState>>,
}

// Worker-selection state changes through completed atomic or lock transitions,
// so unwinding cannot expose a partially updated attachment.
impl UnwindSafe for MioContext {}
impl RefUnwindSafe for MioContext {}

impl fmt::Debug for MioContext {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct(type_name::<Self>())
            .field("attached", &self.worker.is_some())
            .finish_non_exhaustive()
    }
}

impl MioContext {
    /// Takes ownership of a source and registers it for readiness.
    ///
    /// Select every required
    /// [`Interest`](https://docs.rs/mio/latest/mio/struct.Interest.html) flag when registering. Polling does not add
    /// interests later.
    ///
    /// Custom [`Source`](https://docs.rs/mio/latest/mio/event/trait.Source.html) registration and deregistration
    /// callbacks must not wait for progress from the associated worker. This
    /// requirement also covers rollback during registration and deregistration
    /// during drop.
    ///
    /// The returned [`Registered`] value owns the source until it is dropped.
    /// The call consumes and drops the source on failure.
    ///
    /// # Errors
    ///
    /// Reports an unavailable or closed driver, exhausted registration space,
    /// or a Mio registration failure.
    ///
    /// # Examples
    ///
    /// ```no_run
    /// use arty_mio::MioContext;
    /// use mio::Interest;
    /// use mio::net::UdpSocket;
    ///
    /// fn register(context: &MioContext, socket: UdpSocket) -> Result<(), arty_mio::RegisterError> {
    ///     let _registration = context.register(socket, Interest::READABLE | Interest::WRITABLE)?;
    ///     Ok(())
    /// }
    /// ```
    pub fn register<S>(&self, source: S, interest: Interest) -> Result<Registered<S>, RegisterError>
    where
        S: Source + Send + 'static,
    {
        register(source, interest, self.registration_worker()?)
    }

    /// Returns the worker driver bound to this context.
    fn registration_worker(&self) -> Result<Arc<WorkerState>, RegisterError> {
        self.worker.clone().ok_or_else(|| {
            let error = RegisterError::from(ContextNotAttached::new());
            telemetry::report_context_attachment_failed(&self.sink, &error);
            error
        })
    }
}

impl IoContext for MioContext {
    type ContextOptions = MioOptions;
    type Driver = MioDriver;

    fn new(options: Self::ContextOptions) -> Self {
        Self {
            sink: options.into_sink(),
            worker: None,
        }
    }

    fn driver(&mut self, options: DriverOptions) -> Result<Self::Driver, DriverError> {
        let role = options.role();
        let thread_id = options.thread().id();
        if self.worker.is_some() {
            let error = DriverError::from_source(DuplicateWorkerDriver::new());
            telemetry::report_driver_failed(&self.sink, role, thread_id, telemetry::DriverOperation::Creation, &error);
            return Err(error);
        }
        let (driver, worker) = MioDriver::new(self.sink.clone(), &options).inspect_err(|error| {
            telemetry::report_driver_failed(&self.sink, role, thread_id, telemetry::DriverOperation::Creation, error);
        })?;
        self.worker = Some(worker);
        Ok(driver)
    }
}
