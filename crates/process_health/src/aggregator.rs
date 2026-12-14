// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use std::any::type_name;
use std::fmt::{self, Debug, Formatter};
use std::sync::atomic::{AtomicU8, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError, Weak};
use std::vec;

use foldhash::HashMap;
use observed::Sink;
use performables::sync::channel::{WatchSender, watch};
use thread_aware::{Thread, ThreadAware};

use crate::component::{ComponentOwner, ComponentShared};
use crate::worker::{Work, Worker};
use crate::{Component, Health, Monitor, Report};

/// The process-level health root.
///
/// The process reports the worst state among its registered components, or `Unhealthy` if it has none.
/// Clones share registration authority. Use [`Monitor`] for process observation.
///
/// # Examples
///
/// ```
/// use health::{Aggregator, Health};
/// use observed::Sink;
///
/// # futures::executor::block_on(async {
/// let aggregator = Aggregator::new(Sink::noop());
/// let mut monitor = aggregator.monitor();
/// assert_eq!(monitor.health(), Health::Unhealthy);
///
/// let database = aggregator.component("database");
/// let cache = aggregator.component("cache");
/// let _database_publisher = database.publisher();
/// let mut cache_publisher = cache.publisher();
/// while monitor.health() != Health::Healthy {
///     monitor.changed().await;
/// }
///
/// cache_publisher.degraded("evicting");
/// while monitor.health() != Health::Degraded {
///     monitor.changed().await;
/// }
///
/// let reports = monitor.reports().await;
/// assert_eq!(reports.count(), 2);
/// # });
/// ```
pub struct Aggregator {
    shared: Arc<AggregatorShared>,
}

impl Aggregator {
    /// Starts in `Unhealthy` state with no registered components and emits diagnostics to `sink`.
    #[must_use]
    pub fn new(sink: Sink) -> Self {
        let shared = AggregatorShared::new(sink);
        Self { shared }
    }

    /// Returns the component registered under `name`, registering it on first use.
    ///
    /// # Panics
    ///
    /// Panics if `name` is empty.
    #[must_use]
    pub fn component(&self, name: impl AsRef<str>) -> Component {
        let name = name.as_ref();
        assert!(!name.is_empty(), "component name must not be empty");
        self.shared.component(name)
    }

    /// Subscribes to process health without granting access to register components.
    #[must_use]
    pub fn monitor(&self) -> Monitor {
        Monitor::new(Arc::clone(&self.shared), self.shared.worker.subscribe(&self.shared.state.changes))
    }
}

impl Clone for Aggregator {
    fn clone(&self) -> Self {
        Self {
            shared: Arc::clone(&self.shared),
        }
    }
}

impl Debug for Aggregator {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        f.debug_struct(type_name::<Self>())
            .field("state", &self.shared.health())
            .finish_non_exhaustive()
    }
}

// Relocation keeps the handle to the same process root; the shared owner is thread-safe.
impl ThreadAware for Aggregator {
    fn relocate(&mut self, _source: Option<&Thread>, _destination: &Thread) {}
}

#[expect(clippy::cast_possible_truncation, reason = "health indices are below Health::COUNT")]
const fn health_bits(state: Health) -> u8 {
    state.index() as u8
}

pub(crate) struct AggregatorShared {
    next_component: AtomicU64,
    registry: Mutex<HashMap<Arc<str>, RegistryEntry>>,
    worker: Arc<Worker>,
    state: Arc<ProcessState>,
}

/// Worker turns can retain this state without retaining their own join handle.
pub(crate) struct ProcessState {
    blockers: Arc<ProcessBlockers>,
    health: AtomicU8,
    changes: WatchSender<()>,
}

pub(crate) fn next_id(counter: &AtomicU64) -> u64 {
    // Relaxed: IDs ensure uniqueness only. Reusing an ID could remove a different registration.
    counter
        .try_update(Ordering::Relaxed, Ordering::Relaxed, |id| id.checked_add(1))
        .expect("health registration IDs exhausted")
}

#[derive(Default)]
pub(crate) struct ProcessBlockers(Mutex<usize>);

impl ProcessBlockers {
    pub(crate) fn update(&self, update: impl FnOnce(&mut usize)) {
        update(&mut self.0.lock().unwrap_or_else(PoisonError::into_inner));
    }

    fn publish_if_unblocked(&self, publish: impl FnOnce()) -> bool {
        let blockers = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        if *blockers != 0 {
            return false;
        }
        publish();
        true
    }
}

struct RegistryEntry {
    // Reuse requires a live public handle; collecting reports must not prolong registration.
    owner: Weak<ComponentOwner>,
    shared: Weak<ComponentShared>,
}

/// Owned only by the worker. A component ID is never reused, even if its name is registered again.
pub(crate) struct ProcessAggregate {
    root: Weak<ProcessState>,
    components: HashMap<u64, Health>,
    counts: [usize; Health::COUNT],
}

impl AggregatorShared {
    fn new(sink: Sink) -> Arc<Self> {
        let (changes, _) = watch(());
        let state = Arc::new(ProcessState {
            blockers: Arc::default(),
            // #[gamma::skip(expr.increment, tag = "equivalent", reason = "Both 2 and 3 decode to Unhealthy; the raw byte is private and subsequent writes replace it.")]
            health: AtomicU8::new(health_bits(Health::Unhealthy)),
            changes,
        });
        Arc::new(Self {
            next_component: AtomicU64::default(),
            registry: Mutex::new(HashMap::default()),
            worker: Worker::new(ProcessAggregate::new(Arc::downgrade(&state)), sink),
            state,
        })
    }

    pub(crate) fn health(&self) -> Health {
        if self.worker.is_running() {
            // Acquire: observe the snapshot published by the worker.
            Health::from_index(self.state.health.load(Ordering::Acquire))
        } else {
            Health::Unhealthy
        }
    }

    fn component(&self, name: &str) -> Component {
        let mut registry = self.registry.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(shared) = registry.get(name).and_then(|entry| entry.owner.upgrade()) {
            return Component::new(shared);
        }

        registry.retain(|_, component| component.owner.strong_count() > 0);
        let id = next_id(&self.next_component);
        let name: Arc<str> = Arc::from(name);
        let (shared, actor) = ComponentShared::new(Arc::clone(&name), id, self.worker.sender.clone(), Arc::clone(&self.state.blockers));
        let owner = ComponentOwner::new(Arc::clone(&shared), Arc::clone(&self.worker));
        registry.insert(
            name,
            RegistryEntry {
                owner: Arc::downgrade(&owner),
                shared: Arc::downgrade(&shared),
            },
        );
        // Queue registration before another caller can obtain this component and publish to it.
        // A disconnected worker cannot accept registrations and already fails closed.
        let _ = self.worker.sender.send(Work::Register(id, actor));
        Component::new(owner)
    }

    pub(crate) fn reports(&self) -> vec::IntoIter<Report> {
        let components: Vec<_> = self
            .registry
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .values()
            .filter_map(|entry| entry.shared.upgrade())
            .collect();
        components
            .iter()
            .filter(|component| component.is_registered())
            .map(|component| component.report())
            .collect::<Vec<_>>()
            .into_iter()
    }

    pub(crate) fn worker(&self) -> &Worker {
        &self.worker
    }
}

impl ProcessAggregate {
    pub(crate) fn new(root: Weak<ProcessState>) -> Self {
        Self {
            root,
            components: HashMap::default(),
            counts: [0; Health::COUNT],
        }
    }

    pub(crate) fn set(&mut self, id: u64, state: Health) {
        let changed = self.set_deferred(id, state);
        self.notify(changed);
    }

    pub(crate) fn set_deferred(&mut self, id: u64, state: Health) -> bool {
        if let Some(previous) = self.components.insert(id, state) {
            self.counts[previous.index()] -= 1;
        }

        self.counts[state.index()] += 1;
        self.refresh_deferred(true)
    }

    pub(crate) fn remove(&mut self, id: u64, blockers: usize) {
        let previous = self
            .components
            .remove(&id)
            .expect("registration precedes the last handle's removal");
        self.counts[previous.index()] -= 1;
        if let Some(root) = self.root.upgrade() {
            // The worker reevaluates readiness below, so releasing these vetoes needs no wake.
            root.blockers.update(|process_blockers| {
                debug_assert!(
                    *process_blockers >= blockers,
                    "retirement cannot release another registration's reservations"
                );
                *process_blockers -= blockers;
            });
        }
        let changed = self.refresh_deferred(true);
        self.notify(changed);
    }

    /// Even a turn that only removes an unseen publisher can release a deferred recovery.
    pub(crate) fn refresh(&self, report_changed: bool) {
        let changed = self.refresh_deferred(report_changed);
        self.notify(changed);
    }

    pub(crate) fn refresh_deferred(&self, report_changed: bool) -> bool {
        if let Some(root) = self.root.upgrade() {
            let state = Health::worst(&self.counts);
            let mut changed = report_changed;
            let mut publish = || {
                let bits = health_bits(state);
                // Release: publish the state before waking readers.
                changed |= root.health.swap(bits, Ordering::Release) != bits;
            };
            if state == Health::Healthy {
                _ = root.blockers.publish_if_unblocked(publish);
            } else {
                publish();
            }
            changed
        } else {
            false
        }
    }

    pub(crate) fn notify(&self, changed: bool) {
        if changed && let Some(root) = self.root.upgrade() {
            root.changes.send_replace(());
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc;

    use futures::FutureExt;
    use futures::executor::block_on;
    use observed_testing::{TEST_ID, test_emitter};
    use testing_aids::execute_or_terminate_process;

    use super::*;

    #[test]
    fn in_flight_aggregation_does_not_keep_the_worker_alive() {
        let root = Aggregator::new(Sink::noop());
        let aggregate = ProcessAggregate::new(Arc::downgrade(&root.shared.state));
        let in_flight = aggregate.root.upgrade().unwrap();
        let worker = Arc::downgrade(&root.shared.worker);

        drop(root);

        assert!(worker.upgrade().is_none());
        drop(in_flight);
    }

    #[test]
    fn worker_shutdown_finishes_the_last_registered_components_report() {
        execute_or_terminate_process(|| {
            let root = Aggregator::new(Sink::noop());
            let mut idle = root.component("idle");
            let component = root.component("live");
            let _publisher = component.publisher();
            root.shared.worker.sender.send(Work::Stop).unwrap();
            // No publisher changes the idle component. Its cursor witnesses the worker's exit.
            block_on(idle.changed());
            assert_eq!(block_on(component.report()).publisher_count(Health::Healthy), 1);
        });
    }

    #[test]
    fn overlapping_component_failures_do_not_publish_a_ready_snapshot_between_turns() {
        let root = Aggregator::new(Sink::noop());
        let mut monitor = root.monitor();
        let (work, pending) = mpsc::channel();
        let component = |id, name| {
            let (shared, actor) = ComponentShared::new(Arc::from(name), id, work.clone(), Arc::clone(&root.shared.state.blockers));
            (Component::new(ComponentOwner::new(shared, Arc::clone(&root.shared.worker))), actor)
        };
        let (first, mut first_actor) = component(1, "first");
        let (second, mut second_actor) = component(2, "second");
        let mut aggregate = ProcessAggregate::new(Arc::downgrade(&root.shared.state));
        let mut advance = |actor: &mut _| {
            let Work::Component(next) = pending.try_recv().unwrap() else {
                panic!("expected a component turn");
            };
            next.upgrade().unwrap().process(actor, &mut aggregate);
        };

        let mut first_writer = first.publisher();
        first_writer.publish(Health::Unhealthy, [("revision", "1")]);
        let _second_healthy = second.publisher();
        advance(&mut first_actor);
        advance(&mut second_actor);
        assert_eq!(monitor.health(), Health::Unhealthy);

        first_writer.publish(Health::Unhealthy, [("revision", "3")]);
        let mut second_writer = second.publisher();
        second_writer.publish(Health::Unhealthy, [("revision", "4")]);
        first_writer.publish(Health::Healthy, [("revision", "5")]);
        advance(&mut first_actor);
        assert_eq!(first.health(), Health::Healthy);
        assert_eq!(monitor.health(), Health::Unhealthy);
        // This writer was never in a snapshot. Its removal must release the root even
        // though the second component has no report change to publish.
        drop(second_writer);
        advance(&mut second_actor);
        assert_eq!(monitor.changed().now_or_never(), Some(()));
        assert_eq!(monitor.health(), Health::Healthy);
        drop(second.publisher());
        advance(&mut second_actor);
        assert!(
            monitor.changed().now_or_never().is_none(),
            "an unchanged report must not wake readers"
        );
    }

    #[test]
    fn process_transitions_publish_the_worst_remaining_state() {
        let root = Aggregator::new(Sink::noop());
        let mut monitor = root.monitor();
        let mut model = ProcessAggregate::new(Arc::downgrade(&root.shared.state));
        for (id, state, expected) in [
            (1, Some(Health::Healthy), Health::Healthy),
            // Registering and removing another healthy component changes the reports even
            // though it leaves the published state unchanged.
            (3, Some(Health::Healthy), Health::Healthy),
            (3, None, Health::Healthy),
            (2, Some(Health::Degraded), Health::Degraded),
            (1, Some(Health::Unhealthy), Health::Unhealthy),
            (1, None, Health::Degraded),
            (2, Some(Health::Healthy), Health::Healthy),
            (2, None, Health::Unhealthy),
        ] {
            if let Some(state) = state {
                model.set(id, state);
            } else {
                model.remove(id, 0);
            }
            assert_eq!(monitor.changed().now_or_never(), Some(()));
            assert_eq!(monitor.health(), expected);
        }
    }

    #[test]
    fn report_only_refresh_notifies_process_observers() {
        let root = Aggregator::new(Sink::noop());
        let mut monitor = root.monitor();
        let mut model = ProcessAggregate::new(Arc::downgrade(&root.shared.state));
        model.set(1, Health::Healthy);
        assert_eq!(monitor.changed().now_or_never(), Some(()));

        model.refresh(true);

        assert_eq!(monitor.changed().now_or_never(), Some(()));
    }

    #[test]
    fn refresh_without_a_process_root_reports_no_change() {
        let model = ProcessAggregate::new(Weak::new());

        assert!(!model.refresh_deferred(false));
    }

    #[test]
    fn a_degraded_component_cannot_replace_another_components_empty_registration() {
        execute_or_terminate_process(|| {
            let root = Aggregator::new(Sink::noop());
            let monitor = root.monitor();
            let empty = root.component("required");
            let mut reporting = root.component("optional");
            let mut publisher = reporting.publisher();
            block_on(reporting.changed());

            // The component notification acknowledges its own turn, independently of the root state.
            publisher.degraded("retrying");
            block_on(reporting.changed());
            assert_eq!(reporting.health(), Health::Degraded);
            assert_eq!(monitor.health(), Health::Unhealthy);

            drop(empty);
            publisher.degraded("retrying again");
            block_on(reporting.changed());
            assert_eq!(monitor.health(), Health::Degraded);
        });
    }

    #[test]
    fn reports_skip_retired_components_whose_snapshots_are_still_referenced() {
        let root = Aggregator::new(Sink::noop());
        let component = root.component("retired");
        let shared = root
            .shared
            .registry
            .lock()
            .unwrap()
            .values()
            .next()
            .unwrap()
            .shared
            .upgrade()
            .unwrap();

        drop(component);

        assert!(!shared.is_registered());
        assert_eq!(root.shared.reports().len(), 0);
    }

    #[test]
    fn last_registration_id_can_be_allocated_once_without_wrapping() {
        let ids = AtomicU64::new(u64::MAX - 1);
        assert_eq!(next_id(&ids), u64::MAX - 1);
        if cfg!(panic = "unwind") {
            std::panic::catch_unwind(|| next_id(&ids)).unwrap_err();
        }
    }

    #[test]
    fn registration_reclaims_retired_names() {
        let root = Aggregator::new(Sink::noop());
        drop(root.component("retired"));
        let _live = root.component("live");
        assert!(!root.shared.registry.lock().unwrap().contains_key("retired"));
    }

    #[test]
    fn healthy_process_publication_holds_the_reservation_gate() {
        let blockers = ProcessBlockers::default();

        assert!(blockers.publish_if_unblocked(|| {
            assert!(matches!(blockers.0.try_lock(), Err(std::sync::TryLockError::WouldBlock)));
        }));
        blockers.update(|count| *count = 1);
        assert!(!blockers.publish_if_unblocked(|| panic!("blocked recovery must not publish")));
    }

    #[test]
    fn component_registration_uses_the_same_first_id_in_the_registry_and_worker() {
        let (sink, processor) = test_emitter(TEST_ID);
        {
            let root = Aggregator::new(sink);
            let component = root.component("database");
            let shared = root
                .shared
                .registry
                .lock()
                .unwrap()
                .values()
                .next()
                .unwrap()
                .shared
                .upgrade()
                .unwrap();
            let registration = shared.dispatch.registration.load_full().unwrap();

            assert_eq!(shared.id, 0);
            root.shared.worker.sender.send(Work::Component(Arc::downgrade(&shared))).unwrap();
            root.shared.worker.sender.send(Work::Stop).unwrap();
            // Keep the registration live until owner teardown joins the worker.
            drop(component);
            shared.dispatch.registration.store(Some(registration));
            drop(root);
        }

        assert!(processor.events().is_empty());
    }
}
