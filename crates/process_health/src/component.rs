// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use std::any::type_name;
use std::fmt::{self, Debug, Formatter};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex, PoisonError, Weak};

use arc_swap::{ArcSwap, ArcSwapOption};
use foldhash::HashMap;
use performables::sync::channel::{WatchSender, watch};
use thread_aware::{Thread, ThreadAware};

use crate::aggregator::{ProcessAggregate, ProcessBlockers};
use crate::publisher::Publisher;
use crate::report::Snapshot;
use crate::worker::{Changes, Work, Worker};
use crate::{Attribute, Health, Report, Signal};

// Bound a busy component's turn without rebuilding its snapshot after every slot.
const MAX_BATCH: usize = 256;

/// One logical application subsystem, aggregating the signals of its publishers.
///
/// A component's health is the worst signal among its active publishers. A component without
/// publishers is `Unhealthy`. Clones refer to the same logical component; each clone has an
/// independent [`changed`](Self::changed) notification cursor. The component stops and
/// unregisters from its [`Aggregator`](crate::Aggregator) after its last handle and publisher drop.
///
/// # Examples
///
/// ```
/// use health::{Aggregator, Health};
/// use observed::Sink;
///
/// # futures::executor::block_on(async {
/// let aggregator = Aggregator::new(Sink::noop());
/// let mut database = aggregator.component("database");
/// assert_eq!(database.health(), Health::Unhealthy);
///
/// let mut publisher = database.publisher();
/// while database.health() != Health::Healthy {
///     database.changed().await;
/// }
///
/// publisher.degraded("high latency");
/// while database.health() != Health::Degraded {
///     database.changed().await;
/// }
///
/// drop(publisher);
/// while database.health() != Health::Unhealthy {
///     database.changed().await;
/// }
/// # });
/// ```
pub struct Component {
    owner: Arc<ComponentOwner>,
    changes: Changes,
}

impl Component {
    pub(crate) fn new(owner: Arc<ComponentOwner>) -> Self {
        let changes = owner.worker.subscribe(&owner.shared.changes);
        Self { owner, changes }
    }

    /// Creates an independently owned publisher in `Healthy` state with no attributes.
    ///
    /// This is shorthand for [`publisher_with`](Self::publisher_with) with a healthy signal.
    #[must_use]
    pub fn publisher(&self) -> Publisher {
        Publisher::register_owned(&self.owner, Signal::healthy())
    }

    /// Creates an independently owned publisher with its initial signal.
    ///
    /// The publisher stores the signal before its first aggregation turn. An unhealthy signal
    /// reserves readiness so another worker turn cannot publish a premature recovery before this
    /// signal is processed. Component state, process state, and reports still change asynchronously.
    ///
    /// # Examples
    ///
    /// ```
    /// use health::{Aggregator, Health};
    /// use observed::Sink;
    ///
    /// let aggregator = Aggregator::new(Sink::noop());
    /// let mut database = aggregator.component("database");
    /// let _publisher = database.publisher_with(Health::Degraded, [("reason", "warming")]);
    ///
    /// # futures::executor::block_on(async {
    /// while database.health() != Health::Degraded {
    ///     database.changed().await;
    /// }
    /// # });
    /// ```
    #[must_use]
    pub fn publisher_with(&self, state: Health, attributes: impl IntoIterator<Item = impl Into<Attribute>>) -> Publisher {
        Publisher::register_owned(&self.owner, Signal::new(state, attributes.into_iter().map(Into::into).collect()))
    }

    /// Waits until the component state or report data may have changed.
    ///
    /// Several updates can produce one notification. Read the latest [`health`](Self::health)
    /// or [`report`](Self::report) rather than expecting a notification for each transition.
    /// The worker-exit rules are the same as for [`Monitor::changed`](crate::Monitor::changed).
    pub async fn changed(&mut self) {
        self.changes.wait(&self.owner.worker).await;
    }

    /// Returns the current aggregate component state.
    ///
    /// Returns [`Health::Unhealthy`] if the worker has stopped.
    #[must_use]
    pub fn health(&self) -> Health {
        if self.owner.worker.is_running() {
            self.owner.shared.snapshot.load().health()
        } else {
            Health::Unhealthy
        }
    }

    /// Returns a consistent snapshot of the component's publisher signals.
    ///
    /// If the worker has stopped, this returns its last snapshot. The report can still show
    /// `Healthy` even though [`health`](Self::health) returns `Unhealthy`.
    #[expect(
        clippy::unused_async,
        reason = "the contract allows report assembly to wait for the component owner"
    )]
    pub async fn report(&self) -> Report {
        self.owner.shared.report()
    }
}

impl Clone for Component {
    fn clone(&self) -> Self {
        Self {
            owner: Arc::clone(&self.owner),
            changes: self.changes.clone(),
        }
    }
}

impl Debug for Component {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        f.debug_struct(type_name::<Self>())
            .field("name", &self.owner.shared.name)
            .field("state", &self.health())
            .finish_non_exhaustive()
    }
}

// Relocation keeps the handle to the same logical component; the shared owner is thread-safe.
impl ThreadAware for Component {
    fn relocate(&mut self, _source: Option<&Thread>, _destination: &Thread) {}
}

/// Owns the logical component independently of in-flight publisher updates.
pub(crate) struct ComponentOwner {
    pub(crate) shared: Arc<ComponentShared>,
    worker: Arc<Worker>,
}

impl ComponentOwner {
    pub(crate) fn new(shared: Arc<ComponentShared>, worker: Arc<Worker>) -> Arc<Self> {
        Arc::new(Self { shared, worker })
    }
}

impl Drop for ComponentOwner {
    fn drop(&mut self) {
        let registration_slot = &self.shared.dispatch.registration;
        // Keep a veto until the worker removes this exact registration. New publications have
        // no access after retirement; already admitted ones finish against the old registration.
        let registration = registration_slot.load();
        let registration = registration.as_ref().expect("only the last owner retires its registration");
        registration.update(Registration::block);
        registration_slot.store(None);
    }
}

/// The last published snapshot outlives the worker's mutable state and slot queue.
pub(crate) struct ComponentShared {
    name: Arc<str>,
    pub(crate) id: u64,
    pub(crate) next_publisher: AtomicU64,
    pub(crate) dispatch: Arc<ComponentDispatch>,
    snapshot: ArcSwap<Snapshot>,
    changes: WatchSender<()>,
}

/// Only the worker owns the receiver, so its exit releases queued slots even if readers survive.
pub(crate) struct ComponentActor {
    updates: Receiver<Arc<Slot>>,
    signals: HashMap<u64, Arc<Signal>>,
    dirty: bool,
}

impl ComponentShared {
    pub(crate) fn new(
        name: Arc<str>,
        id: u64,
        worker: Sender<Work>,
        process_blockers: Arc<ProcessBlockers>,
    ) -> (Arc<Self>, ComponentActor) {
        let (updates, receiver) = mpsc::channel();
        let (changes, _) = watch(());
        // Register the empty-component veto before any publisher can obtain the component.
        process_blockers.update(|blockers| *blockers += 1);
        let shared = Arc::new_cyclic(|component| Self {
            name,
            id,
            next_publisher: AtomicU64::default(),
            dispatch: Arc::new(ComponentDispatch {
                component: Weak::clone(component),
                updates,
                registration: ArcSwapOption::from_pointee(Registration {
                    id,
                    worker: worker.clone(),
                    process_blockers,
                    state: Mutex::new(RegistrationState { live: 0, blockers: 1 }),
                }),
                worker,
                scheduled: AtomicBool::new(false),
            }),
            snapshot: ArcSwap::from_pointee(Snapshot::default()),
            changes,
        });
        let actor = ComponentActor {
            updates: receiver,
            signals: HashMap::default(),
            dirty: false,
        };
        (shared, actor)
    }

    pub(crate) fn report(&self) -> Report {
        Report::new(Arc::clone(&self.name), self.snapshot.load_full())
    }

    pub(crate) fn is_registered(&self) -> bool {
        self.dispatch.registration.load().is_some()
    }

    pub(crate) fn process(&self, actor: &mut ComponentActor, aggregate: &mut ProcessAggregate) {
        // Release: a publisher can schedule another pass while this one is running.
        self.dispatch.scheduled.store(false, Ordering::Release);
        let mut processed = 0;
        let ComponentActor { updates, signals, dirty } = actor;
        for slot in updates.try_iter().take(MAX_BATCH) {
            processed += 1;
            // AcqRel: clearing the flag before reading the slot makes a concurrent publisher
            // either observe the cleared flag and enqueue again or publish its contents before
            // this swap so the reads below observe them.
            slot.queued.swap(false, Ordering::AcqRel);
            if slot.removed.load(Ordering::Acquire) {
                *dirty |= signals.remove(&slot.id).is_some();
            } else if let Some(signal) = slot.pending.swap(None) {
                signals.insert(slot.id, signal);
                *dirty = true;
            }
        }

        if processed == MAX_BATCH {
            self.dispatch.schedule();
        }
        if !*dirty {
            aggregate.refresh(false);
            return;
        }

        let snapshot = Snapshot::collect(signals.values());
        let state = snapshot.health();
        // A recovery can coalesce into a slot ahead of another publisher's failure. Keep the
        // last whole report and retry on the next turn, even if it only removes an unseen slot.
        let snapshot = Arc::new(snapshot);
        let process_changed = if state == Health::Healthy {
            let registration = self.dispatch.registration.load();
            let Some(registration) = registration.as_ref() else { return };
            let Some(changed) = registration.publish_if_unblocked(|| {
                self.snapshot.store(Arc::clone(&snapshot));
                aggregate.set_deferred(self.id, state)
            }) else {
                return;
            };
            changed
        } else {
            self.snapshot.store(snapshot);
            aggregate.set_deferred(self.id, state)
        };
        *dirty = false;
        aggregate.notify(process_changed);
        self.changes.send_replace(());
    }
}

/// An update path that does not own the component or its worker.
pub(crate) struct ComponentDispatch {
    pub(crate) component: Weak<ComponentShared>,
    updates: Sender<Arc<Slot>>,
    worker: Sender<Work>,
    pub(crate) registration: ArcSwapOption<Registration>,
    scheduled: AtomicBool,
}

/// Publishers borrow the registration only for an update, never across a notification.
///
/// An empty component or a non-healthy publisher blocks readiness. Reserve at the process
/// and component levels before publishing the update. Registration changes lock component state
/// first, then process blockers, and update both counts while both locks are held. Healthy
/// component publication holds the component lock through its snapshot and process update;
/// healthy process publication holds the process lock through its health swap. Notifications run
/// after both locks are released. The first healthy publisher releases the empty component's
/// reservation, and a departing last publisher leaves one behind.
pub(crate) struct Registration {
    id: u64,
    worker: Sender<Work>,
    process_blockers: Arc<ProcessBlockers>,
    state: Mutex<RegistrationState>,
}

struct RegistrationState {
    live: usize,
    blockers: usize,
}

impl Registration {
    fn update(&self, update: impl FnOnce(&mut RegistrationState, &mut usize)) {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        self.process_blockers
            .update(|process_blockers| update(&mut state, process_blockers));
    }

    fn publish_if_unblocked<T>(&self, publish: impl FnOnce() -> T) -> Option<T> {
        let state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        if state.blockers != 0 {
            return None;
        }
        Some(publish())
    }

    fn block(state: &mut RegistrationState, process_blockers: &mut usize) {
        *process_blockers += 1;
        state.blockers += 1;
    }

    fn unblock(state: &mut RegistrationState, process_blockers: &mut usize) {
        debug_assert!(
            state.blockers > 0 && *process_blockers > 0,
            "a release needs an existing reservation"
        );
        state.blockers -= 1;
        *process_blockers -= 1;
    }

    pub(crate) fn admit(&self, state: Health) {
        self.update(|reservation, process_blockers| {
            if state != Health::Healthy {
                Self::block(reservation, process_blockers);
            }
            let was_empty = reservation.live == 0;
            reservation.live += 1;
            if was_empty {
                Self::unblock(reservation, process_blockers);
            }
        });
    }

    pub(crate) fn change_health(&self, previous: Health, next: Health) {
        if previous == Health::Healthy && next != Health::Healthy {
            self.update(Self::block);
        } else if previous != Health::Healthy && next == Health::Healthy {
            self.update(Self::unblock);
        }
    }

    pub(crate) fn leave(&self, state: Health) {
        self.update(|reservation, process_blockers| {
            // Transfer the leaving publisher's veto to the empty component if it was the last.
            // A healthy publisher must reserve one before a concurrent registration can claim it.
            if state == Health::Healthy {
                Self::block(reservation, process_blockers);
            }
            let live_before = reservation.live;
            debug_assert!(live_before > 0, "only a live publisher can leave");
            reservation.live -= 1;
            if live_before != 1 {
                Self::unblock(reservation, process_blockers);
            }
        });
    }
}

impl Drop for Registration {
    fn drop(&mut self) {
        let blockers = self.state.get_mut().unwrap_or_else(PoisonError::into_inner).blockers;
        let _ = self.worker.send(Work::Remove(self.id, blockers));
    }
}

impl ComponentDispatch {
    pub(crate) fn enqueue(&self, slot: &Arc<Slot>) {
        // AcqRel: Release publishes the slot contents to the worker that clears this flag;
        // Acquire observes the worker's previous clear.
        if slot.queued.swap(true, Ordering::AcqRel) {
            return;
        }
        if self.updates.send(Arc::clone(slot)).is_ok() {
            self.schedule();
        }
    }

    fn schedule(&self) {
        // AcqRel: Release publishes queued updates; Acquire observes the worker's previous clear.
        if !self.scheduled.swap(true, Ordering::AcqRel) {
            // Closure means the worker stopped or its owners are gone. Startup failure is logged,
            // and an unexpected worker panic follows the application's panic policy.
            let _ = self.worker.send(Work::Component(Weak::clone(&self.component)));
        }
    }
}

/// Holds only the latest update while the publisher waits in the queue.
pub(crate) struct Slot {
    pub(crate) id: u64,
    pub(crate) pending: ArcSwapOption<Signal>,
    pub(crate) queued: AtomicBool,
    pub(crate) removed: AtomicBool,
}

#[cfg(test)]
mod tests {
    use futures::FutureExt;
    use observed::Sink;

    use super::*;

    #[test]
    fn aggregator_clones_share_component_owners() {
        use crate::Aggregator;

        let root = Aggregator::new(Sink::noop());
        let clone = root.clone();
        let first = root.component("clients");
        let second = clone.component("clients");

        assert!(Arc::ptr_eq(&first.owner, &second.owner));
    }

    #[test]
    fn registration_drop_sends_the_component_id_to_the_worker() {
        let (work, pending) = mpsc::channel();
        let (shared, actor) = ComponentShared::new(Arc::from("clients"), 7, work, Arc::default());

        drop(actor);
        drop(shared);

        assert!(matches!(pending.try_recv(), Ok(Work::Remove(7, 1))));
    }

    #[test]
    fn publisher_keeps_registration_after_component_handle_drops() {
        use crate::Aggregator;

        let root = Aggregator::new(Sink::noop());
        let component = root.component("clients");
        let shared = Arc::clone(&component.owner.shared);
        let publisher = component.publisher();

        drop(component);
        assert!(shared.is_registered());
        drop(publisher);
        assert!(!shared.is_registered());
    }

    #[test]
    fn publisher_registration_initializes_and_enqueues_its_slot() {
        let process_blockers = Arc::new(ProcessBlockers::default());
        let (work, pending) = mpsc::channel();
        let (clients, _actor) = ComponentShared::new(Arc::from("clients"), 1, work, Arc::clone(&process_blockers));
        let publisher = Publisher::register_test(&clients).unwrap();

        assert!(publisher.slot_test().queued.load(Ordering::Acquire));
        assert!(!publisher.slot_test().removed.load(Ordering::Acquire));
        process_blockers.update(|count| assert_eq!(*count, 0));
        assert!(matches!(pending.try_recv(), Ok(Work::Component(_))));
    }

    #[test]
    fn publisher_replacement_enqueues_after_a_completed_turn() {
        let (work, pending) = mpsc::channel();
        let (clients, mut actor) = ComponentShared::new(Arc::from("clients"), 1, work, Arc::default());
        let mut publisher = Publisher::register_test(&clients).unwrap();
        let Work::Component(component) = pending.try_recv().unwrap() else {
            panic!("registration must enqueue a component turn");
        };
        component
            .upgrade()
            .unwrap()
            .process(&mut actor, &mut ProcessAggregate::new(Weak::new()));

        publisher.degraded("retrying");

        assert!(matches!(pending.try_recv(), Ok(Work::Component(_))));
    }

    #[test]
    fn initial_unhealthy_publisher_keeps_readiness_reserved_before_its_turn() {
        let process_blockers = Arc::new(ProcessBlockers::default());
        let (work, pending) = mpsc::channel();
        let (clients, _actor) = ComponentShared::new(Arc::from("clients"), 1, work, Arc::clone(&process_blockers));

        let publisher = Publisher::register_with_signal_test(
            &clients,
            Signal::new(Health::Unhealthy, Box::new([Attribute::from(("reason", "starting"))])),
        )
        .unwrap();

        assert_eq!(publisher.signal_test().health(), Health::Unhealthy);
        process_blockers.update(|count| assert_eq!(*count, 1));
        assert!(matches!(pending.try_recv(), Ok(Work::Component(_))));
    }

    #[test]
    fn healthy_component_publication_holds_the_reservation_gate() {
        let (worker, _pending) = mpsc::channel();
        let registration = Registration {
            id: 1,
            worker,
            process_blockers: Arc::default(),
            state: Mutex::new(RegistrationState { live: 1, blockers: 0 }),
        };

        assert!(
            registration
                .publish_if_unblocked(|| {
                    assert!(matches!(registration.state.try_lock(), Err(std::sync::TryLockError::WouldBlock)));
                })
                .is_some()
        );
        registration.change_health(Health::Healthy, Health::Unhealthy);
        assert!(
            registration
                .publish_if_unblocked(|| panic!("blocked recovery must not publish"))
                .is_none()
        );
    }

    #[test]
    fn process_notifications_run_after_component_reservations_unlock() {
        use std::pin::pin;
        use std::task::{Context, Wake, Waker};

        struct CheckUnlocked {
            registration: Arc<Registration>,
            observed: mpsc::Sender<bool>,
        }

        impl Wake for CheckUnlocked {
            fn wake(self: Arc<Self>) {
                self.observed.send(self.registration.state.try_lock().is_ok()).unwrap();
            }
        }

        use crate::Aggregator;

        let root = Aggregator::new(Sink::noop());
        let mut component = root.component("database");
        let mut publisher = component.publisher();
        futures::executor::block_on(component.changed());
        publisher.degraded("retrying");
        futures::executor::block_on(component.changed());
        let registration = component.owner.shared.dispatch.registration.load_full().unwrap();
        let mut monitor = root.monitor();
        let mut changed = pin!(monitor.changed());
        let (observed, result) = mpsc::channel();
        let waker = Waker::from(Arc::new(CheckUnlocked { registration, observed }));
        assert!(changed.as_mut().poll(&mut Context::from_waker(&waker)).is_pending());

        publisher.publish(Health::Healthy, Vec::<Attribute>::new());

        futures::executor::block_on(component.changed());
        assert!(
            result.try_recv().unwrap(),
            "process notifications must run outside component reservations"
        );
    }

    #[test]
    #[cfg_attr(panic = "abort", ignore = "requires worker unwinding")]
    fn worker_exit_releases_slots_queued_before_and_after_failure() {
        use std::cell::OnceCell;
        use std::pin::pin;
        use std::task::{Context, Wake, Waker};
        use std::time::Duration;

        use crate::Aggregator;

        fn receive<T>(rx: &Receiver<T>) -> Result<T, mpsc::RecvTimeoutError> {
            if testing_aids::is_mutation_testing() {
                rx.recv().map_err(Into::into)
            } else {
                rx.recv_timeout(Duration::from_secs(5))
            }
        }

        fn transient_slot(component: &Component) -> Weak<Slot> {
            let mut publisher = component.publisher();
            publisher.degraded("local signal");
            assert_eq!(publisher.signal_test().health(), Health::Degraded);
            Arc::downgrade(publisher.slot_test())
        }

        struct Fail(Component, Sender<(Weak<Slot>, Receiver<()>)>);
        impl Wake for Fail {
            fn wake(self: Arc<Self>) {
                thread_local! { static ALIVE: OnceCell<Sender<()>> = const { OnceCell::new() }; }
                ALIVE.with(|alive| {
                    alive.get_or_init(|| {
                        let (sender, exited) = mpsc::channel();
                        self.1.send((transient_slot(&self.0), exited)).unwrap();
                        sender
                    });
                });
                panic!("simulated observer failure");
            }
        }

        let root = Aggregator::new(Sink::noop());
        let mut component = root.component("database");
        let mut writer = component.publisher();
        futures::executor::block_on(component.changed());
        drop(root);
        let (queued, received) = mpsc::channel();
        let waker = Waker::from(Arc::new(Fail(component.clone(), queued)));
        let mut cursor = component.clone();
        let mut changed = pin!(cursor.changed());
        assert!(changed.as_mut().poll(&mut Context::from_waker(&waker)).is_pending());
        writer.degraded("trigger");
        let (before, exited) = receive(&received).unwrap();
        assert_eq!(receive(&exited), Err(mpsc::RecvTimeoutError::Disconnected));
        let after = transient_slot(&component);
        assert_eq!([before.strong_count(), after.strong_count()], [0, 0]);
    }

    #[test]
    fn empty_live_set_does_not_publish_a_ready_snapshot_between_turns() {
        let (work, pending) = mpsc::channel();
        let (clients, mut actor) = ComponentShared::new(Arc::from("clients"), 1, work, Arc::default());
        let mut aggregate = ProcessAggregate::new(Weak::new());
        let mut advance = || {
            let Work::Component(component) = pending.try_recv().unwrap() else {
                panic!("expected component work");
            };
            component.upgrade().unwrap().process(&mut actor, &mut aggregate);
        };

        let mut first = Publisher::register_test(&clients).unwrap();
        first.publish(Health::Unhealthy, [("attempt", "1")]);
        let second = Publisher::register_test(&clients).unwrap();
        advance();
        let changes = clients.changes.subscribe();
        first.publish(Health::Unhealthy, [("attempt", "2")]);
        for _ in 1..MAX_BATCH {
            drop(Publisher::register_test(&clients).unwrap());
        }
        drop(second);
        drop(first);
        advance();
        let retained = clients.report();
        assert_eq!(retained.health(), Health::Unhealthy);
        assert_eq!(retained.publisher_count(Health::Unhealthy), 1);
        assert_eq!(retained.publisher_count(Health::Healthy), 1);
        assert!(changes.changed_async().now_or_never().is_none());
        advance();
        assert!(changes.changed_async().now_or_never().is_some());
        let empty = clients.report();
        assert_eq!(empty.health(), Health::Unhealthy);
        assert_eq!(empty.publisher_count(Health::Unhealthy), 0);
        assert_eq!(empty.publisher_count(Health::Healthy), 0);
    }

    #[test]
    fn overlapping_failures_do_not_publish_a_ready_snapshot_between_turns() {
        let (work, pending) = mpsc::channel();
        let (clients, mut actor) = ComponentShared::new(Arc::from("clients"), 1, work, Arc::default());
        let mut aggregate = ProcessAggregate::new(Weak::new());
        let mut advance = || {
            let Work::Component(component) = pending.try_recv().unwrap() else {
                panic!("expected component work");
            };
            component.upgrade().unwrap().process(&mut actor, &mut aggregate);
        };

        let mut first = Publisher::register_test(&clients).unwrap();
        first.publish(Health::Unhealthy, [("attempt", "1")]);
        advance();
        assert_eq!(clients.report().publisher_count(Health::Unhealthy), 1);

        first.publish(Health::Unhealthy, [("attempt", "2")]);
        let _healthy: Vec<_> = (1..MAX_BATCH).map(|_| Publisher::register_test(&clients).unwrap()).collect();
        let mut second = Publisher::register_test(&clients).unwrap();
        second.degraded("retrying");
        second.publish(Health::Unhealthy, [("attempt", "1")]);
        first.publish(Health::Healthy, [("attempt", "3")]);
        advance();
        assert_eq!(clients.report().health(), Health::Unhealthy);

        // Removing the second publisher before its first snapshot is otherwise a no-op.
        drop(second);
        advance();
        let recovered = clients.report();
        assert_eq!(recovered.health(), Health::Healthy);
        assert_eq!(recovered.publisher_count(Health::Healthy), MAX_BATCH);
    }

    #[test]
    fn queued_bursts_coalesce_and_resume_without_another_publish() {
        let (work, pending) = mpsc::channel();
        let (clients, mut actor) = ComponentShared::new(Arc::from("clients"), 1, work, Arc::default());
        let mut aggregate = ProcessAggregate::new(Weak::new());
        let changes = clients.changes.subscribe();
        let mut publishers: Vec<_> = (0..=MAX_BATCH).map(|_| Publisher::register_test(&clients).unwrap()).collect();
        for publisher in &mut publishers {
            publisher.degraded("busy");
        }
        let mut advance = |aggregate: &mut ProcessAggregate| {
            let Work::Component(component) = pending.try_recv().unwrap() else {
                panic!("expected component work");
            };
            assert!(pending.try_recv().is_err(), "a pending component needs only one wake");
            component.upgrade().unwrap().process(&mut actor, aggregate);
            assert!(changes.changed_async().now_or_never().is_some());
        };
        advance(&mut aggregate);
        assert_eq!(clients.report().publisher_count(Health::Degraded), MAX_BATCH);
        advance(&mut aggregate);
        assert_eq!(clients.report().publisher_count(Health::Degraded), publishers.len());
        assert!(pending.try_recv().is_err(), "idle components must not spin");

        publishers[0].degraded("busy");
        assert!(pending.try_recv().is_err(), "equal publications must not wake the worker");
        drop(publishers.pop());
        advance(&mut aggregate);
        assert_eq!(clients.report().publisher_count(Health::Degraded), publishers.len());
    }

    #[test]
    fn retired_publishers_operate_locally_even_while_a_pass_owns_the_component() {
        let (work, pending) = mpsc::channel();
        let (clients, mut actor) = ComponentShared::new(Arc::from("clients"), 1, work, Arc::default());
        let worker = Worker::new(ProcessAggregate::new(Weak::new()), Sink::noop());
        let handle = Component::new(ComponentOwner::new(Arc::clone(&clients), worker));
        let mut publisher = Publisher::register_test(&clients).unwrap();
        publisher.degraded("retiring");
        assert!(matches!(pending.try_recv(), Ok(Work::Component(_))));
        clients.process(&mut actor, &mut ProcessAggregate::new(Weak::new()));
        let admitted = clients.dispatch.registration.load_full().unwrap();
        drop(handle);
        let mut orphan = publisher.clone();
        assert_eq!(orphan.signal_test().health(), Health::Healthy);
        assert_eq!(publisher.signal_test().health(), Health::Degraded);
        orphan.degraded("local");
        assert_eq!(orphan.signal_test().health(), Health::Degraded);
        drop((orphan, publisher));
        assert!(
            pending.try_recv().is_err(),
            "orphaned registration, publication and cleanup must leave the worker idle"
        );
        drop(admitted);
        assert!(
            matches!(pending.try_recv(), Ok(Work::Remove(1, 2))),
            "retirement releases the old failure and removal veto together"
        );
    }

    #[test]
    fn publisher_removed_before_first_snapshot_does_not_notify() {
        let (work, pending) = mpsc::channel();
        let (clients, mut actor) = ComponentShared::new(Arc::from("clients"), 1, work, Arc::default());
        let mut aggregate = ProcessAggregate::new(Weak::new());
        let mut advance = || {
            assert!(matches!(pending.try_recv(), Ok(Work::Component(_))));
            clients.process(&mut actor, &mut aggregate);
        };
        let changes = clients.changes.subscribe();
        let mut retained = Vec::new();
        while retained.len() < 2 {
            drop(Publisher::register_test(&clients).unwrap());
            advance();
            assert!(changes.changed_async().now_or_never().is_none());
            assert_eq!(clients.report().publisher_count(Health::Healthy), retained.len());

            retained.push(Publisher::register_test(&clients).unwrap());
            advance();
            assert!(changes.changed_async().now_or_never().is_some());
            assert_eq!(clients.report().publisher_count(Health::Healthy), retained.len());
        }
    }

    #[test]
    fn retiring_a_component_discards_in_flight_slots_while_the_worker_stays_live() {
        use futures::executor::block_on;

        use crate::Aggregator;

        let root = Aggregator::new(Sink::noop());
        let mut component = root.component("retiring");
        let publisher = Publisher::register_test(&component.owner.shared).unwrap();
        block_on(component.changed());
        drop(component);

        // This independent publication follows registration removal on the same worker.
        let mut probe = root.component("probe");
        let _live = probe.publisher();
        block_on(probe.changed());
        // A publisher already admitted before retirement can still reach enqueue.
        publisher.dispatch_test().enqueue(publisher.slot_test());
        let retained = Arc::downgrade(publisher.slot_test());
        drop(publisher);
        assert!(retained.upgrade().is_none());
    }

    #[test]
    fn enqueue_racing_receiver_teardown_does_not_wake_the_worker() {
        let (updates, receiver) = mpsc::channel();
        drop(receiver);
        let (worker, pending) = mpsc::channel();
        let dispatch = ComponentDispatch {
            component: Weak::new(),
            updates,
            worker,
            registration: ArcSwapOption::empty(),
            scheduled: AtomicBool::new(false),
        };
        let slot = Arc::new(Slot {
            id: 1,
            pending: ArcSwapOption::empty(),
            queued: AtomicBool::new(false),
            removed: AtomicBool::new(false),
        });

        dispatch.enqueue(&slot);

        assert!(!dispatch.scheduled.load(Ordering::Acquire));
        assert!(pending.try_recv().is_err(), "there is no component left to process");
    }
}
