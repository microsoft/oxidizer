// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Implements the application-facing Mio context.
//!
//! This module supplies worker selection, retained-driver relocation, and
//! source registration for [`MioContext`]. See `docs/design.md`,
//! "Worker selection and relocation", and `docs/implementation.md`,
//! "Worker lookup and attachment", for the governing design and synchronization
//! choices.

use std::any::type_name;
use std::fmt;
use std::panic::{RefUnwindSafe, UnwindSafe};

use arty_io_core::{DriverError, DriverOptions, IoContext};
use mio::Interest;
use mio::event::Source;
use performables::arc::Arc;
use thread_aware_core::{Thread, ThreadAware};

use crate::driver::MioDriver;
use crate::error::ContextNotAttached;
use crate::registration::register;
use crate::worker::{ContextState, WorkerState};
use crate::{MioOptions, RegisterError, Registered, telemetry};

/// A cloneable, thread-aware I/O context for registering Mio sources.
///
/// [`MioContext::register`] first selects an active driver on the calling Arty
/// worker. On a thread without an active driver, such as a blocking helper, it
/// uses the driver's retained attachment instead. Selecting a calling worker's
/// driver does not replace that retained attachment.
///
/// [`ThreadAware::relocate`](https://docs.rs/thread_aware_core/latest/thread_aware_core/trait.ThreadAware.html#tymethod.relocate) makes a best-effort, nonblocking attempt to retain
/// the destination worker's driver. If no such driver is observed, the previous
/// attachment remains available. Relocation affects only subsequent
/// registrations; each existing [`Registered`] handle stays bound to the worker
/// that registered it.
///
/// This type implements [`IoContext`](https://docs.rs/arty_io_core/latest/arty_io_core/trait.IoContext.html),
/// [`ThreadAware`](https://docs.rs/thread_aware_core/latest/thread_aware_core/trait.ThreadAware.html),
/// [`UnwindSafe`](std::panic::UnwindSafe), and
/// [`RefUnwindSafe`](std::panic::RefUnwindSafe). Configure it with
/// [`MioOptions`]; the resulting worker I/O driver integrates through
/// [`IoContext`](https://docs.rs/arty_io_core/latest/arty_io_core/trait.IoContext.html).
///
/// # Examples
///
/// ```no_run
/// use arty::task::Context;
/// use arty_mio::{MioContext, MioOptions};
///
/// fn context_from_task(context: &Context) {
///     let _mio = context.io().context::<MioContext>(&MioOptions::default());
/// }
/// ```
#[derive(Clone)]
pub struct MioContext {
    /// Runtime-shared worker lookup and telemetry state for every context clone.
    ///
    /// See `docs/implementation.md`, "Worker lookup and attachment".
    state: Arc<ContextState>,
    /// Fallback driver retained during creation and best-effort relocation.
    ///
    /// See `docs/implementation.md`, "Worker lookup and attachment".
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
    /// Takes ownership of a Mio source and registers it for readiness.
    ///
    /// Use [`Interest::READABLE`](https://docs.rs/mio/latest/mio/struct.Interest.html#associatedconstant.READABLE) for read readiness,
    /// [`Interest::WRITABLE`](https://docs.rs/mio/latest/mio/struct.Interest.html#associatedconstant.WRITABLE) for write readiness, or both. Polling later does
    /// not add interests to an existing registration.
    ///
    /// [`Source::register`](https://docs.rs/mio/latest/mio/event/trait.Source.html#tymethod.register) and any rollback [`Source::deregister`](https://docs.rs/mio/latest/mio/event/trait.Source.html#tymethod.deregister) call run
    /// synchronously on the registering thread. Drop-time deregistration runs
    /// synchronously on the dropping thread. These callbacks, including custom
    /// source callbacks, must finish without waiting for progress from the
    /// owning worker, readiness dispatch, later shutdown steps, or synchronous
    /// shutdown or drop of the same driver. Shutdown waits for callbacks that
    /// are already in progress.
    ///
    /// On success, the returned [`Registered`] handle owns the source until it
    /// is dropped. Driver shutdown closes fresh source access and readiness
    /// without accessing or dropping the source. A registration that commits
    /// concurrently with shutdown can already be closed when this call reports
    /// success. On failure, the source is consumed and dropped.
    ///
    /// # Errors
    ///
    /// Returns [`RegisterError`] if no worker driver is available, the driver
    /// closes before or during registration, its token space is exhausted, or
    /// Mio rejects the source. The source is dropped on every error.
    ///
    /// See the [crate overview](crate) for the source-ownership and readiness
    /// contracts.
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

    /// Resolves a worker by current-thread lookup, then retained attachment.
    ///
    /// The method also emits the deduplicated attachment failure when neither
    /// source yields a driver. See `docs/design.md`, "Worker selection and
    /// relocation", and `docs/implementation.md`, "Worker lookup and
    /// attachment".
    fn registration_worker(&self) -> Result<Arc<WorkerState>, RegisterError> {
        let current = std::thread::current().id();
        self.state.worker(current).or_else(|| self.worker.clone()).ok_or_else(|| {
            let error = RegisterError::from(ContextNotAttached::new());
            self.state.report_attachment_failure(&error);
            error
        })
    }
}

impl ThreadAware for MioContext {
    // #[gamma::skip(parameter.default_shadow, reason = "The relocation source is intentionally unused because relocation depends only on the destination thread.")]
    fn relocate(&mut self, _source: Option<&Thread>, destination: &Thread) {
        // A nonblocking lookup prevents relocation from stalling worker
        // handoff and preserves the prior attachment on contention or absence.
        // Ref: docs/implementation.md, "Worker lookup and attachment".
        if let Some(worker) = self.state.try_worker(destination.id()) {
            self.worker = Some(worker);
        }
    }
}

impl IoContext for MioContext {
    type ContextOptions = MioOptions;
    type Driver = MioDriver;

    fn new(options: Self::ContextOptions) -> Self {
        Self {
            state: Arc::new(ContextState::new(options.into_sink())),
            worker: None,
        }
    }

    fn driver(&mut self, options: DriverOptions) -> Result<Self::Driver, DriverError> {
        // Successful creation makes this worker the retained registration
        // fallback; creation failures are reported through the context sink.
        // Ref: docs/implementation.md, "Worker lookup and attachment".
        let role = options.role();
        let thread_id = options.thread().id();
        let (driver, worker) = MioDriver::new(Arc::clone(&self.state), &options).inspect_err(|error| {
            telemetry::report_driver_failed(self.state.sink(), role, thread_id, telemetry::DriverOperation::Creation, error);
        })?;
        self.worker = Some(worker);
        Ok(driver)
    }
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc;
    use std::task::Waker;

    use mio::Poll;
    use observed::Sink;
    use performables::arc::Arc;

    use super::MioContext;
    use crate::worker::{ContextState, WorkerState};

    #[test]
    #[cfg_attr(miri, ignore = "Mio uses operating-system I/O completion APIs that Miri does not support")]
    fn moved_context_prefers_the_destination_workers_driver() {
        let (thread_id_tx, thread_id_rx) = mpsc::channel();
        let (context_tx, context_rx) = mpsc::channel::<MioContext>();
        let thread = std::thread::spawn(move || {
            thread_id_tx.send(std::thread::current().id()).unwrap();
            context_rx.recv().unwrap().registration_worker().unwrap()
        });
        let destination_id = thread_id_rx.recv().unwrap();

        let first_poll = Poll::new().unwrap();
        let destination_poll = Poll::new().unwrap();
        let state = Arc::new(ContextState::new(Sink::noop()));
        let retained = Arc::new(WorkerState::new(
            std::thread::current().id(),
            first_poll.registry().try_clone().unwrap(),
            Waker::noop().clone(),
            Sink::noop(),
        ));
        let destination = Arc::new(WorkerState::new(
            destination_id,
            destination_poll.registry().try_clone().unwrap(),
            Waker::noop().clone(),
            Sink::noop(),
        ));
        state.install(Arc::clone(&destination)).unwrap();
        context_tx
            .send(MioContext {
                state,
                worker: Some(retained),
            })
            .unwrap();

        assert!(Arc::ptr_eq(&thread.join().unwrap(), &destination));
    }
}
