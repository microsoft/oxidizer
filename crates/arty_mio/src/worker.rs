// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::task::Waker;
use std::thread::ThreadId;

use mio::event::Event;
use mio::{Registry, Token};
use observed::Sink;
use performables::arc::Arc;
use performables::sync::condition::Condvar;
use performables::sync::mutex::Mutex;

use crate::error::{DriverClosed, DuplicateWorkerDriver, TokenSpaceExhausted, WorkerFailure};
use crate::registration::RegistrationEntry;
use crate::telemetry::{self, SourceOperation};

pub(crate) const DRIVER_WAKE_TOKEN: Token = Token(usize::MAX);

/// Shared state for all Mio driver contexts in one Arty runtime.
pub(crate) struct ContextState {
    /// Active driver state indexed by Arty worker thread.
    workers: Mutex<HashMap<ThreadId, Arc<WorkerState>>>,
    /// Sink for context and driver telemetry.
    sink: Sink,
    /// Ensures repeated unattached-context failures emit one diagnostic.
    attachment_failure_reported: AtomicBool,
}

impl ContextState {
    pub(crate) fn new(sink: Sink) -> Self {
        Self {
            workers: Mutex::new(HashMap::new()),
            sink,
            attachment_failure_reported: AtomicBool::new(false),
        }
    }

    pub(crate) const fn sink(&self) -> &Sink {
        &self.sink
    }

    pub(crate) fn report_attachment_failure(&self, error: &crate::RegisterError) {
        if self
            .attachment_failure_reported
            .compare_exchange(false, true, Ordering::Relaxed, Ordering::Relaxed)
            .is_ok()
        {
            telemetry::report_context_attachment_failed(&self.sink, error);
        }
    }

    pub(crate) fn worker(&self, thread_id: ThreadId) -> Option<Arc<WorkerState>> {
        self.workers.lock().get(&thread_id).cloned()
    }

    pub(crate) fn try_worker(&self, thread_id: ThreadId) -> Option<Arc<WorkerState>> {
        self.workers.try_lock_result().ok().flatten()?.get(&thread_id).cloned()
    }

    pub(crate) fn install(&self, worker: Arc<WorkerState>) -> Result<(), DuplicateWorkerDriver> {
        let mut workers = self.workers.lock();
        if workers.contains_key(&worker.thread_id) {
            return Err(DuplicateWorkerDriver::new());
        }
        workers.insert(worker.thread_id, worker);
        Ok(())
    }

    pub(crate) fn remove(&self, worker: &Arc<WorkerState>) {
        let removed = {
            let mut workers = self.workers.lock();
            workers
                .get(&worker.thread_id)
                .is_some_and(|current| Arc::ptr_eq(current, worker))
                .then(|| workers.remove(&worker.thread_id))
                .flatten()
        };
        drop(removed);
    }
}

/// Owns registration and failure state for one Arty worker's Mio driver.
pub(crate) struct WorkerState {
    /// Worker thread identity used for driver lookup and source registration.
    pub(crate) thread_id: ThreadId,
    /// Waker for the Arty worker that owns this driver.
    owner_waker: Waker,
    /// Next registration token allocated on this worker.
    next_token: AtomicUsize,
    /// Cloned Mio registry used by registration and deregistration calls.
    registry: Registry,
    /// Active registrations and registry-operation coordination.
    registrations: Mutex<Registrations>,
    /// Wakes shutdown when the final active registry operation finishes.
    registrations_idle: Condvar,
    /// First driver-visible source or registry failure.
    failure: Mutex<Option<WorkerFailure>>,
    /// Sink used for source operation telemetry.
    sink: Sink,
    /// Ensures registration failures emit one diagnostic per worker.
    registration_failure_reported: AtomicBool,
    /// Ensures deregistration failures emit one diagnostic per worker.
    deregistration_failure_reported: AtomicBool,
}

#[derive(Default)]
/// Tracks registration membership while native registry calls are in progress.
struct Registrations {
    /// Rejects new registration work after shutdown begins.
    closed: bool,
    /// Number of native registration and deregistration calls in progress.
    active_operations: usize,
    /// Current event-token to readiness-state mapping.
    values: HashMap<Token, Arc<RegistrationEntry>>,
}

impl WorkerState {
    pub(crate) fn new(thread_id: ThreadId, registry: Registry, owner_waker: Waker, sink: Sink) -> Self {
        Self {
            thread_id,
            owner_waker,
            next_token: AtomicUsize::new(0),
            registry,
            registrations: Mutex::new(Registrations::default()),
            registrations_idle: Condvar::new(),
            failure: Mutex::new(None),
            sink,
            registration_failure_reported: AtomicBool::new(false),
            deregistration_failure_reported: AtomicBool::new(false),
        }
    }

    pub(crate) const fn registry(&self) -> &Registry {
        &self.registry
    }

    pub(crate) const fn sink(&self) -> &Sink {
        &self.sink
    }

    pub(crate) fn allocate_token(&self) -> Result<Token, TokenSpaceExhausted> {
        self.next_token
            .try_update(Ordering::Relaxed, Ordering::Relaxed, |token| {
                (token < usize::MAX - 1).then_some(token + 1)
            })
            .map(Token)
            .map_err(|_exhausted| TokenSpaceExhausted::new())
    }

    pub(crate) fn begin_registration(&self, token: Token, entry: Arc<RegistrationEntry>) -> Result<(), DriverClosed> {
        let mut registrations = self.registrations.lock();
        if registrations.closed {
            return Err(DriverClosed::new());
        }

        let active_operations = registrations
            .active_operations
            .checked_add(1)
            .expect("each active registry operation owns an existing registration lock permit");
        registrations.values.reserve(1);
        registrations.values.insert(token, entry);
        registrations.active_operations = active_operations;
        Ok(())
    }

    pub(crate) fn finish_registration(&self, token: Token, entry: &Arc<RegistrationEntry>, registered: bool) -> bool {
        let mut registrations = self.registrations.lock();
        let active =
            registered && !registrations.closed && registrations.values.get(&token).is_some_and(|current| Arc::ptr_eq(current, entry));
        let removed = (!active).then(|| registrations.values.remove(&token)).flatten();
        drop(registrations);
        drop(removed);
        active
    }

    pub(crate) fn rollback_registration(&self, token: Token, entry: &Arc<RegistrationEntry>) {
        let removed = {
            let mut registrations = self.registrations.lock();
            let removed = registrations
                .values
                .get(&token)
                .is_some_and(|current| Arc::ptr_eq(current, entry))
                .then(|| registrations.values.remove(&token))
                .flatten();
            registrations.active_operations -= 1;
            if registrations.active_operations == 0 {
                self.registrations_idle.notify_all();
            }
            removed
        };
        drop(removed);
    }

    pub(crate) fn commit_registration(&self) {
        let mut registrations = self.registrations.lock();
        registrations.active_operations -= 1;
        if registrations.active_operations == 0 {
            self.registrations_idle.notify_all();
        }
    }

    pub(crate) fn begin_deregistration(&self, token: Token, entry: &Arc<RegistrationEntry>) -> bool {
        let mut registrations = self.registrations.lock();
        if registrations.closed || !registrations.values.get(&token).is_some_and(|current| Arc::ptr_eq(current, entry)) {
            return false;
        }
        let active_operations = registrations
            .active_operations
            .checked_add(1)
            .expect("each active registry operation owns an existing registration lock permit");
        let removed = registrations.values.remove(&token);
        registrations.active_operations = active_operations;
        drop(registrations);
        drop(removed);
        true
    }

    pub(crate) fn finish_registry_operation(&self) {
        let mut registrations = self.registrations.lock();
        registrations.active_operations -= 1;
        if registrations.active_operations == 0 {
            self.registrations_idle.notify_all();
        }
    }

    pub(crate) fn dispatch_batch(&self, events: &[Event], resolved: &mut Vec<Option<Arc<RegistrationEntry>>>) {
        resolved.clear();
        if events.is_empty() {
            return;
        }
        let registrations = self.registrations.lock();
        resolved.extend(events.iter().map(|event| registrations.values.get(&event.token()).cloned()));
        drop(registrations);
        for (event, registration) in events.iter().zip(resolved.iter()) {
            if let Some(registration) = registration {
                registration.notify(event);
            }
        }
    }

    pub(crate) fn close_registrations(&self) {
        let registrations = {
            let mut registrations = self.registrations.lock();
            registrations.closed = true;
            while registrations.active_operations != 0 {
                registrations = self.registrations_idle.wait(registrations);
            }
            std::mem::take(&mut registrations.values)
        };

        let mut read_waiters = Vec::with_capacity(registrations.len());
        let mut write_waiters = Vec::with_capacity(registrations.len());
        for (_, registration) in registrations {
            let (read_waiter, write_waiter) = registration.close_and_take_waiters();
            read_waiters.extend(read_waiter);
            write_waiters.extend(write_waiter);
        }
        for waiter in read_waiters {
            waiter.wake();
        }
        for waiter in write_waiters {
            waiter.wake();
        }
    }

    #[cfg(test)]
    pub(crate) fn registrations_are_closed(&self) -> bool {
        self.registrations.lock().closed
    }

    pub(crate) fn wake_owner(&self) {
        self.owner_waker.wake_by_ref();
    }

    pub(crate) fn record_failure(&self, error: impl Into<WorkerFailure>) -> bool {
        let error = error.into();
        let mut failure = self.failure.lock();
        if failure.is_none() {
            *failure = Some(error);
            true
        } else {
            false
        }
    }

    pub(crate) fn take_failure(&self) -> Option<WorkerFailure> {
        self.failure.lock().take()
    }

    pub(crate) fn report_source_failure(&self, operation: SourceOperation, error: &(dyn std::error::Error + 'static)) {
        let reported = match operation {
            SourceOperation::Registration => &self.registration_failure_reported,
            SourceOperation::Deregistration => &self.deregistration_failure_reported,
        };
        if reported.compare_exchange(false, true, Ordering::Relaxed, Ordering::Relaxed).is_ok() {
            telemetry::report_source_operation_failed(&self.sink, operation, error);
        }
    }
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use std::sync::atomic::Ordering;
    use std::task::Waker;

    use mio::{Poll, Token};
    use observed::Sink;

    use super::WorkerState;

    #[test]
    #[cfg_attr(miri, ignore = "Mio uses operating-system I/O completion APIs that Miri does not support")]
    fn token_allocation_stops_before_the_reserved_waker_token() {
        let poll = Poll::new().unwrap();
        let worker = WorkerState::new(
            std::thread::current().id(),
            poll.registry().try_clone().unwrap(),
            Waker::noop().clone(),
            Sink::noop(),
        );
        worker.next_token.store(usize::MAX - 2, Ordering::Relaxed);

        assert_eq!(worker.allocate_token().unwrap(), Token(usize::MAX - 2));
        assert!(
            worker
                .allocate_token()
                .unwrap_err()
                .to_string()
                .starts_with("the Arty Mio token space is exhausted")
        );
    }
}
