// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Contracts of the counting semaphore: the first-in, first-out queue,
//! cancellation, and ownership of `Semaphore<Async>`, and the blocking waits of
//! the default `Semaphore<Sync>`.

use std::any::Any;
use std::panic::{AssertUnwindSafe, RefUnwindSafe, UnwindSafe, catch_unwind};
use std::pin::Pin;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc as StdArc, Barrier};
use std::task::{Context, Poll, RawWaker, RawWakerVTable, Wake, Waker};
use std::time::Instant;
use std::{ptr, thread};

use performables::arc::Arc;
use performables::sync::semaphore::{OwnedSemaphorePermit, Semaphore, SemaphoreAcquire, SemaphoreAcquireOwned, SemaphorePermit};
use performables::sync::{Async, Mode};
use static_assertions::assert_impl_all;
use support::{DEADLINE, Task, join};
use testing_aids::is_mutation_testing;
use waker_support::clone_hook_waker;

assert_impl_all!(Semaphore: Send, Sync, UnwindSafe, RefUnwindSafe);
assert_impl_all!(Semaphore<Async>: Send, Sync, UnwindSafe, RefUnwindSafe);
assert_impl_all!(SemaphorePermit<'static>: Send, Sync, UnwindSafe, RefUnwindSafe);
assert_impl_all!(SemaphorePermit<'static, Async>: Send, Sync, UnwindSafe, RefUnwindSafe);
assert_impl_all!(OwnedSemaphorePermit: Send, Sync, UnwindSafe, RefUnwindSafe);
assert_impl_all!(OwnedSemaphorePermit<Async>: Send, Sync, UnwindSafe, RefUnwindSafe);
assert_impl_all!(SemaphoreAcquire<'static>: Send, Sync, UnwindSafe, RefUnwindSafe);
assert_impl_all!(SemaphoreAcquireOwned: Send, Sync, UnwindSafe, RefUnwindSafe);

// Construction is const, so a semaphore can be a static. A static of the
// default mode also needs no mode annotation.
static LIMIT: Semaphore = Semaphore::new(2);

/// Polls a new acquisition once and expects it to join the queue.
fn queued<'a>(semaphore: &'a Semaphore<Async>, task: &Task) -> SemaphoreAcquire<'a> {
    let mut acquisition = semaphore.acquire_async();
    assert!(task.poll(Pin::new(&mut acquisition)).is_pending());
    acquisition
}

fn wakes<const N: usize>(tasks: &[Task; N]) -> [usize; N] {
    tasks.each_ref().map(Task::wakes)
}

/// Returns whether a panic message names the permit limit.
fn names_the_limit(panic: &(dyn Any + Send)) -> bool {
    let message = panic.downcast_ref::<String>().map(String::as_str);
    message
        .or_else(|| panic.downcast_ref::<&str>().copied())
        .is_some_and(|message| message.contains("Semaphore::MAX_PERMITS"))
}

/// Gives one new permit to a thread that is blocked in an acquisition.
///
/// The caller holds every permit, so the thread cannot avoid the queue. A
/// probe acquisition queues before each release. If the thread was queued
/// ahead of the probe, the thread receives the permit and the probe does not
/// wake. The thread must not give that permit back, because the probe would
/// receive it.
fn release_to_blocked_thread(semaphore: &Semaphore<Async>) {
    let deadline = (!is_mutation_testing()).then(|| Instant::now() + DEADLINE);
    loop {
        let task = Task::new();
        let mut probe = queued(semaphore, &task);
        semaphore.add_permits(1);
        if task.wakes() == 0 {
            return;
        }
        // The thread was not queued yet, so take the permit back from the probe.
        match task.poll(Pin::new(&mut probe)) {
            Poll::Ready(permit) => permit.forget(),
            Poll::Pending => unreachable!("a woken probe owns a permit"),
        }
        assert!(
            deadline.is_none_or(|deadline| Instant::now() < deadline),
            "the blocked thread did not queue before the test deadline"
        );
        thread::yield_now();
    }
}

#[test]
fn try_acquire_takes_free_permits_and_dropping_returns_them() {
    let first = LIMIT.try_acquire().unwrap();
    let second = LIMIT.acquire();
    assert!(LIMIT.try_acquire().is_none());
    assert_eq!(LIMIT.available_permits(), 0);
    drop(first);
    assert_eq!(LIMIT.available_permits(), 1);
    let third = LIMIT.try_acquire().unwrap();
    drop((second, third));
    assert_eq!(LIMIT.available_permits(), 2);
}

#[test]
fn forgetting_a_permit_removes_it_for_good() {
    let semaphore = Arc::new(Semaphore::<Async>::new(3));
    semaphore.try_acquire().unwrap().forget();
    assert_eq!(semaphore.available_permits(), 2);
    Semaphore::try_acquire_owned(&semaphore).unwrap().forget();
    assert_eq!(semaphore.available_permits(), 1);
    // The forgotten owned permit still dropped its reference to the semaphore.
    assert_eq!(Arc::strong_count(&semaphore), 1);
    semaphore.add_permits(2);
    assert_eq!(semaphore.available_permits(), 3);
}

#[test]
fn queued_acquisitions_receive_permits_in_registration_order() {
    let semaphore = Semaphore::<Async>::new(0);
    let mut created_first = semaphore.acquire_async();
    let mut created_second = semaphore.acquire_async();
    let mut created_third = semaphore.acquire_async();
    let tasks = [Task::new(), Task::new(), Task::new()];
    // The first poll, not the creation, places an acquisition in the queue.
    assert!(tasks[0].poll(Pin::new(&mut created_third)).is_pending());
    assert!(tasks[1].poll(Pin::new(&mut created_first)).is_pending());
    assert!(tasks[2].poll(Pin::new(&mut created_second)).is_pending());

    // Each release wakes only the head of the queue.
    semaphore.add_permits(1);
    assert_eq!(wakes(&tasks), [1, 0, 0]);
    let Poll::Ready(head) = tasks[0].poll(Pin::new(&mut created_third)) else {
        panic!("the first registration owns the first release");
    };
    assert!(tasks[1].poll(Pin::new(&mut created_first)).is_pending());
    drop(head);
    assert_eq!(wakes(&tasks), [1, 1, 0]);
    let Poll::Ready(head) = tasks[1].poll(Pin::new(&mut created_first)) else {
        panic!("the second registration owns the second release");
    };
    drop(head);
    assert_eq!(wakes(&tasks), [1, 1, 1]);
    let Poll::Ready(head) = tasks[2].poll(Pin::new(&mut created_second)) else {
        panic!("the third registration owns the third release");
    };
    drop(head);
    assert_eq!(semaphore.available_permits(), 1);
}

#[test]
fn queued_acquisitions_keep_released_permits_from_newer_acquisitions() {
    let semaphore = Arc::new(Semaphore::<Async>::new(1));
    let held = semaphore.try_acquire().unwrap();
    let waiter_task = Task::new();
    let mut waiter = queued(&semaphore, &waiter_task);

    // The release goes to the queue head before the head runs again.
    drop(held);
    assert_eq!((waiter_task.wakes(), waiter_task.references()), (1, 2));
    assert_eq!(semaphore.available_permits(), 0);
    assert!(semaphore.try_acquire().is_none());
    assert!(Semaphore::try_acquire_owned(&semaphore).is_none());
    let newcomer_task = Task::new();
    let mut newcomer = queued(&semaphore, &newcomer_task);
    let Poll::Ready(permit) = waiter_task.poll(Pin::new(&mut waiter)) else {
        panic!("the queue head owns the released permit");
    };

    drop(permit);
    assert_eq!(newcomer_task.wakes(), 1);
    let Poll::Ready(permit) = newcomer_task.poll(Pin::new(&mut newcomer)) else {
        panic!("the newcomer is the next queue head");
    };
    drop(permit);
    assert_eq!(semaphore.available_permits(), 1);
    assert_eq!(Arc::strong_count(&semaphore), 1);
}

#[test]
fn cancelling_a_queued_acquisition_consumes_no_permit_and_drops_its_waker() {
    let semaphore = Arc::new(Semaphore::<Async>::new(0));
    let [cancelled_task, owned_task, next_task] = [Task::new(), Task::new(), Task::new()];
    let cancelled = queued(&semaphore, &cancelled_task);
    let mut owned = Semaphore::acquire_owned_async(&semaphore);
    assert!(owned_task.poll(Pin::new(&mut owned)).is_pending());
    let mut next = queued(&semaphore, &next_task);
    assert_eq!((cancelled_task.references(), owned_task.references()), (3, 3));
    drop(cancelled);
    drop(owned);
    assert_eq!((cancelled_task.references(), owned_task.references()), (2, 2));
    assert_eq!(Arc::strong_count(&semaphore), 1);

    semaphore.add_permits(1);
    assert_eq!((cancelled_task.wakes(), owned_task.wakes(), next_task.wakes()), (0, 0, 1));
    assert!(next_task.poll(Pin::new(&mut next)).is_ready());
    assert_eq!(semaphore.available_permits(), 1);

    // Cancelling the only queued acquisition makes later releases free again.
    let held = semaphore.try_acquire().unwrap();
    drop(queued(&semaphore, &Task::new()));
    drop(held);
    assert_eq!(semaphore.available_permits(), 1);
    assert!(semaphore.try_acquire().is_some());
}

#[test]
fn dropping_a_granted_acquisition_passes_its_permit_on() {
    let semaphore = Semaphore::<Async>::new(1);
    let held = semaphore.try_acquire().unwrap();
    let [granted_task, next_task] = [Task::new(), Task::new()];
    let granted = queued(&semaphore, &granted_task);
    let mut next = queued(&semaphore, &next_task);
    drop(held);
    assert_eq!((granted_task.wakes(), next_task.wakes()), (1, 0));

    // The granted acquisition is dropped before it polls again.
    drop(granted);
    assert_eq!(next_task.wakes(), 1);
    let Poll::Ready(permit) = next_task.poll(Pin::new(&mut next)) else {
        panic!("the next acquisition owns the passed permit");
    };

    // Without a next acquisition, the passed permit joins the free permits.
    let alone_task = Task::new();
    let alone = queued(&semaphore, &alone_task);
    semaphore.add_permits(2);
    assert_eq!((alone_task.wakes(), semaphore.available_permits()), (1, 1));
    drop(alone);
    assert_eq!(semaphore.available_permits(), 2);
    drop(permit);
    assert_eq!(semaphore.available_permits(), 3);
}

#[test]
fn add_permits_serves_queued_acquisitions_in_order_before_freeing_the_rest() {
    let semaphore = Semaphore::<Async>::new(0);
    let tasks = [Task::new(), Task::new(), Task::new()];
    let mut waiting = tasks.each_ref().map(|task| queued(&semaphore, task));
    semaphore.add_permits(2);
    assert_eq!(wakes(&tasks), [1, 1, 0]);
    assert_eq!(semaphore.available_permits(), 0);
    semaphore.add_permits(3);
    assert_eq!(wakes(&tasks), [1, 1, 1]);
    assert_eq!(semaphore.available_permits(), 2);
    for (task, acquisition) in tasks.iter().zip(&mut waiting) {
        assert!(task.poll(Pin::new(acquisition)).is_ready());
    }
    assert_eq!(semaphore.available_permits(), 5);
}

#[test]
fn add_permits_serves_a_long_queue_in_one_call() {
    let semaphore = Semaphore::<Async>::new(0);
    let tasks: [Task; 20] = std::array::from_fn(|_| Task::new());
    let mut waiting = tasks.each_ref().map(|task| queued(&semaphore, task));
    semaphore.add_permits(19);
    let mut expected = [1; 20];
    expected[19] = 0;
    assert_eq!(wakes(&tasks), expected);
    assert_eq!(semaphore.available_permits(), 0);
    semaphore.add_permits(3);
    assert_eq!(wakes(&tasks), [1; 20]);
    assert_eq!(semaphore.available_permits(), 2);
    for (task, acquisition) in tasks.iter().zip(&mut waiting) {
        assert!(task.poll(Pin::new(acquisition)).is_ready());
    }
    assert_eq!(semaphore.available_permits(), 22);
}

#[test]
fn owned_permits_keep_the_semaphore_alive_until_they_are_dropped() {
    let semaphore = Arc::new(Semaphore::<Async>::new(1));
    let observer = Arc::downgrade(&semaphore);
    let permit = Semaphore::acquire_owned(&semaphore);
    assert!(Semaphore::try_acquire_owned(&semaphore).is_none());
    assert_eq!(Arc::strong_count(&semaphore), 2);
    drop(semaphore);
    assert_eq!(permit.semaphore().available_permits(), 0);
    let semaphore = observer.upgrade().unwrap();
    drop(permit);
    assert_eq!(semaphore.available_permits(), 1);
    assert_eq!(Arc::strong_count(&semaphore), 1);
    drop(semaphore);
    assert!(observer.upgrade().is_none());
}

#[test]
fn owned_acquisitions_wait_in_the_same_queue_as_borrowed_ones() {
    let semaphore = Arc::new(Semaphore::<Async>::new(1));
    let held = semaphore.try_acquire().unwrap();
    let [owned_task, borrowed_task] = [Task::new(), Task::new()];
    let mut owned = Semaphore::acquire_owned_async(&semaphore);
    assert!(owned_task.poll(Pin::new(&mut owned)).is_pending());
    let mut borrowed = queued(&semaphore, &borrowed_task);
    // The owned future holds its own reference to the semaphore.
    assert_eq!(Arc::strong_count(&semaphore), 2);

    drop(held);
    assert_eq!((owned_task.wakes(), borrowed_task.wakes()), (1, 0));
    let Poll::Ready(permit) = owned_task.poll(Pin::new(&mut owned)) else {
        panic!("the owned acquisition is the queue head");
    };
    assert!(Arc::ptr_eq(permit.semaphore(), &semaphore));
    // The permit took over the reference of the completed future.
    drop(owned);
    assert_eq!(Arc::strong_count(&semaphore), 2);
    drop(permit);
    assert_eq!(Arc::strong_count(&semaphore), 1);
    assert_eq!(borrowed_task.wakes(), 1);
    assert!(borrowed_task.poll(Pin::new(&mut borrowed)).is_ready());
    assert_eq!(semaphore.available_permits(), 1);
}

#[test]
fn blocking_acquire_receives_a_permit_released_by_another_thread() {
    let semaphore = Arc::new(Semaphore::<Async>::new(1));
    let held = semaphore.try_acquire().unwrap();
    let worker = {
        let semaphore = Arc::clone(&semaphore);
        // Forgetting keeps the received permit away from the probe that is still queued.
        thread::spawn(move || semaphore.acquire().forget())
    };
    release_to_blocked_thread(&semaphore);
    join(worker);
    drop(held);
    assert_eq!(semaphore.available_permits(), 1);
}

#[test]
fn blocking_owned_acquire_receives_a_permit_released_by_another_thread() {
    let semaphore = Arc::new(Semaphore::<Async>::new(1));
    let held = Semaphore::try_acquire_owned(&semaphore).unwrap();
    let worker = {
        let semaphore = Arc::clone(&semaphore);
        thread::spawn(move || Semaphore::acquire_owned(&semaphore))
    };
    release_to_blocked_thread(&semaphore);
    let permit = join(worker);
    assert!(Arc::ptr_eq(permit.semaphore(), &semaphore));
    drop((held, permit));
    assert_eq!(semaphore.available_permits(), 2);
    assert_eq!(Arc::strong_count(&semaphore), 1);
}

#[test]
fn repolling_with_the_same_task_keeps_one_waker_clone() {
    let semaphore = Semaphore::<Async>::new(0);
    let task = Task::new();
    let mut acquisition = queued(&semaphore, &task);
    for _ in 0..3 {
        assert!(task.poll(Pin::new(&mut acquisition)).is_pending());
    }
    // The observer, its waker, and one queued clone.
    assert_eq!(task.references(), 3);
    semaphore.add_permits(1);
    assert_eq!((task.wakes(), task.references()), (1, 2));
    assert!(task.poll(Pin::new(&mut acquisition)).is_ready());
}

#[test]
fn repolling_with_another_task_replaces_and_drops_the_previous_waker() {
    let semaphore = Semaphore::<Async>::new(0);
    let [first, second] = [Task::new(), Task::new()];
    let mut acquisition = queued(&semaphore, &first);
    assert!(second.poll(Pin::new(&mut acquisition)).is_pending());
    assert_eq!((first.references(), second.references()), (2, 3));
    semaphore.add_permits(1);
    assert_eq!((first.wakes(), second.wakes()), (0, 1));
    assert!(second.poll(Pin::new(&mut acquisition)).is_ready());
}

#[test]
fn an_acquisition_clones_the_waker_once_when_it_joins_the_queue() {
    // A waker that counts its clones and does nothing when it wakes.
    static CLONES: AtomicUsize = AtomicUsize::new(0);
    static VTABLE: RawWakerVTable = RawWakerVTable::new(clone_waker, ignore_waker, ignore_waker, ignore_waker);
    fn clone_waker(_: *const ()) -> RawWaker {
        CLONES.fetch_add(1, Ordering::Relaxed);
        RawWaker::new(ptr::null(), &VTABLE)
    }
    fn ignore_waker(_: *const ()) {}
    // SAFETY: no function of the vtable reads the data pointer or owns a resource.
    let waker = unsafe { Waker::from_raw(RawWaker::new(ptr::null(), &VTABLE)) };
    let mut context = Context::from_waker(&waker);
    let semaphore = Semaphore::<Async>::new(1);

    // An acquisition that takes a free permit does not clone the waker.
    let mut free = semaphore.acquire_async();
    let Poll::Ready(permit) = Pin::new(&mut free).poll(&mut context) else {
        panic!("the first poll takes the free permit");
    };
    assert_eq!(CLONES.load(Ordering::Relaxed), 0);

    // The queue keeps its clone while the same waker polls again.
    let mut waiting = semaphore.acquire_async();
    for _ in 0..3 {
        assert!(Pin::new(&mut waiting).poll(&mut context).is_pending());
    }
    assert_eq!(CLONES.load(Ordering::Relaxed), 1);
    drop(permit);
    assert!(Pin::new(&mut waiting).poll(&mut context).is_ready());
    assert_eq!(CLONES.load(Ordering::Relaxed), 1);
}

#[test]
fn a_panicking_waker_clone_leaves_the_semaphore_usable() {
    let semaphore = Semaphore::<Async>::new(0);
    let mut acquisition = semaphore.acquire_async();
    // A failed first registration leaves the acquisition outside the queue.
    let waker = clone_hook_waker(|| panic!("test semaphore registration clone unwinding"));
    catch_unwind(AssertUnwindSafe(|| {
        Pin::new(&mut acquisition).poll(&mut Context::from_waker(&waker))
    }))
    .unwrap_err();
    semaphore.add_permits(1);
    assert_eq!(semaphore.available_permits(), 1);
    let held = semaphore.try_acquire().unwrap();

    // A failed replacement keeps the waker that is already queued.
    let task = Task::new();
    assert!(task.poll(Pin::new(&mut acquisition)).is_pending());
    let waker = clone_hook_waker(|| panic!("test semaphore replacement clone unwinding"));
    catch_unwind(AssertUnwindSafe(|| {
        Pin::new(&mut acquisition).poll(&mut Context::from_waker(&waker))
    }))
    .unwrap_err();
    assert_eq!(task.references(), 3);
    drop(held);
    assert_eq!(task.wakes(), 1);
    assert!(task.poll(Pin::new(&mut acquisition)).is_ready());
    assert_eq!(semaphore.available_permits(), 1);
}

#[test]
fn a_permit_released_during_registration_completes_the_acquisition_without_queueing() {
    // The registration takes one released permit and leaves the others free.
    for released in [1, 3] {
        let semaphore = Arc::new(Semaphore::<Async>::new(0));
        let releaser = Arc::clone(&semaphore);
        // The semaphore clones the waker after its lock-free attempt failed.
        let waker = clone_hook_waker(move || releaser.add_permits(released));
        let mut acquisition = semaphore.acquire_async();
        let Poll::Ready(permit) = Pin::new(&mut acquisition).poll(&mut Context::from_waker(&waker)) else {
            panic!("the registration takes a permit released during its waker clone");
        };
        assert_eq!(semaphore.available_permits(), released - 1);
        drop(permit);
        assert_eq!(semaphore.available_permits(), released);
    }
}

#[test]
fn a_permit_released_during_waker_replacement_completes_the_acquisition() {
    let semaphore = Arc::new(Semaphore::<Async>::new(0));
    let task = Task::new();
    let mut acquisition = queued(&semaphore, &task);
    let releaser = Arc::clone(&semaphore);
    // The release hands its permit to the queued acquisition while the
    // replacement clone runs outside the queue lock.
    let waker = clone_hook_waker(move || releaser.add_permits(1));
    let Poll::Ready(permit) = Pin::new(&mut acquisition).poll(&mut Context::from_waker(&waker)) else {
        panic!("the replacement observes the permit granted during its clone");
    };
    assert_eq!((task.wakes(), task.references()), (1, 2));
    drop(permit);
    assert_eq!(semaphore.available_permits(), 1);
}

/// A waker that adds a permit when it wakes and when its last reference drops.
struct Reentrant(Arc<Semaphore<Async>>);

impl Wake for Reentrant {
    fn wake(self: StdArc<Self>) {
        self.0.add_permits(1);
    }
}

impl Drop for Reentrant {
    fn drop(&mut self) {
        self.0.add_permits(1);
    }
}

#[test]
fn wakers_can_reenter_the_semaphore_when_they_wake_or_drop() {
    let semaphore = Arc::new(Semaphore::<Async>::new(0));
    let task = Task::new();
    // Each acquisition queues the only remaining reference to its reentrant waker.
    let register = |acquisition: &mut SemaphoreAcquire<'_>| {
        let waker = Waker::from(StdArc::new(Reentrant(Arc::clone(&semaphore))));
        assert!(Pin::new(acquisition).poll(&mut Context::from_waker(&waker)).is_pending());
    };

    // Cancellation drops the waker, which adds a permit.
    let mut cancelled = semaphore.acquire_async();
    register(&mut cancelled);
    drop(cancelled);
    assert_eq!(semaphore.available_permits(), 1);
    let held = semaphore.try_acquire().unwrap();

    // Replacement drops the waker, which hands a new permit to this acquisition.
    let mut replaced = semaphore.acquire_async();
    register(&mut replaced);
    assert!(task.poll(Pin::new(&mut replaced)).is_pending());
    assert_eq!(task.wakes(), 1);
    let Poll::Ready(replaced) = task.poll(Pin::new(&mut replaced)) else {
        panic!("the dropped waker released a permit to this acquisition");
    };

    // A grant wakes the waker, which adds a permit, then drops it, which adds another.
    let mut granted = semaphore.acquire_async();
    register(&mut granted);
    drop(held);
    assert_eq!(semaphore.available_permits(), 2);
    let Poll::Ready(granted) = task.poll(Pin::new(&mut granted)) else {
        panic!("the release granted this acquisition");
    };
    drop((replaced, granted));
    assert_eq!(semaphore.available_permits(), 4);
}

#[test]
#[should_panic(expected = "must not be polled after it completed")]
fn polling_a_completed_acquisition_panics() {
    let semaphore = Semaphore::<Async>::new(1);
    let task = Task::new();
    let mut acquisition = semaphore.acquire_async();
    assert!(task.poll(Pin::new(&mut acquisition)).is_ready());
    _ = task.poll(Pin::new(&mut acquisition));
}

#[test]
fn permit_counts_above_the_maximum_panic_without_changing_the_semaphore() {
    // Each panic must come from a limit check that names the limit. An
    // overflow in the permit arithmetic panics with another message.
    assert!(names_the_limit(
        &*catch_unwind(|| Semaphore::<Async>::new(Semaphore::<Async>::MAX_PERMITS + 1)).unwrap_err()
    ));

    let full = Semaphore::<Async>::new(Semaphore::<Async>::MAX_PERMITS);
    assert!(names_the_limit(&*catch_unwind(|| full.add_permits(1)).unwrap_err()));
    assert_eq!(full.available_permits(), Semaphore::<Async>::MAX_PERMITS);
    let permit = full.try_acquire().unwrap();
    full.add_permits(1);
    // Giving the permit back would raise the free count above the maximum.
    assert!(names_the_limit(&*catch_unwind(AssertUnwindSafe(|| drop(permit))).unwrap_err()));
    assert_eq!(full.available_permits(), Semaphore::<Async>::MAX_PERMITS);

    // The limit applies before any queued acquisition receives a permit.
    let empty = Semaphore::<Async>::new(0);
    let task = Task::new();
    let mut waiting = queued(&empty, &task);
    assert!(names_the_limit(
        &*catch_unwind(|| empty.add_permits(Semaphore::<Async>::MAX_PERMITS + 1)).unwrap_err()
    ));
    assert_eq!(task.wakes(), 0);
    empty.add_permits(Semaphore::<Async>::MAX_PERMITS);
    assert_eq!((task.wakes(), empty.available_permits()), (1, Semaphore::<Async>::MAX_PERMITS - 1));
    assert!(task.poll(Pin::new(&mut waiting)).is_ready());
    assert_eq!(empty.available_permits(), Semaphore::<Async>::MAX_PERMITS);
}

#[test]
fn debug_output_shows_free_permits_and_waiting_state() {
    let semaphore = Arc::new(Semaphore::<Async>::new(2));
    assert_eq!(format!("{semaphore:?}"), "Semaphore { available_permits: 2, .. }");
    let permit = semaphore.try_acquire().unwrap();
    assert_eq!(
        format!("{permit:?}"),
        "SemaphorePermit { semaphore: Semaphore { available_permits: 1, .. } }"
    );
    let owned = Semaphore::try_acquire_owned(&semaphore).unwrap();
    assert_eq!(
        format!("{owned:?}"),
        "OwnedSemaphorePermit { semaphore: Semaphore { available_permits: 0, .. }, .. }"
    );

    let task = Task::new();
    let mut waiting = semaphore.acquire_async();
    assert_eq!(format!("{waiting:?}"), "SemaphoreAcquire { waiting: false, .. }");
    assert!(task.poll(Pin::new(&mut waiting)).is_pending());
    assert_eq!(format!("{waiting:?}"), "SemaphoreAcquire { waiting: true, .. }");
    let mut owned_waiting = Semaphore::acquire_owned_async(&semaphore);
    assert_eq!(format!("{owned_waiting:?}"), "SemaphoreAcquireOwned { waiting: false, .. }");
    assert!(task.poll(Pin::new(&mut owned_waiting)).is_pending());
    assert_eq!(format!("{owned_waiting:?}"), "SemaphoreAcquireOwned { waiting: true, .. }");

    // A completed acquisition no longer waits.
    drop(permit);
    assert!(task.poll(Pin::new(&mut waiting)).is_ready());
    assert_eq!(format!("{waiting:?}"), "SemaphoreAcquire { waiting: false, .. }");
}

/// Runs threads that take and give back permits, and asserts that the holders
/// never exceed `permits`.
///
/// For each round, `take` takes a permit in the way that its round number
/// selects. While it holds the permit, it calls `hold`.
fn holders_never_exceed<M: Mode + 'static>(permits: usize, take: fn(&Arc<Semaphore<M>>, usize, &dyn Fn())) {
    let workers = if cfg!(miri) { 3 } else { 6 };
    let rounds = if cfg!(miri) { 12 } else { 200 };
    let semaphore = Arc::new(Semaphore::<M>::new(permits));
    let holders = StdArc::new(AtomicUsize::new(0));
    // Starting together makes the workers overlap even when threads start slowly.
    let start = StdArc::new(Barrier::new(workers));
    let handles: Vec<_> = (0..workers)
        .map(|worker| {
            let semaphore = Arc::clone(&semaphore);
            let holders = StdArc::clone(&holders);
            let start = StdArc::clone(&start);
            thread::spawn(move || {
                let hold = || {
                    let current = holders.fetch_add(1, Ordering::SeqCst) + 1;
                    assert!(current <= permits, "{current} holders share {permits} permits");
                    // Spinning keeps the permit long enough for other holders to
                    // overlap, without giving the processor away under load.
                    for _ in 0..256 {
                        std::hint::spin_loop();
                    }
                    holders.fetch_sub(1, Ordering::SeqCst);
                };
                start.wait();
                for round in 0..rounds {
                    take(&semaphore, worker + round, &hold);
                }
            })
        })
        .collect();
    for handle in handles {
        join(handle);
    }
    assert_eq!(semaphore.available_permits(), permits);
}

#[test]
fn concurrent_holders_never_exceed_the_permit_count() {
    holders_never_exceed::<Async>(3, |semaphore, round, hold| match round % 4 {
        0 => {
            let _permit = semaphore.acquire();
            hold();
        }
        1 => {
            let _permit = Semaphore::acquire_owned(semaphore);
            hold();
        }
        2 => {
            if let Some(_permit) = semaphore.try_acquire() {
                hold();
            }
        }
        _ => {
            // Registers once, then cancels, possibly after a release granted it.
            let mut acquisition = semaphore.acquire_async();
            if let Poll::Ready(_permit) = Pin::new(&mut acquisition).poll(&mut Context::from_waker(Waker::noop())) {
                hold();
            }
        }
    });
}

#[test]
fn concurrent_blocking_holders_never_exceed_the_permit_count() {
    holders_never_exceed::<performables::sync::Sync>(2, |semaphore, round, hold| match round % 3 {
        0 => {
            let _permit = semaphore.acquire();
            hold();
        }
        1 => {
            let _permit = Semaphore::acquire_owned(semaphore);
            hold();
        }
        _ => {
            if let Some(_permit) = semaphore.try_acquire() {
                hold();
            }
        }
    });
}

#[test]
fn a_blocking_semaphore_gives_a_returned_permit_to_a_waiting_thread() {
    let semaphore: Arc<Semaphore> = Arc::new(Semaphore::new(1));
    let held = semaphore.try_acquire().unwrap();
    let waiting = thread::spawn({
        let semaphore = Arc::clone(&semaphore);
        move || Semaphore::acquire_owned(&semaphore).forget()
    });
    drop(held);
    join(waiting);
    // The waiting thread took the returned permit.
    assert_eq!(semaphore.available_permits(), 0);
}

#[path = "support/edge_cases.rs"]
mod support;
#[path = "support/waker.rs"]
mod waker_support;
