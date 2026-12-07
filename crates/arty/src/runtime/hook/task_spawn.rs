// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use std::marker::PhantomData;
use std::rc::Rc;
use std::task::Poll;

use seismograph_runtime::TaskIdentity;
use smallvec::SmallVec;
use thread_aware::{Thread, ThreadAware};

use super::hook_fn::ErasedHookFn;

/// Observes each top-level poll of an async task.
///
/// Add an observer with [`TaskSpawn::observe`] or [`TaskSpawn::observe_with`]. Its
/// methods run on the worker of the task, also for the poll that completes or
/// panics. Arty does not observe blocking functions or nested future polls inside
/// one task poll. Implementations must not panic. Arty does not catch these panics.
pub trait TaskObserver: 'static {
    /// Runs immediately before Arty polls the task.
    fn poll_start(&mut self);

    /// Runs immediately after Arty polls the task.
    ///
    /// `outcome` is `Poll::Ready(())` if the task completed or panicked, and
    /// `Poll::Pending` otherwise.
    fn poll_end(&mut self, outcome: Poll<()>);
}

/// Reports that Arty is submitting an async task.
///
/// The callback runs on the submitting thread, before Arty sends the task to a
/// worker or to the thread pool. So it can capture the state of that thread, for
/// example the current context of a logging library. The event covers all async
/// task submissions through [`Scheduler`](crate::task::Scheduler) and
/// [`RuntimeScheduler`](crate::task::RuntimeScheduler). Its debug output shows the
/// task identity and the source location of the submission.
///
/// To follow the task to the worker that runs it, add an observer with
/// [`observe`](Self::observe) or [`observe_with`](Self::observe_with).
/// [`ThreadAware::relocate`] then receives the submitting worker as the source, or
/// `None` for a submission from outside the runtime workers.
///
/// Arty does not create the event for a task that it rejects before the hooks run.
/// A hook can start shutdown, so Arty can still reject the task after the event.
/// If a callback returns an error, the later hooks do not run, and the runtime stops
/// with that error. Arty then rejects the task, and its
/// [`JoinHandle`](crate::task::JoinHandle) reports shutdown.
#[derive(derive_more::Debug)]
pub struct TaskSpawn {
    pub(super) origin: Option<Thread>,
    #[expect(dead_code, reason = "the immutable task identity is currently exposed only through Debug output")]
    pub(super) identity: TaskIdentity,
    #[debug(ignore)]
    pub(super) observers: Option<TaskObservers>,
    #[debug(ignore)]
    _not_send_sync: PhantomData<*const ()>,
}

impl TaskSpawn {
    pub(crate) fn new(origin: Option<Thread>, identity: TaskIdentity) -> Self {
        Self {
            origin,
            identity,
            observers: None,
            _not_send_sync: PhantomData,
        }
    }

    pub(crate) fn into_observers(self) -> Option<TaskObservers> {
        self.observers
    }

    /// Adds a poll observer that Arty relocates to the worker that runs the task.
    ///
    /// Arty relocates `observer` before it registers the task there. If the observer
    /// cannot move between threads, use [`observe_with`](Self::observe_with).
    pub fn observe<O>(&mut self, observer: O)
    where
        O: TaskObserver + ThreadAware,
    {
        self.observe_with(observer, std::convert::identity);
    }

    /// Adds a poll observer that Arty creates on the worker that runs the task.
    ///
    /// Arty relocates `data` to that worker and calls `create` there, so the
    /// observer does not need to be `Send`. The first observer is the outermost one.
    /// The first two observers of a task use inline collection storage.
    pub fn observe_with<D, O>(&mut self, data: D, create: fn(D) -> O)
    where
        D: ThreadAware + 'static,
        O: TaskObserver,
    {
        let observer = Box::new(ObserverSlot::Pending { data, create }) as Box<dyn TaskObserverSlot>;
        self.observers = Some(match self.observers.take() {
            Some(observers) => observers.push(observer),
            None => TaskObservers::new(self.origin.clone(), observer),
        });
    }
}

/// Type-erased storage that crosses threads only before observer activation.
///
/// Arty relocates the pending data, activates the observer on the target
/// worker, and calls the poll methods only after activation.
trait TaskObserverSlot: ThreadAware {
    /// Creates the target-local observer from the relocated data.
    fn activate(&mut self);

    /// Forwards the start callback to the active observer.
    fn poll_start(&mut self);

    /// Forwards the end callback to the active observer.
    fn poll_end(&mut self, outcome: Poll<()>);
}

enum ObserverSlot<D, O> {
    Pending { data: D, create: fn(D) -> O },
    Activating,
    Active(O),
}

#[expect(
    clippy::non_send_fields_in_send_ty,
    reason = "O is created only after the private slot reaches its target worker and is then held behind a non-Send wrapper"
)]
// SAFETY: An ObserverSlot crosses threads only in the Pending state, which
// contains D and a function pointer. D is Send through ThreadAware. activate()
// creates O on the target worker, after which the private slot is held only by
// non-Send PollObservers or by the target executor's task observer.
unsafe impl<D, O> Send for ObserverSlot<D, O> where D: ThreadAware {}

impl<D, O> ThreadAware for ObserverSlot<D, O>
where
    D: ThreadAware,
{
    fn relocate(&mut self, source: Option<&Thread>, destination: &Thread) {
        let Self::Pending { data, .. } = self else {
            unreachable!("observer data relocates before target activation");
        };
        data.relocate(source, destination);
    }
}

impl<D, O> TaskObserverSlot for ObserverSlot<D, O>
where
    D: ThreadAware + 'static,
    O: TaskObserver,
{
    fn activate(&mut self) {
        let Self::Pending { data, create } = std::mem::replace(self, Self::Activating) else {
            unreachable!("an observer slot activates exactly once");
        };
        *self = Self::Active(create(data));
    }

    fn poll_start(&mut self) {
        let Self::Active(observer) = self else {
            unreachable!("task polling starts after observer activation");
        };
        observer.poll_start();
    }

    fn poll_end(&mut self, outcome: Poll<()>) {
        let Self::Active(observer) = self else {
            unreachable!("task polling ends after observer activation");
        };
        observer.poll_end(outcome);
    }
}

#[derive(derive_more::Debug)]
pub(crate) struct TaskObservers {
    source: Option<Thread>,
    #[debug(ignore)]
    observers: SmallVec<[Box<dyn TaskObserverSlot>; 2]>,
}

impl TaskObservers {
    fn new(source: Option<Thread>, observer: Box<dyn TaskObserverSlot>) -> Self {
        let mut observers = SmallVec::new();
        observers.push(observer);
        Self { source, observers }
    }

    fn push(mut self, observer: Box<dyn TaskObserverSlot>) -> Self {
        self.observers.push(observer);
        self
    }

    pub(crate) fn relocate_to(mut self, destination: &Thread) -> PollObservers {
        for observer in &mut self.observers {
            observer.relocate(self.source.as_ref(), destination);
            observer.activate();
        }
        PollObservers {
            observers: self.observers,
            _not_send: PhantomData,
        }
    }
}

#[derive(derive_more::Debug)]
pub(crate) struct PollObservers {
    #[debug(ignore)]
    observers: SmallVec<[Box<dyn TaskObserverSlot>; 2]>,
    _not_send: PhantomData<Rc<()>>,
}

#[derive(derive_more::Debug)]
pub(crate) struct SingleObserver {
    #[debug(ignore)]
    observer: Box<dyn TaskObserverSlot>,
    _not_send: PhantomData<Rc<()>>,
}

impl PollObservers {
    pub(crate) fn into_single(mut self) -> Result<SingleObserver, Self> {
        if self.observers.len() == 1 {
            return Ok(SingleObserver {
                observer: self.observers.pop().expect("observer count was exactly one"),
                _not_send: PhantomData,
            });
        }
        Err(self)
    }

    pub(crate) fn poll_start(&mut self) {
        for observer in &mut self.observers {
            observer.poll_start();
        }
    }

    pub(crate) fn poll_end(&mut self, outcome: Poll<()>) {
        for observer in self.observers.iter_mut().rev() {
            observer.poll_end(outcome);
        }
    }
}

impl arty_executor::TaskObserver for SingleObserver {
    fn poll_start(&mut self) {
        self.observer.poll_start();
    }

    fn poll_end(&mut self, outcome: Poll<()>) {
        self.observer.poll_end(outcome);
    }
}

impl arty_executor::TaskObserver for PollObservers {
    fn poll_start(&mut self) {
        Self::poll_start(self);
    }

    fn poll_end(&mut self, outcome: Poll<()>) {
        Self::poll_end(self, outcome);
    }
}

impl super::Hook for TaskSpawn {
    type Event<'a> = Self;
}

impl From<ErasedHookFn<TaskSpawn>> for super::HookRegistration {
    fn from(hook: ErasedHookFn<TaskSpawn>) -> Self {
        Self::TaskSpawn(hook)
    }
}

impl super::private::Sealed for TaskSpawn {}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, reason = "test code")]

    #[cfg(not(miri))]
    use std::alloc::System;
    use std::hint::black_box;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex};

    #[cfg(not(miri))]
    use alloc_tracker::{Allocator, Session};
    use static_assertions::{assert_impl_all, assert_not_impl_any};
    use thread_aware::ThreadBuilder;

    use super::*;

    assert_impl_all!(TaskObservers: Send);
    assert_not_impl_any!(PollObservers: Send);
    assert_not_impl_any!(SingleObserver: Send);

    #[cfg(not(miri))]
    #[global_allocator]
    static ALLOCATOR: Allocator<System> = Allocator::system();

    #[cfg(not(miri))]
    const MEASURED_OPERATIONS: usize = 1_000;

    struct OneBytePoll(u8);

    impl ThreadAware for OneBytePoll {
        fn relocate(&mut self, _source: Option<&Thread>, _destination: &Thread) {}
    }

    impl TaskObserver for OneBytePoll {
        fn poll_start(&mut self) {
            black_box(self.0);
        }

        fn poll_end(&mut self, _outcome: Poll<()>) {}
    }

    struct LocalPollData(Arc<AtomicUsize>);

    impl ThreadAware for LocalPollData {
        fn relocate(&mut self, _source: Option<&Thread>, _destination: &Thread) {}
    }

    struct LocalPoll {
        calls: Arc<AtomicUsize>,
        created_on: std::thread::ThreadId,
        _not_send: Rc<()>,
    }

    assert_not_impl_any!(LocalPoll: Send);

    impl LocalPoll {
        fn create(data: LocalPollData) -> Self {
            Self {
                calls: data.0,
                created_on: std::thread::current().id(),
                _not_send: Rc::new(()),
            }
        }
    }

    impl TaskObserver for LocalPoll {
        fn poll_start(&mut self) {
            assert_eq!(self.created_on, std::thread::current().id());
            self.calls.fetch_add(1, Ordering::Relaxed);
        }

        fn poll_end(&mut self, _outcome: Poll<()>) {}
    }

    #[derive(Debug, Eq, PartialEq)]
    enum RelocationSource {
        NotRelocated,
        External,
        Worker(std::thread::ThreadId),
    }

    struct RelocationProbe(Arc<Mutex<RelocationSource>>);

    impl ThreadAware for RelocationProbe {
        fn relocate(&mut self, source: Option<&Thread>, _destination: &Thread) {
            *self.0.lock().unwrap() = source.map_or(RelocationSource::External, |thread| RelocationSource::Worker(thread.id()));
        }
    }

    impl TaskObserver for RelocationProbe {
        fn poll_start(&mut self) {}

        fn poll_end(&mut self, _outcome: Poll<()>) {}
    }

    #[test]
    #[cfg(not(miri))]
    fn one_observer_uses_one_allocation() {
        assert_eq!(observer_allocations(1), MEASURED_OPERATIONS as u64);
    }

    #[test]
    #[cfg(not(miri))]
    fn two_observers_use_two_allocations() {
        assert_eq!(observer_allocations(2), (MEASURED_OPERATIONS * 2) as u64);
    }

    #[test]
    #[cfg(not(miri))]
    fn third_observer_allocates_collection_buffer() {
        assert_eq!(observer_allocations(3), (MEASURED_OPERATIONS * 4) as u64);
    }

    #[test]
    fn into_single_returns_only_observer() {
        let worker = ThreadBuilder::default().build(std::thread::current().id());
        let mut event = TaskSpawn::new(None, TaskIdentity::from_location(std::panic::Location::caller()));
        event.observe(OneBytePoll(1));

        let _observer = event.into_observers().unwrap().relocate_to(&worker).into_single().unwrap();
    }

    #[test]
    fn into_single_returns_original_collection_for_multiple_observers() {
        let worker = ThreadBuilder::default().build(std::thread::current().id());
        let mut event = TaskSpawn::new(None, TaskIdentity::from_location(std::panic::Location::caller()));
        event.observe(OneBytePoll(1));
        event.observe(OneBytePoll(2));
        let observers = event.into_observers().unwrap().relocate_to(&worker);

        let Err(observers) = observers.into_single() else {
            panic!("multiple observers cannot become one observer");
        };
        assert_eq!(observers.observers.len(), 2);
    }

    #[test]
    fn relocation_uses_the_captured_source_worker() {
        let source = ThreadBuilder::default().build(std::thread::current().id());
        let destination = ThreadBuilder::default().build(std::thread::current().id());
        let observed = Arc::new(Mutex::new(RelocationSource::NotRelocated));
        let mut event = TaskSpawn::new(Some(source.clone()), TaskIdentity::from_location(std::panic::Location::caller()));
        event.observe(RelocationProbe(Arc::clone(&observed)));

        let _observer = event.into_observers().unwrap().relocate_to(&destination).into_single().unwrap();

        assert_eq!(*observed.lock().unwrap(), RelocationSource::Worker(source.id()));
    }

    #[test]
    fn observe_with_creates_a_non_send_observer_on_the_target() {
        let target = ThreadBuilder::default().build(std::thread::current().id());
        let calls = Arc::new(AtomicUsize::new(0));
        let mut event = TaskSpawn::new(None, TaskIdentity::from_location(std::panic::Location::caller()));
        event.observe_with(LocalPollData(Arc::clone(&calls)), LocalPoll::create);

        let mut observer = event.into_observers().unwrap().relocate_to(&target).into_single().unwrap();
        arty_executor::TaskObserver::poll_start(&mut observer);

        assert_eq!(calls.load(Ordering::Relaxed), 1);
    }

    #[test]
    fn observer_slots_reject_invalid_lifecycle_order() {
        let target = ThreadBuilder::default().build(std::thread::current().id());

        assert_panics(|| {
            let mut slot = ObserverSlot::<(), OneBytePoll>::Activating;
            slot.relocate(None, &target);
        });
        assert_panics(|| {
            let mut slot = ObserverSlot::<(), OneBytePoll>::Activating;
            slot.activate();
        });
        assert_panics(|| {
            let mut slot = ObserverSlot::Pending {
                data: (),
                create: |()| OneBytePoll(1),
            };
            slot.poll_start();
        });
        assert_panics(|| {
            let mut slot = ObserverSlot::Pending {
                data: (),
                create: |()| OneBytePoll(1),
            };
            slot.poll_end(Poll::Pending);
        });
    }

    fn assert_panics(action: impl FnOnce()) {
        assert!(std::panic::catch_unwind(std::panic::AssertUnwindSafe(action)).is_err());
    }

    #[cfg(not(miri))]
    fn observer_allocations(observer_count: usize) -> u64 {
        let worker = ThreadBuilder::default().build(std::thread::current().id());
        let session = Session::new().no_stdout().no_file();
        let operation = session.operation("observers");
        {
            let _span = operation.measure_thread().iterations(MEASURED_OPERATIONS as u64);
            for value in 0..MEASURED_OPERATIONS {
                let mut event = TaskSpawn::new(Some(worker.clone()), TaskIdentity::from_location(std::panic::Location::caller()));
                for observer in 0..observer_count {
                    event.observe(OneBytePoll(u8::try_from((value + observer) % 256).unwrap()));
                }
                black_box(event.into_observers().unwrap().relocate_to(&worker));
            }
        }

        session
            .to_report()
            .operations()
            .find_map(|(name, operation)| (name == "observers").then(|| operation.total_allocations_count()))
            .unwrap()
    }
}
