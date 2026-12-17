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
/// New registrations use the context's retained worker driver without locking.
/// If no driver is retained yet, registration looks up the calling Arty
/// worker's active driver.
///
/// [`ThreadAware::relocate`](https://docs.rs/thread_aware_core/latest/thread_aware_core/trait.ThreadAware.html#tymethod.relocate) switches the retained driver to the
/// destination worker's driver when that worker already has one, and otherwise
/// keeps the previously retained driver. Because Arty initializes I/O drivers
/// lazily per worker, an I/O library that owns an `arty::io::Io` handle should
/// relocate that handle and call `Io::context::<MioContext>` upon relocation so
/// the destination worker initializes and supplies its own driver. Relocation
/// affects later registrations only. Existing [`Registered`] values stay with
/// their original driver.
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

    /// Resolves the retained worker driver or falls back to the calling thread's driver.
    fn registration_worker(&self) -> Result<Arc<WorkerState>, RegisterError> {
        // Use the retained worker directly when it is still open to avoid
        // locking the shared worker map on the hot path. If the retained
        // worker has closed, check whether a replacement driver is installed
        // on the calling thread before returning the closed worker so
        // `register` still reports `DriverClosed` when no replacement exists.
        // Ref: docs/implementation.md, "Worker lookup and attachment".
        if let Some(worker) = &self.worker {
            if worker.is_open() {
                return Ok(Arc::clone(worker));
            }
            return Ok(self.state.worker(std::thread::current().id()).unwrap_or_else(|| Arc::clone(worker)));
        }
        let current = std::thread::current().id();
        self.state.worker(current).ok_or_else(|| {
            let error = RegisterError::from(ContextNotAttached::new());
            self.state.report_attachment_failure(&error);
            error
        })
    }
}

impl ThreadAware for MioContext {
    // #[gamma::skip(parameter.default_shadow, reason = "The relocation source is intentionally unused because relocation depends only on the destination thread.")]
    fn relocate(&mut self, _source: Option<&Thread>, destination: &Thread) {
        // A blocking lookup guarantees relocation switches to the destination
        // worker's driver even under concurrent worker map access.
        // Ref: docs/implementation.md, "Worker lookup and attachment".
        if let Some(worker) = self.state.worker(destination.id()) {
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
    use std::task::Waker;

    use mio::Poll;
    use observed::Sink;
    use performables::arc::Arc;

    use super::MioContext;
    use crate::worker::{ContextState, WorkerState};

    #[test]
    #[cfg_attr(miri, ignore = "Mio uses operating-system I/O completion APIs that Miri does not support")]
    fn registration_worker_uses_retained_worker_without_lookup() {
        let first_poll = Poll::new().unwrap();
        let other_poll = Poll::new().unwrap();
        let state = Arc::new(ContextState::new(Sink::noop()));
        let retained = Arc::new(WorkerState::new(
            std::thread::current().id(),
            first_poll.registry().try_clone().unwrap(),
            Waker::noop().clone(),
            Sink::noop(),
        ));
        let installed = Arc::new(WorkerState::new(
            std::thread::current().id(),
            other_poll.registry().try_clone().unwrap(),
            Waker::noop().clone(),
            Sink::noop(),
        ));
        state.install(installed).unwrap();

        let context = MioContext {
            state,
            worker: Some(Arc::clone(&retained)),
        };

        assert!(Arc::ptr_eq(&context.registration_worker().unwrap(), &retained));
    }

    #[test]
    #[cfg_attr(miri, ignore = "Mio uses operating-system I/O completion APIs that Miri does not support")]
    fn unattached_context_falls_back_to_current_worker_lookup() {
        let poll = Poll::new().unwrap();
        let state = Arc::new(ContextState::new(Sink::noop()));
        let current = Arc::new(WorkerState::new(
            std::thread::current().id(),
            poll.registry().try_clone().unwrap(),
            Waker::noop().clone(),
            Sink::noop(),
        ));
        state.install(Arc::clone(&current)).unwrap();

        let context = MioContext { state, worker: None };

        assert!(Arc::ptr_eq(&context.registration_worker().unwrap(), &current));
    }
}
