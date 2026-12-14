// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use std::any::type_name;
use std::fmt;
use std::panic::{RefUnwindSafe, UnwindSafe};

use arty_io_core::{DriverError, DriverOptions, IoContext};
use mio::Interest;
use mio::event::Source;
use performables::arc::Arc;
use thread_aware_core::{Thread, ThreadAware};

use crate::error::ContextNotAttached;
use crate::registration::register;
use crate::worker::{ContextState, WorkerState};
use crate::{MioDriver, MioOptions, RegisterError, Registered, telemetry};

/// A thread-aware application I/O context for Mio on an Arty worker.
///
/// New registrations prefer a driver for the calling worker. If none exists,
/// they use the driver retained by this context as a fallback.
/// Selecting the calling worker's driver for one call does not replace the
/// retained fallback.
///
/// Relocation tries to update the retained fallback to a driver on the
/// destination worker. Relocation does not move existing registrations.
#[derive(Clone)]
pub struct MioContext {
    /// Shared worker lookup and telemetry state for all clones of this context.
    state: Arc<ContextState>,
    /// Driver state retained for new registrations after relocation.
    worker: Option<Arc<WorkerState>>,
}

// All context-owned mutable state uses atomics or lock transitions that finish
// before callbacks or displaced Arcs run. A panic therefore cannot expose a
// partially updated worker selection through this type.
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
    /// Registers an owned Mio source on the calling thread.
    ///
    /// The call uses the selected worker to observe source readiness. Custom
    /// [`Source`] registration callbacks run on the calling thread.
    ///
    /// The returned [`Registered`] value owns the source and provides direct
    /// reference access. Driver shutdown closes fresh source access and
    /// readiness, but the registration keeps the source until its owner drops it.
    ///
    /// Register with [`Interest::READABLE`] to wait for read readiness,
    /// [`Interest::WRITABLE`] to wait for write readiness, or both to wait in
    /// either direction. Registration does not add readiness interests later.
    ///
    /// Custom [`Source`] registration callbacks run on the registration
    /// calling thread. If deregistration is needed, it runs on the dropping
    /// thread. These callbacks must finish without waiting for work on the
    /// selected worker, later shutdown steps, or synchronous shutdown of the
    /// same driver. Shutdown waits for these callbacks, including registration
    /// rollback and drop-time deregistration. See the [crate-level callback
    /// contract](crate).
    ///
    /// # Errors
    ///
    /// Returns [`RegisterError`] if this context is not attached to a driver,
    /// the driver is closed, or Mio rejects the source. The source is dropped
    /// and is not returned when registration fails.
    pub fn register<S>(&self, source: S, interest: Interest) -> Result<Registered<S>, RegisterError>
    where
        S: Source + Send + 'static,
    {
        register(source, interest, self.registration_worker()?)
    }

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
        // Keep the retained fallback if a nonblocking lookup cannot find a destination driver.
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
