// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use std::collections::HashMap;
use std::collections::hash_map::Entry;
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

/// Reserves a sentinel token for internal driver wakes.
///
/// `mio::Token` contains a `usize`, so its width fixes the token space. The
/// sentinel uses the `usize::MAX` boundary. Monotonic registration tokens start
/// at zero and stop allocating before that boundary.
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
            // #[gamma::skip(literal.int_increment, reason = "The public token contract requires uniqueness and non-reuse, not a particular first numeric value.")]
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
            // #[gamma::skip(literal.int_increment, tag = "timeout", reason = "An incorrect permit increment prevents shutdown from reaching zero active operations.")]
            .checked_add(1)
            .expect("each active registry operation owns an existing registration lock permit");
        // #[gamma::skip(stmt.delete_call, literal.int_decrement, literal.int_increment, reason = "The reservation is only an allocation hint and does not alter registration behavior.")]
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
            // #[gamma::skip(assign.sub_to_add, stmt.delete_assign, literal.int_decrement, tag = "timeout", reason = "Failing to release the registration permit can leave shutdown waiting forever.")]
            registrations.active_operations -= 1;
            // #[gamma::skip(cond.always_true, reason = "A redundant idle notification can wake waiting shutdown code without changing registration state or the shutdown result.")]
            // #[gamma::skip(cond.always_false, cond.negate, relational.eq_to_ne, literal.int_increment, stmt.delete_call, tag = "timeout", reason = "Missing the idle transition can leave a waiting shutdown thread blocked forever.")]
            if registrations.active_operations == 0 {
                self.registrations_idle.notify_all();
            }
            removed
        };
        drop(removed);
    }

    // #[gamma::skip(fn_value.unit, tag = "timeout", reason = "Skipping commit leaks the operation permit and blocks shutdown indefinitely.")]
    pub(crate) fn commit_registration(&self) {
        let mut registrations = self.registrations.lock();
        // #[gamma::skip(assign.sub_to_add, stmt.delete_assign, literal.int_decrement, tag = "timeout", reason = "Failing to release the registration permit can leave shutdown waiting forever.")]
        registrations.active_operations -= 1;
        // #[gamma::skip(cond.always_true, reason = "A redundant idle notification can wake waiting shutdown code without changing registration state or the shutdown result.")]
        // #[gamma::skip(cond.always_false, cond.negate, relational.eq_to_ne, literal.int_increment, stmt.delete_call, tag = "timeout", reason = "Missing the idle transition can leave a waiting shutdown thread blocked forever.")]
        if registrations.active_operations == 0 {
            self.registrations_idle.notify_all();
        }
    }

    pub(crate) fn begin_deregistration(&self, token: Token, entry: &Arc<RegistrationEntry>) -> bool {
        let mut registrations = self.registrations.lock();
        if registrations.closed {
            return false;
        }
        let Registrations {
            active_operations, values, ..
        } = &mut *registrations;
        match values.entry(token) {
            Entry::Occupied(occupied) if Arc::ptr_eq(occupied.get(), entry) => {
                let next_active_operations = active_operations
                    // #[gamma::skip(literal.int_increment, tag = "timeout", reason = "An incorrect permit increment prevents shutdown from reaching zero active operations.")]
                    .checked_add(1)
                    .expect("each active registry operation owns an existing registration lock permit");
                let removed = occupied.remove();
                *active_operations = next_active_operations;
                drop(registrations);
                drop(removed);
                true
            }
            _ => false,
        }
    }

    // #[gamma::skip(fn_value.unit, tag = "timeout", reason = "Skipping completion leaks the registry-operation permit and blocks shutdown indefinitely.")]
    pub(crate) fn finish_registry_operation(&self) {
        let mut registrations = self.registrations.lock();
        // #[gamma::skip(assign.sub_to_add, stmt.delete_assign, literal.int_decrement, tag = "timeout", reason = "Failing to release the registry permit can leave shutdown waiting forever.")]
        registrations.active_operations -= 1;
        // #[gamma::skip(cond.always_false, cond.always_true, cond.negate, relational.eq_to_ne, literal.int_increment, tag = "timeout", reason = "An incorrect idle transition can block shutdown while redundant notifications still converge to the same state.")]
        if registrations.active_operations == 0 {
            // #[gamma::skip(stmt.delete_call, tag = "timeout", reason = "Missing the idle notification can leave shutdown waiting after the final operation.")]
            self.registrations_idle.notify_all();
        }
    }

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

    pub(crate) fn close_registrations(&self) {
        let registrations = {
            let mut registrations = self.registrations.lock();
            registrations.closed = true;
            // #[gamma::skip(cond.negate, relational.ne_to_eq, literal.int_increment, stmt.delete_assign, tag = "timeout", reason = "A broken idle wait can busy-loop or wait after all registry operations finish.")]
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

    #[cfg(test)]
    pub(crate) fn exhaust_token_space(&self) {
        self.next_token.store(usize::MAX - 1, Ordering::Relaxed);
    }

    pub(crate) fn wake_owner(&self) {
        self.owner_waker.wake_by_ref();
    }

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
    use std::sync::Arc as StdArc;
    use std::sync::atomic::Ordering;
    use std::task::{Wake, Waker};

    use mio::net::UdpSocket;
    use mio::{Events, Interest, Poll, Token};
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
        assert!(
            worker
                .allocate_token()
                .unwrap_err()
                .to_string()
                .starts_with("the Arty Mio token space is exhausted")
        );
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
        assert!(worker.begin_deregistration(second_token, &second));
        worker.finish_registry_operation();
        worker.close_registrations();
        assert!(worker.begin_registration(worker.allocate_token().unwrap(), second).is_err());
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

        assert!(worker.begin_deregistration(first_token, &first));
        assert!(worker.begin_deregistration(second_token, &second));
        worker.finish_registry_operation();
        assert_eq!(worker.registrations.lock().active_operations, 1);
        worker.finish_registry_operation();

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
        assert!(!worker.begin_deregistration(token, &entry));
        assert!(!worker.finish_registration(token, &entry, true));
        worker.commit_registration();

        let other = Arc::new(RegistrationEntry::default());
        worker.registrations.lock().closed = false;
        worker.begin_registration(token, Arc::clone(&entry)).unwrap();
        assert!(!worker.finish_registration(token, &other, true));
        worker.commit_registration();

        worker.begin_registration(token, Arc::clone(&entry)).unwrap();
        assert!(!worker.begin_deregistration(token, &other));
        worker.rollback_registration(token, &entry);
    }

    #[test]
    #[cfg_attr(miri, ignore = "Mio uses operating-system I/O completion APIs that Miri does not support")]
    fn dispatch_batch_does_not_reuse_resolutions_from_an_earlier_batch() {
        let mut poll = Poll::new().unwrap();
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
        let mut first_source = UdpSocket::bind("127.0.0.1:0".parse().unwrap()).unwrap();
        let mut second_source = UdpSocket::bind("127.0.0.1:0".parse().unwrap()).unwrap();
        let first_sender = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
        let second_sender = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
        first_sender.connect(first_source.local_addr().unwrap()).unwrap();
        second_sender.connect(second_source.local_addr().unwrap()).unwrap();
        worker
            .registry()
            .register(&mut first_source, first_token, Interest::READABLE)
            .unwrap();
        worker
            .registry()
            .register(&mut second_source, second_token, Interest::READABLE)
            .unwrap();
        let mut events = Events::with_capacity(1);
        let mut resolved = Vec::new();

        first_sender.send(&[1]).unwrap();
        poll.poll(&mut events, None).unwrap();
        worker.dispatch_batch(&events.iter().cloned().collect::<Vec<_>>(), &mut resolved);
        assert_eq!(
            (first_wake.0.load(Ordering::Relaxed), second_wake.0.load(Ordering::Relaxed)),
            (1, 0)
        );
        assert!(first.poll_read(Waker::noop()).is_ready());
        assert!(first.poll_read(&Waker::from(StdArc::clone(&first_wake))).is_pending());

        second_sender.send(&[1]).unwrap();
        poll.poll(&mut events, None).unwrap();
        worker.dispatch_batch(&events.iter().cloned().collect::<Vec<_>>(), &mut resolved);
        assert_eq!(
            (first_wake.0.load(Ordering::Relaxed), second_wake.0.load(Ordering::Relaxed)),
            (1, 1)
        );
        assert!(first.poll_read(Waker::noop()).is_pending());
        assert!(second.poll_read(Waker::noop()).is_ready());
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
}
