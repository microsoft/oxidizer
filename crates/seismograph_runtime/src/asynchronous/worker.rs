// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use std::marker::PhantomData;
use std::rc::Rc;
use std::sync::Arc;

use seismograph::recorder::event::EventClass;
use seismograph::recorder::is_enabled;
use seismograph::recorder::runtime::WorkerId;

/// Heavy asynchronous worker state intended for thread-local installation.
///
/// The handle cannot move between threads.
///
/// ```compile_fail
/// fn require_send<T: Send>() {}
/// require_send::<seismograph_runtime::asynchronous::Worker>();
/// ```
#[derive(Clone, Debug)]
pub struct Worker {
    inner: Arc<WorkerInner>,
    _thread_bound: PhantomData<Rc<()>>,
}

#[derive(Debug)]
struct WorkerInner {
    runtime: crate::Runtime,
    registration: crate::worker::WorkerRegistration,
}

impl Worker {
    pub(crate) fn new(runtime: crate::Runtime, registration: crate::worker::WorkerRegistration) -> Self {
        registration.attach_current_thread();
        Self {
            inner: Arc::new(WorkerInner { runtime, registration }),
            _thread_bound: PhantomData,
        }
    }

    /// Returns the process-monotonic worker identity.
    #[must_use]
    pub fn id(&self) -> WorkerId {
        self.inner.registration.id()
    }

    /// Returns the runtime that owns this worker.
    #[must_use]
    pub fn runtime(&self) -> &crate::Runtime {
        &self.inner.runtime
    }

    /// Returns the lightweight identity used when this worker submits a task.
    #[must_use]
    pub fn origin(&self) -> crate::WorkerOrigin {
        crate::WorkerOrigin::new(self.inner.runtime.id(), self.id())
    }

    /// Returns whether runtime-task events are currently enabled.
    #[must_use]
    pub fn is_recording(&self) -> bool {
        self.inner.runtime.is_registered() && is_enabled(EventClass::RuntimeTask)
    }

    /// Marks this worker parked.
    pub fn parked(&self) {
        self.inner.registration.handle().parked();
    }

    /// Marks this worker running.
    pub fn unparked(&self) {
        self.inner.registration.handle().unparked();
    }
}
