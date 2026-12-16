// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Tracks workers, registrations, readiness dispatch, and shutdown state.

use std::collections::HashMap;
use std::collections::hash_map::Entry;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
#[cfg(test)]
use std::sync::mpsc::Sender;
use std::task::Waker;
use std::thread::ThreadId;

use mio::event::Event;
use mio::{Registry, Token};
use observed::Sink;
use performables::arc::Arc;
use performables::sync::condition::Condvar;
use performables::sync::mutex::Mutex;

use crate::error::{DriverClosed, DuplicateWorkerDriver, TokenSpaceExhausted, WorkerFailure};
use crate::registration::{RegistrationEntry, wake_waiters};
use crate::telemetry::{self, SourceOperation};

/// Reserves the token used to interrupt a driver's native poll.
pub(crate) const DRIVER_WAKE_TOKEN: Token = Token(usize::MAX);

/// Shares worker lookup and diagnostics across one context's clones.
pub(crate) struct ContextState {
    /// Stores active drivers by worker thread.
    workers: Mutex<HashMap<ThreadId, Arc<WorkerState>>>,
    /// Receives context and driver lifecycle events.
    sink: Sink,
    /// Elects one emitter for an unattached-context failure.
    attachment_failure_reported: AtomicBool,
}

impl ContextState {
    /// Creates empty worker lookup state.
    pub(crate) fn new(sink: Sink) -> Self {
        Self {
            workers: Mutex::new(HashMap::new()),
            sink,
            attachment_failure_reported: AtomicBool::new(false),
        }
    }

    /// Borrows the telemetry sink.
    pub(crate) const fn sink(&self) -> &Sink {
        &self.sink
    }

    /// Reports the first unattached-context failure.
    pub(crate) fn report_attachment_failure(&self, error: &crate::RegisterError) {
        // This flag only elects an emitter. The winner uses its own error and the
        // existing sink, while losers neither await nor observe winner-owned
        // data. Relaxed ordering is sufficient, and `true` does not mean that
        // telemetry emission has completed.
        if self
            .attachment_failure_reported
            .compare_exchange(false, true, Ordering::Relaxed, Ordering::Relaxed)
            .is_ok()
        {
            telemetry::report_context_attachment_failed(&self.sink, error);
        }
    }

    /// Finds the active driver for a worker thread.
    pub(crate) fn worker(&self, thread_id: ThreadId) -> Option<Arc<WorkerState>> {
        self.workers.lock().get(&thread_id).cloned()
    }

    /// Attempts a nonblocking driver lookup.
    pub(crate) fn try_worker(&self, thread_id: ThreadId) -> Option<Arc<WorkerState>> {
        self.workers.try_lock_result().ok().flatten()?.get(&thread_id).cloned()
    }

    /// Installs one driver for a worker thread.
    pub(crate) fn install(&self, worker: Arc<WorkerState>) -> Result<(), DuplicateWorkerDriver> {
        let mut workers = self.workers.lock();
        if workers.contains_key(&worker.thread_id) {
            return Err(DuplicateWorkerDriver::new());
        }
        workers.insert(worker.thread_id, worker);
        Ok(())
    }

    /// Removes a driver if the stored value is the same instance.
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

/// Owns one worker's registrations, shutdown state, and first failure.
pub(crate) struct WorkerState {
    /// Identifies the worker that owns this driver.
    pub(crate) thread_id: ThreadId,
    /// Wakes the Arty worker when it has more driver work.
    owner_waker: Waker,
    /// Allocates unique, non-reused registration tokens.
    next_token: AtomicUsize,
    /// Stores registrations and coordinates shutdown and registry ownership.
    ///
    /// Every native registry operation clones its registry while holding this
    /// lock and an `active_operations` permit. The clone is dropped before
    /// that permit is released. Once `closed` is true and all permits are
    /// released, `close_registrations` takes the final registry clone and
    /// drops it outside this lock.
    registrations: Mutex<Registrations>,
    /// Wakes shutdown after the last native registry operation completes.
    registrations_idle: Condvar,
    /// Retains the first asynchronous worker failure.
    failure: Mutex<Option<WorkerFailure>>,
    /// Receives source-operation failure events.
    sink: Sink,
    /// Elects one registration-failure event.
    registration_failure_reported: AtomicBool,
    /// Elects one deregistration-failure event.
    deregistration_failure_reported: AtomicBool,
}

impl WorkerState {
    /// Creates state for one worker and cloned native registry.
    pub(crate) fn new(thread_id: ThreadId, registry: Registry, owner_waker: Waker, sink: Sink) -> Self {
        Self {
            thread_id,
            owner_waker,
            // #[gamma::skip(literal.int_increment, reason = "The public token contract requires uniqueness and non-reuse, not a particular first numeric value.")]
            next_token: AtomicUsize::new(0),
            registrations: Mutex::new(Registrations::new(registry)),
            registrations_idle: Condvar::new(),
            failure: Mutex::new(None),
            sink,
            registration_failure_reported: AtomicBool::new(false),
            deregistration_failure_reported: AtomicBool::new(false),
        }
    }

    /// Clones the native registry while it remains available to the worker.
    #[cfg(test)]
    pub(crate) fn registry(&self) -> Option<Arc<Registry>> {
        self.registrations.lock().registry.clone()
    }

    /// Borrows the worker's telemetry sink.
    pub(crate) const fn sink(&self) -> &Sink {
        &self.sink
    }

    /// Allocates the next unique registration token.
    pub(crate) fn allocate_token(&self) -> Result<Token, TokenSpaceExhausted> {
        // The counter only elects unique numeric values; the registrations
        // mutex publishes their metadata, so relaxed ordering is sufficient.
        // The terminal counter state represents exhaustion and is never issued.
        self.next_token
            .try_update(Ordering::Relaxed, Ordering::Relaxed, |token| {
                (token < usize::MAX - 1).then_some(token + 1)
            })
            .map(Token)
            .map_err(|_exhausted| TokenSpaceExhausted::new())
    }

    /// Reserves a token and permit before native registration.
    pub(crate) fn begin_registration(&self, token: Token, entry: Arc<RegistrationEntry>) -> Result<Arc<Registry>, DriverClosed> {
        let mut registrations = self.registrations.lock();
        if registrations.closed {
            return Err(DriverClosed::new());
        }

        let registry = Arc::clone(
            registrations
                .registry
                .as_ref()
                .expect("an open worker retains its registry until shutdown observes zero active operations"),
        );
        let active_operations = registrations
            .active_operations
            // #[gamma::skip(literal.int_increment, tag = "timeout", reason = "An incorrect permit increment prevents shutdown from reaching zero active operations.")]
            .checked_add(1)
            .expect("the active-operation counter overflowed, which indicates a permit-accounting bug");
        // #[gamma::skip(stmt.delete_call, literal.int_decrement, literal.int_increment, reason = "The reservation is only an allocation hint and does not alter registration behavior.")]
        registrations.values.reserve(1);
        registrations.values.insert(token, entry);
        registrations.active_operations = active_operations;
        Ok(registry)
    }

    /// Accepts or removes a provisional registration.
    pub(crate) fn finish_registration(&self, token: Token, entry: &Arc<RegistrationEntry>, registered: bool) -> bool {
        let mut registrations = self.registrations.lock();
        let active =
            registered && !registrations.closed && registrations.values.get(&token).is_some_and(|current| Arc::ptr_eq(current, entry));
        let removed = (!active).then(|| registrations.values.remove(&token)).flatten();
        drop(registrations);
        drop(removed);
        active
    }

    /// Removes a provisional entry and releases its operation permit.
    // #[gamma::skip(fn_value.unit, tag = "timeout", reason = "Skipping rollback leaks the operation permit and blocks shutdown indefinitely.")]
    pub(crate) fn rollback_registration(&self, token: Token, entry: &Arc<RegistrationEntry>) {
        let removed = {
            let mut registrations = self.registrations.lock();
            let removed = registrations
                .values
                .get(&token)
                .is_some_and(|current| Arc::ptr_eq(current, entry))
                .then(|| registrations.values.remove(&token))
                .flatten();
            // #[gamma::skip(stmt.delete_call, tag = "timeout", reason = "Failing to release the registry-operation permit leaves shutdown waiting indefinitely.")]
            self.finish_registry_operation_locked(&mut registrations);
            removed
        };
        drop(removed);
    }

    /// Completes a native registration.
    // #[gamma::skip(fn_value.unit, tag = "timeout", reason = "Skipping commit leaks the operation permit and blocks shutdown indefinitely.")]
    pub(crate) fn commit_registration(&self) {
        // #[gamma::skip(stmt.delete_call, tag = "timeout", reason = "Failing to release the registry-operation permit leaves shutdown waiting indefinitely.")]
        self.finish_registry_operation();
    }

    /// Removes an open registration and permits native deregistration.
    pub(crate) fn begin_deregistration(&self, token: Token, entry: &Arc<RegistrationEntry>) -> Option<RegistryOperation<'_>> {
        let mut registrations = self.registrations.lock();
        if registrations.closed {
            return None;
        }
        let Registrations {
            active_operations, values, ..
        } = &mut *registrations;
        match values.entry(token) {
            Entry::Occupied(occupied) if Arc::ptr_eq(occupied.get(), entry) => {
                let next_active_operations = active_operations
                    // #[gamma::skip(literal.int_increment, tag = "timeout", reason = "An incorrect permit increment prevents shutdown from reaching zero active operations.")]
                    .checked_add(1)
                    .expect("the active-operation counter overflowed, which indicates a permit-accounting bug");
                let removed = occupied.remove();
                *active_operations = next_active_operations;
                let registry = Arc::clone(
                    registrations
                        .registry
                        .as_ref()
                        .expect("an open worker retains its registry until shutdown observes zero active operations"),
                );
                drop(registrations);
                drop(removed);
                Some(RegistryOperation {
                    worker: self,
                    registry: Some(registry),
                })
            }
            _ => None,
        }
    }

    /// Releases one native registry operation permit.
    // #[gamma::skip(fn_value.unit, tag = "timeout", reason = "Skipping completion leaks the registry-operation permit and blocks shutdown indefinitely.")]
    fn finish_registry_operation(&self) {
        let mut registrations = self.registrations.lock();
        // #[gamma::skip(stmt.delete_call, tag = "timeout", reason = "Failing to release the registry-operation permit leaves shutdown waiting indefinitely.")]
        self.finish_registry_operation_locked(&mut registrations);
    }

    /// Releases a permit while the registration table is locked.
    // #[gamma::skip(fn_value.unit, tag = "timeout", reason = "Failing to release the registry-operation permit leaves shutdown waiting indefinitely.")]
    fn finish_registry_operation_locked(&self, registrations: &mut Registrations) {
        // #[gamma::skip(assign.sub_to_add, stmt.delete_assign, literal.int_decrement, tag = "timeout", reason = "Failing to release the registry permit can leave shutdown waiting forever.")]
        registrations.active_operations -= 1;
        // #[gamma::skip(cond.always_false, cond.always_true, cond.negate, relational.eq_to_ne, literal.int_increment, tag = "timeout", reason = "An incorrect idle transition can block shutdown while redundant notifications still converge to the same state.")]
        if registrations.active_operations == 0 {
            // #[gamma::skip(stmt.delete_call, tag = "timeout", reason = "Missing the idle notification can leave shutdown waiting after the final operation.")]
            self.registrations_idle.notify_all();
        }
    }

    /// Resolves one event batch and records readiness for matching entries.
    pub(crate) fn dispatch_batch(&self, events: &[Event], resolved: &mut Vec<Option<Arc<RegistrationEntry>>>) {
        resolved.clear();
        // #[gamma::skip(cond.always_false, reason = "Processing an empty event slice performs no registration notification and produces the same cleared resolution state.")]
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

    /// Rejects new registrations and closes all current entries.
    pub(crate) fn close_registrations(&self) {
        let (registry, registrations) = {
            let mut registrations = self.registrations.lock();
            registrations.closed = true;
            #[cfg(test)]
            if let Some(checkpoint) = registrations.close_checkpoint.take() {
                _ = checkpoint.send(registrations.closed);
            }
            // #[gamma::skip(cond.negate, relational.ne_to_eq, literal.int_increment, stmt.delete_assign, tag = "timeout", reason = "A broken idle wait can busy-loop or wait after all registry operations finish.")]
            while registrations.active_operations != 0 {
                registrations = self.registrations_idle.wait(registrations);
            }
            let registry = registrations.registry.take();
            let values = std::mem::take(&mut registrations.values);
            (registry, values)
        };

        drop(registry);
        let mut waiters = Vec::new();
        for (_, registration) in registrations {
            let (read_waiter, write_waiter) = registration.close_and_take_waiters();
            if let Some(waker) = read_waiter {
                waiters.push(waker);
            }
            if let Some(waker) = write_waiter {
                waiters.push(waker);
            }
        }
        wake_waiters(waiters.into_iter().map(Some));
    }

    #[cfg(test)]
    /// Reports whether shutdown rejected new registrations.
    pub(crate) fn registrations_are_closed(&self) -> bool {
        self.registrations.lock().closed
    }

    /// Installs a test checkpoint for shutdown admission closure.
    #[cfg(test)]
    pub(crate) fn set_close_registrations_checkpoint(&self, checkpoint: Sender<bool>) {
        self.registrations.lock().close_checkpoint = Some(checkpoint);
    }

    #[cfg(test)]
    /// Moves token allocation to its exhausted state for a test.
    pub(crate) fn exhaust_token_space(&self) {
        self.next_token.store(usize::MAX - 1, Ordering::Relaxed);
    }

    /// Wakes the owning Arty worker.
    pub(crate) fn wake_owner(&self) {
        self.owner_waker.wake_by_ref();
    }

    /// Retains the first asynchronous failure.
    pub(crate) fn record_failure(&self, error: impl Into<WorkerFailure>) -> bool {
        let error = error.into();
        let mut failure = self.failure.lock();
        // #[gamma::skip(bool_expr.negate, literal.bool_flip, tag = "timeout", reason = "Returning success for an existing failure can recursively wake the owner and stall failure handling.")]
        if failure.is_none() {
            *failure = Some(error);
            true
        } else {
            false
        }
    }

    /// Takes the retained failure.
    pub(crate) fn take_failure(&self) -> Option<WorkerFailure> {
        self.failure.lock().take()
    }

    /// Reports the first source failure for one operation.
    pub(crate) fn report_source_failure(&self, operation: SourceOperation, error: &(dyn std::error::Error + 'static)) {
        let reported = match operation {
            SourceOperation::Registration => &self.registration_failure_reported,
            SourceOperation::Deregistration => &self.deregistration_failure_reported,
        };
        // This gate has the election-only semantics documented in
        // `report_attachment_failure`; a successful update does not publish
        // telemetry completion.
        if reported.compare_exchange(false, true, Ordering::Relaxed, Ordering::Relaxed).is_ok() {
            telemetry::report_source_operation_failed(&self.sink, operation, error);
        }
    }
}

/// Holds a permit while native deregistration runs.
pub(crate) struct RegistryOperation<'a> {
    /// Releases the permit when this guard is dropped.
    worker: &'a WorkerState,
    /// Keeps the registry alive until its native operation finishes.
    registry: Option<Arc<Registry>>,
}

impl RegistryOperation<'_> {
    /// Borrows the registry retained for this operation.
    pub(crate) fn registry(&self) -> &Registry {
        self.registry
            .as_deref()
            .expect("an active registry operation retains its registry until the operation permit is released")
    }
}

impl Drop for RegistryOperation<'_> {
    // #[gamma::skip(fn_value.unit, stmt.delete_call, tag = "timeout", reason = "Leaking the active registry operation prevents shutdown from observing an idle registry.")]
    fn drop(&mut self) {
        drop(self.registry.take());
        self.worker.finish_registry_operation();
    }
}

/// Tracks registration admission, permits, and entries under one lock.
struct Registrations {
    /// Keeps the registry available while registration admission is open.
    registry: Option<Arc<Registry>>,
    /// Rejects registrations after shutdown starts.
    closed: bool,
    /// Reports the admission-close transition in a test.
    #[cfg(test)]
    close_checkpoint: Option<Sender<bool>>,
    /// Counts active native registry operations.
    active_operations: usize,
    /// Stores active entries by registration token.
    values: HashMap<Token, Arc<RegistrationEntry>>,
}

impl Registrations {
    /// Creates open registration state that owns the worker registry.
    fn new(registry: Registry) -> Self {
        Self {
            registry: Some(Arc::new(registry)),
            closed: false,
            #[cfg(test)]
            close_checkpoint: None,
            // #[gamma::skip(literal.int_increment, tag = "timeout", reason = "Starting with a non-zero active-operation permit count leaves shutdown waiting indefinitely for a permit that will never be released.")]
            active_operations: 0,
            values: HashMap::new(),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::panic::{AssertUnwindSafe, catch_unwind};
    use std::sync::Arc as StdArc;
    use std::sync::atomic::Ordering;
    use std::task::{Wake, Waker};
    use std::time::Duration;

    use mio::{Events, Poll, Token};
    use observed::Sink;
    use performables::arc::Arc;

    use super::{ContextState, WorkerState};
    use crate::registration::RegistrationEntry;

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
        _ = worker.allocate_token().unwrap_err();
    }

    #[test]
    #[cfg_attr(miri, ignore = "Mio uses operating-system I/O completion APIs that Miri does not support")]
    fn closing_worker_drops_its_registry_immediately() {
        let poll = Poll::new().unwrap();
        let worker = WorkerState::new(
            std::thread::current().id(),
            poll.registry().try_clone().unwrap(),
            Waker::noop().clone(),
            Sink::noop(),
        );
        let registry = worker.registry().unwrap();
        let weak = Arc::downgrade(&registry);
        drop(registry);

        worker.close_registrations();

        assert!(worker.registry().is_none());
        assert_eq!(weak.strong_count(), 0);
    }

    #[test]
    #[cfg_attr(miri, ignore = "Mio uses operating-system I/O completion APIs that Miri does not support")]
    fn context_state_rejects_duplicates_and_removes_exact_worker() {
        let poll = Poll::new().unwrap();
        let context = ContextState::new(Sink::noop());
        let worker = Arc::new(WorkerState::new(
            std::thread::current().id(),
            poll.registry().try_clone().unwrap(),
            Waker::noop().clone(),
            Sink::noop(),
        ));
        context.install(Arc::clone(&worker)).unwrap();
        assert!(context.install(Arc::clone(&worker)).is_err());
        assert!(Arc::ptr_eq(&context.worker(worker.thread_id).unwrap(), &worker));
        assert!(Arc::ptr_eq(&context.try_worker(worker.thread_id).unwrap(), &worker));

        context.remove(&worker);
        assert!(context.worker(worker.thread_id).is_none());
        context.install(Arc::clone(&worker)).unwrap();
    }

    #[test]
    fn context_lookup_does_not_panic_while_the_worker_map_is_locked() {
        let context = ContextState::new(Sink::noop());
        let _workers = context.workers.lock();

        assert!(context.try_worker(std::thread::current().id()).is_none());
    }

    #[test]
    #[cfg_attr(miri, ignore = "Mio uses operating-system I/O completion APIs that Miri does not support")]
    fn closing_worker_wakes_read_and_write_waiters() {
        let poll = Poll::new().unwrap();
        let worker = WorkerState::new(
            std::thread::current().id(),
            poll.registry().try_clone().unwrap(),
            Waker::noop().clone(),
            Sink::noop(),
        );
        let entry = Arc::new(RegistrationEntry::default());
        let token = worker.allocate_token().unwrap();
        worker.begin_registration(token, Arc::clone(&entry)).unwrap();
        assert!(worker.finish_registration(token, &entry, true));
        worker.commit_registration();

        let read = StdArc::new(WakeCount::default());
        let write = StdArc::new(WakeCount::default());
        assert!(entry.poll_read(&Waker::from(StdArc::clone(&read))).is_pending());
        assert!(entry.poll_write(&Waker::from(StdArc::clone(&write))).is_pending());

        worker.close_registrations();
        assert!(worker.registrations_are_closed());
        assert_eq!((read.0.load(Ordering::Relaxed), write.0.load(Ordering::Relaxed)), (1, 1));
    }

    #[test]
    #[cfg_attr(miri, ignore = "Mio uses operating-system I/O completion APIs that Miri does not support")]
    fn closing_worker_continues_waking_waiters_after_one_wake_panics() {
        let poll = Poll::new().unwrap();
        let worker = WorkerState::new(
            std::thread::current().id(),
            poll.registry().try_clone().unwrap(),
            Waker::noop().clone(),
            Sink::noop(),
        );
        let entry = Arc::new(RegistrationEntry::default());
        let token = worker.allocate_token().unwrap();
        worker.begin_registration(token, Arc::clone(&entry)).unwrap();
        assert!(worker.finish_registration(token, &entry, true));
        worker.commit_registration();

        let write = StdArc::new(WakeCount::default());
        assert!(entry.poll_read(&Waker::from(StdArc::new(PanickingWake))).is_pending());
        assert!(entry.poll_write(&Waker::from(StdArc::clone(&write))).is_pending());

        let panic = catch_unwind(AssertUnwindSafe(|| worker.close_registrations()));
        _ = panic.unwrap_err();
        assert_eq!(write.0.load(Ordering::Relaxed), 1);
    }

    #[test]
    #[cfg_attr(miri, ignore = "Mio uses operating-system I/O completion APIs that Miri does not support")]
    fn registration_transaction_cleanup_releases_active_operations() {
        let poll = Poll::new().unwrap();
        let worker = WorkerState::new(
            std::thread::current().id(),
            poll.registry().try_clone().unwrap(),
            Waker::noop().clone(),
            Sink::noop(),
        );
        let first = Arc::new(RegistrationEntry::default());
        let first_token = worker.allocate_token().unwrap();
        worker.begin_registration(first_token, Arc::clone(&first)).unwrap();
        worker.rollback_registration(first_token, &first);

        let second = Arc::new(RegistrationEntry::default());
        let second_token = worker.allocate_token().unwrap();
        worker.begin_registration(second_token, Arc::clone(&second)).unwrap();
        assert!(worker.finish_registration(second_token, &second, true));
        worker.commit_registration();
        assert!(worker.begin_deregistration(second_token, &second).is_some());
        worker.close_registrations();
        _ = worker.begin_registration(worker.allocate_token().unwrap(), second).err().unwrap();
    }

    #[test]
    #[cfg_attr(miri, ignore = "Mio uses operating-system I/O completion APIs that Miri does not support")]
    fn registration_cleanup_allows_another_active_operation_to_finish() {
        let poll = Poll::new().unwrap();
        let worker = WorkerState::new(
            std::thread::current().id(),
            poll.registry().try_clone().unwrap(),
            Waker::noop().clone(),
            Sink::noop(),
        );

        let first = Arc::new(RegistrationEntry::default());
        let second = Arc::new(RegistrationEntry::default());
        let first_token = worker.allocate_token().unwrap();
        let second_token = worker.allocate_token().unwrap();
        worker.begin_registration(first_token, Arc::clone(&first)).unwrap();
        worker.begin_registration(second_token, Arc::clone(&second)).unwrap();
        worker.rollback_registration(first_token, &first);
        assert_eq!(worker.registrations.lock().active_operations, 1);
        worker.rollback_registration(second_token, &second);

        let first = Arc::new(RegistrationEntry::default());
        let second = Arc::new(RegistrationEntry::default());
        let first_token = worker.allocate_token().unwrap();
        let second_token = worker.allocate_token().unwrap();
        worker.begin_registration(first_token, Arc::clone(&first)).unwrap();
        worker.begin_registration(second_token, Arc::clone(&second)).unwrap();
        assert!(worker.finish_registration(first_token, &first, true));
        assert!(worker.finish_registration(second_token, &second, true));
        worker.commit_registration();
        assert_eq!(worker.registrations.lock().active_operations, 1);
        worker.commit_registration();

        let first_operation = worker.begin_deregistration(first_token, &first);
        let second_operation = worker.begin_deregistration(second_token, &second);
        assert!(first_operation.is_some());
        assert!(second_operation.is_some());
        drop(first_operation);
        assert_eq!(worker.registrations.lock().active_operations, 1);
        drop(second_operation);

        worker.close_registrations();
        assert!(worker.registrations_are_closed());
    }

    #[test]
    #[cfg_attr(miri, ignore = "Mio uses operating-system I/O completion APIs that Miri does not support")]
    fn failed_and_closed_registration_transitions_reject_active_state() {
        let poll = Poll::new().unwrap();
        let worker = WorkerState::new(
            std::thread::current().id(),
            poll.registry().try_clone().unwrap(),
            Waker::noop().clone(),
            Sink::noop(),
        );
        let entry = Arc::new(RegistrationEntry::default());
        let token = worker.allocate_token().unwrap();
        worker.begin_registration(token, Arc::clone(&entry)).unwrap();
        assert!(!worker.finish_registration(token, &entry, false));
        worker.commit_registration();

        let entry = Arc::new(RegistrationEntry::default());
        let token = worker.allocate_token().unwrap();
        worker.begin_registration(token, Arc::clone(&entry)).unwrap();
        worker.registrations.lock().closed = true;
        assert!(worker.begin_deregistration(token, &entry).is_none());
        assert!(!worker.finish_registration(token, &entry, true));
        worker.commit_registration();

        let other = Arc::new(RegistrationEntry::default());
        worker.registrations.lock().closed = false;
        worker.begin_registration(token, Arc::clone(&entry)).unwrap();
        assert!(!worker.finish_registration(token, &other, true));
        worker.commit_registration();

        worker.begin_registration(token, Arc::clone(&entry)).unwrap();
        assert!(worker.begin_deregistration(token, &other).is_none());
        worker.rollback_registration(token, &entry);
    }

    #[test]
    #[cfg_attr(miri, ignore = "Mio uses operating-system I/O completion APIs that Miri does not support")]
    fn dispatch_batch_does_not_reuse_resolutions_from_an_earlier_batch() {
        let poll = Poll::new().unwrap();
        let worker = WorkerState::new(
            std::thread::current().id(),
            poll.registry().try_clone().unwrap(),
            Waker::noop().clone(),
            Sink::noop(),
        );
        let first = Arc::new(RegistrationEntry::default());
        let second = Arc::new(RegistrationEntry::default());
        let first_token = worker.allocate_token().unwrap();
        let second_token = worker.allocate_token().unwrap();
        worker.begin_registration(first_token, Arc::clone(&first)).unwrap();
        assert!(worker.finish_registration(first_token, &first, true));
        worker.commit_registration();
        worker.begin_registration(second_token, Arc::clone(&second)).unwrap();
        assert!(worker.finish_registration(second_token, &second, true));
        worker.commit_registration();

        let first_wake = StdArc::new(WakeCount::default());
        let second_wake = StdArc::new(WakeCount::default());
        assert!(first.poll_read(&Waker::from(StdArc::clone(&first_wake))).is_pending());
        assert!(second.poll_read(&Waker::from(StdArc::clone(&second_wake))).is_pending());
        let mut resolved = Vec::new();

        worker.dispatch_batch(&[wake_event_for(first_token)], &mut resolved);
        assert_eq!(
            (first_wake.0.load(Ordering::Relaxed), second_wake.0.load(Ordering::Relaxed)),
            (1, 0)
        );
        assert!(matches!(first.poll_read(Waker::noop()), std::task::Poll::Ready(Ok(()))));
        assert!(first.poll_read(&Waker::from(StdArc::clone(&first_wake))).is_pending());

        worker.dispatch_batch(&[wake_event_for(second_token)], &mut resolved);
        assert_eq!(
            (first_wake.0.load(Ordering::Relaxed), second_wake.0.load(Ordering::Relaxed)),
            (1, 1)
        );
        assert!(first.poll_read(Waker::noop()).is_pending());
        assert!(matches!(second.poll_read(Waker::noop()), std::task::Poll::Ready(Ok(()))));
    }

    /// Creates a readable event for a registration token.
    fn wake_event_for(token: Token) -> mio::event::Event {
        let mut poll = Poll::new().unwrap();
        let waker = mio::Waker::new(poll.registry(), token).unwrap();
        let mut events = Events::with_capacity(1);
        waker.wake().unwrap();
        poll.poll(&mut events, Some(Duration::ZERO)).unwrap();
        events.iter().next().unwrap().clone()
    }

    #[derive(Default)]
    struct WakeCount(std::sync::atomic::AtomicUsize);

    impl Wake for WakeCount {
        fn wake(self: StdArc<Self>) {
            self.0.fetch_add(1, Ordering::Relaxed);
        }

        fn wake_by_ref(self: &StdArc<Self>) {
            self.0.fetch_add(1, Ordering::Relaxed);
        }
    }

    /// Produces a scripted wake panic during shutdown.
    struct PanickingWake;

    impl Wake for PanickingWake {
        fn wake(self: StdArc<Self>) {
            panic!("scripted shutdown waiter panic");
        }
    }
}
