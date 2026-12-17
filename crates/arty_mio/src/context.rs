// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Provides the application-facing context that registers Mio sources.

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

/// Registers Mio sources with an Arty worker driver.
///
/// New registrations use the calling Arty worker when it has a driver. If the
/// calling thread has no driver, the context uses its retained driver.
///
/// [`ThreadAware::relocate`](https://docs.rs/thread_aware_core/latest/thread_aware_core/trait.ThreadAware.html#tymethod.relocate) makes a best-effort, nonblocking attempt to retain
/// the destination worker's driver. If that worker has no driver, the context
/// keeps its previous driver. Relocation affects later registrations only.
/// Existing [`Registered`] values stay with their original driver.
///
/// Arty creates this context with the [`IoContext`](https://docs.rs/arty_io_core/latest/arty_io_core/trait.IoContext.html)
/// interface and moves thread-local state through [`ThreadAware`](https://docs.rs/thread_aware_core/latest/thread_aware_core/trait.ThreadAware.html).
///
/// # Examples
///
/// ```no_run
/// use arty::task::Context;
/// use arty_mio::{MioContext, MioOptions};
///
/// fn context_from_task(context: &Context) -> Result<MioContext, arty::runtime::Error> {
///     context
///         .io()
///         .context::<MioContext>(|| Ok(MioOptions::default()))
/// }
/// ```
#[derive(Clone)]
pub struct MioContext {
    /// Shares worker lookup and telemetry across context clones.
    state: Arc<ContextState>,
    /// Retains a driver for threads and relocations without an active driver.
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

    /// Resolves the calling worker's driver or the retained fallback driver.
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
