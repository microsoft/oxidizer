// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use std::any::type_name;
use std::fmt::{self, Debug, Formatter};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use arc_swap::ArcSwapOption;

use crate::aggregator::next_id;
use crate::component::{ComponentDispatch, ComponentOwner, Slot};
use crate::{Attribute, Health, Signal};

/// One independently owned writer of a [`Component`](crate::Component)'s health.
///
/// A publisher stores its current [`Signal`] locally and forwards it to the component only when
/// it changes. Dropping a publisher queues removal of its contribution without waiting for
/// aggregation. If that drop releases the final process owner, it waits for the worker thread to
/// stop. A publisher keeps its component registered until the publisher and all component handles
/// are dropped.
///
/// A clone represents a new publisher, not another handle to the original signal. It starts
/// `Healthy` with no attributes, even if the original is `Degraded`. If only the healthy clone
/// remains after the original drops, the component can become `Healthy`.
///
/// For one publisher per worker thread, pass a [`Component`](crate::Component) to each worker and create its
/// publisher there. The component implements [`thread_aware::ThreadAware`]; the publisher does not.
///
/// # Examples
///
/// To start with a signal that is not `Healthy`, use [`Component::publisher_with`](crate::Component::publisher_with). It admits the
/// signal and its readiness reservation together. Aggregation still runs in the background.
///
/// ```
/// use health::{Aggregator, Health};
/// use observed::Sink;
///
/// # futures::executor::block_on(async {
/// let aggregator = Aggregator::new(Sink::noop());
/// let mut startup = aggregator.component("startup");
///
/// let mut publisher = startup.publisher_with(Health::Unhealthy, [("phase", "starting")]);
/// loop {
///     if startup.report().await.publisher_count(Health::Unhealthy) == 1 {
///         break;
///     }
///     startup.changed().await;
/// }
///
/// // Initialization succeeded. Keep this publisher to report later changes.
/// publisher.publish(Health::Healthy, [("phase", "running")]);
/// while startup.health() != Health::Healthy {
///     startup.changed().await;
/// }
/// # });
/// ```
pub struct Publisher {
    signal: Signal,
    slot: Arc<Slot>,
    dispatch: Arc<ComponentDispatch>,
    owner: Arc<ComponentOwner>,
}

impl Publisher {
    pub(crate) fn register_owned(owner: &Arc<ComponentOwner>, signal: Signal) -> Self {
        let component = &owner.shared;
        let registration = component.dispatch.registration.load();
        let registration = registration
            .as_ref()
            .expect("the publisher owner keeps its component registration alive");
        let id = next_id(&component.next_publisher);
        let slot = Arc::new(Slot {
            id,
            pending: ArcSwapOption::from_pointee(signal.clone()),
            queued: AtomicBool::new(false),
            removed: AtomicBool::new(false),
        });
        registration.admit(signal.health());
        component.dispatch.enqueue(&slot);
        Self {
            signal,
            slot,
            dispatch: Arc::clone(&component.dispatch),
            owner: Arc::clone(owner),
        }
    }

    /// Replaces the signal of this publisher.
    ///
    /// Aggregation runs in the background and can skip intermediate signals. Publishing a signal
    /// equal to the current one does nothing.
    pub fn publish(&mut self, state: Health, attributes: impl IntoIterator<Item = impl Into<Attribute>>) {
        self.replace(Signal::new(state, attributes.into_iter().map(Into::into).collect()));
    }

    /// Publishes `Degraded` with a single `reason` attribute.
    pub fn degraded(&mut self, reason: impl Into<Arc<str>>) {
        let reason: Arc<str> = reason.into();
        self.replace(Signal::new(Health::Degraded, Box::new([Attribute::from(("reason", reason))])));
    }

    fn replace(&mut self, signal: Signal) {
        if signal == self.signal {
            return;
        }
        let registration = self.dispatch.registration.load();
        let registration = registration
            .as_ref()
            .expect("the publisher owner keeps its component registration alive");
        registration.change_health(self.signal.health(), signal.health());
        self.slot.pending.store(Some(Arc::new(signal.clone())));
        self.dispatch.enqueue(&self.slot);
        self.signal = signal;
    }
}

impl Clone for Publisher {
    fn clone(&self) -> Self {
        Self::register_owned(&self.owner, Signal::healthy())
    }
}

impl Debug for Publisher {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        f.debug_struct(type_name::<Self>())
            .field("signal", &self.signal)
            .finish_non_exhaustive()
    }
}

impl Drop for Publisher {
    fn drop(&mut self) {
        let registration = self.dispatch.registration.load();
        let registration = registration
            .as_ref()
            .expect("the publisher owner keeps its component registration alive");
        registration.leave(self.signal.health());
        // Release: the worker that observes removal must not apply an older pending signal.
        self.slot.removed.store(true, Ordering::Release);
        self.dispatch.enqueue(&self.slot);
    }
}

#[cfg(test)]
mod tests {
    use std::cell::OnceCell;
    use std::pin::pin;
    use std::sync::Weak;
    use std::sync::mpsc::{self, Receiver, Sender};
    use std::task::{Context, Wake, Waker};
    use std::time::Duration;

    use observed::Sink;

    use super::*;
    use crate::Aggregator;
    use crate::aggregator::{ProcessAggregate, ProcessBlockers};
    use crate::component::{Component, ComponentShared};
    use crate::worker::{Work, Worker};

    fn test_owner(shared: &Arc<ComponentShared>) -> Arc<ComponentOwner> {
        ComponentOwner::new(Arc::clone(shared), Worker::new(ProcessAggregate::new(Weak::new()), Sink::noop()))
    }

    #[test]
    fn registration_initializes_and_enqueues_its_slot() {
        let process_blockers = Arc::new(ProcessBlockers::default());
        let (work, pending) = mpsc::channel();
        let (clients, _actor) = ComponentShared::new(Arc::from("clients"), 1, work, Arc::clone(&process_blockers));
        let owner = test_owner(&clients);
        let publisher = Publisher::register_owned(&owner, Signal::healthy());

        assert!(publisher.slot.queued.load(Ordering::Acquire));
        assert!(!publisher.slot.removed.load(Ordering::Acquire));
        process_blockers.update(|count| assert_eq!(*count, 0));
        assert!(matches!(pending.try_recv(), Ok(Work::Component(_))));
    }

    #[test]
    fn degraded_stores_its_reason_before_the_worker_turn() {
        let (work, _pending) = mpsc::channel();
        let (clients, _actor) = ComponentShared::new(Arc::from("clients"), 1, work, Arc::default());
        let owner = test_owner(&clients);
        let mut publisher = Publisher::register_owned(&owner, Signal::healthy());

        publisher.degraded("retrying");

        assert_eq!(publisher.signal.health(), Health::Degraded);
        assert_eq!(
            publisher
                .signal
                .attributes()
                .map(|attribute| (attribute.name(), attribute.value()))
                .collect::<Vec<_>>(),
            vec![("reason", "retrying")]
        );
    }

    #[test]
    #[cfg_attr(panic = "abort", ignore = "requires worker unwinding")]
    fn worker_exit_releases_slots_queued_before_and_after_failure() {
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
            Arc::downgrade(&publisher.slot)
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
}
