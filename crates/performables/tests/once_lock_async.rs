// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Asynchronous initialization, waiting, turn handoff and ownership for `OnceLock<T, Async>`.
//!
//! Most cases poll futures by hand, so each step of the wait protocol is
//! deterministic. One case drives the cell from several blocking threads.

use std::cell::Cell;
use std::future::{Ready, ready};
use std::panic::{AssertUnwindSafe, RefUnwindSafe, UnwindSafe, catch_unwind};
use std::pin::{Pin, pin};
use std::rc::Rc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Barrier, Mutex, MutexGuard};
use std::task::{Context, Poll, RawWaker, RawWakerVTable, Wake, Waker};
use std::thread;
use std::time::Instant;

use performables::sync::Async;
use performables::sync::once::OnceLock;
use static_assertions::{assert_impl_all, assert_not_impl_any};
use support::{DEADLINE, Task, join};
use testing_aids::is_mutation_testing;

assert_impl_all!(OnceLock<u32, Async>: Send, Sync, UnwindSafe, RefUnwindSafe);
assert_impl_all!(OnceLock<Cell<u32>, Async>: Send);
assert_not_impl_any!(OnceLock<Cell<u32>, Async>: Sync);
assert_not_impl_any!(OnceLock<Rc<u32>, Async>: Send, Sync);
assert_not_impl_any!(OnceLock<MutexGuard<'static, u32>, Async>: Send, Sync);

/// Stays pending until the test opens its gate, then returns its output.
///
/// Tests poll again explicitly, so this future does not store a waker.
struct Gated<T> {
    gate: Rc<Cell<bool>>,
    output: Option<T>,
}

impl<T> Gated<T> {
    fn new(gate: &Rc<Cell<bool>>, output: T) -> Self {
        Self {
            gate: Rc::clone(gate),
            output: Some(output),
        }
    }
}

impl<T: Unpin> Future for Gated<T> {
    type Output = T;

    fn poll(mut self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<T> {
        if self.gate.get() {
            self.output.take().map_or(Poll::Pending, Poll::Ready)
        } else {
            Poll::Pending
        }
    }
}

/// Returns pending once and wakes itself, so other threads can queue meanwhile.
struct YieldOnce<T> {
    output: Option<T>,
    yielded: bool,
}

impl<T: Unpin> Future for YieldOnce<T> {
    type Output = T;

    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<T> {
        if self.yielded {
            return self.output.take().map_or(Poll::Pending, Poll::Ready);
        }
        self.yielded = true;
        cx.waker().wake_by_ref();
        Poll::Pending
    }
}

/// Counts its drops, so tests can observe which values the cell keeps.
#[derive(Debug)]
struct Payload {
    value: u32,
    drops: Rc<Cell<usize>>,
}

impl Payload {
    fn new(value: u32, drops: &Rc<Cell<usize>>) -> Self {
        Self {
            value,
            drops: Rc::clone(drops),
        }
    }
}

impl Drop for Payload {
    fn drop(&mut self) {
        self.drops.set(self.drops.get() + 1);
    }
}

#[test]
fn a_stored_value_is_returned_and_the_unused_initializer_is_dropped() {
    let cell = OnceLock::<_, Async>::from(7);
    let drops = Rc::new(Cell::new(0));
    let captured = Payload::new(0, &drops);
    let task = Task::new();
    let mut infallible = pin!(cell.get_or_init_async(move || -> Ready<u32> {
        drop(captured);
        unreachable!("a stored value makes the initializer unnecessary");
    }));
    assert_eq!(drops.get(), 0);
    assert_eq!(task.poll(infallible.as_mut()), Poll::Ready(&7));
    assert_eq!(drops.get(), 1);
    let mut fallible = pin!(cell.get_or_try_init_async(|| ready(Err::<u32, ()>(()))));
    assert_eq!(task.poll(fallible.as_mut()), Poll::Ready(Ok(&7)));
    assert_eq!((cell.get(), task.wakes(), task.references()), (Some(&7), 0, 2));
}

#[test]
fn a_waiting_call_returns_the_running_initializer_value_without_running_its_own() {
    let cell = OnceLock::<_, Async>::new();
    let gate = Rc::new(Cell::new(false));
    let calls = Cell::new(0);
    let (first_task, second_task) = (Task::new(), Task::new());
    let mut first = pin!(cell.get_or_init_async(|| Gated::new(&gate, 7)));
    let mut second = pin!(cell.get_or_init_async(|| {
        calls.set(calls.get() + 1);
        ready(9)
    }));
    assert!(first_task.poll(first.as_mut()).is_pending());
    assert!(second_task.poll(second.as_mut()).is_pending());
    assert_eq!((cell.get(), second_task.wakes()), (None, 0));
    gate.set(true);
    assert_eq!(first_task.poll(first.as_mut()), Poll::Ready(&7));
    assert_eq!(second_task.wakes(), 1);
    assert_eq!(second_task.poll(second.as_mut()), Poll::Ready(&7));
    assert_eq!(calls.get(), 0);
}

#[test]
fn cancelling_the_running_initializer_passes_the_turn_to_the_earliest_waiter() {
    let cell = OnceLock::<_, Async>::new();
    let gate = Rc::new(Cell::new(false));
    let calls = Cell::new(0);
    let counted = |value| {
        calls.set(calls.get() + 1);
        ready(value)
    };
    let tasks = [Task::new(), Task::new(), Task::new(), Task::new()];
    let mut first = Box::pin(cell.get_or_init_async(|| Gated::new(&gate, 1)));
    let mut second = pin!(cell.get_or_init_async(|| counted(2)));
    let mut third = pin!(cell.get_or_init_async(|| counted(3)));
    assert!(tasks[0].poll(first.as_mut()).is_pending());
    assert!(tasks[1].poll(second.as_mut()).is_pending());
    assert!(tasks[2].poll(third.as_mut()).is_pending());
    drop(first);
    assert_eq!((tasks[1].wakes(), tasks[2].wakes()), (1, 0));
    // A new call does not overtake the waiter that received the turn.
    let mut late = pin!(cell.get_or_init_async(|| counted(4)));
    assert!(tasks[3].poll(late.as_mut()).is_pending());
    assert!(tasks[2].poll(third.as_mut()).is_pending());
    assert_eq!(calls.get(), 0);
    assert_eq!(tasks[1].poll(second.as_mut()), Poll::Ready(&2));
    assert_eq!((calls.get(), tasks[2].wakes(), tasks[3].wakes()), (1, 1, 1));
    assert_eq!(tasks[2].poll(third.as_mut()), Poll::Ready(&2));
    assert_eq!(tasks[3].poll(late.as_mut()), Poll::Ready(&2));
    assert_eq!(calls.get(), 1);
}

#[test]
fn an_initializer_error_reaches_only_its_caller_and_the_next_waiter_initializes() {
    let cell = OnceLock::<_, Async>::new();
    let gate = Rc::new(Cell::new(false));
    let (first_task, second_task) = (Task::new(), Task::new());
    let mut first = pin!(cell.get_or_try_init_async(|| Gated::new(&gate, Err("unavailable"))));
    let mut second = pin!(cell.get_or_try_init_async(|| ready(Ok::<_, &str>(5))));
    assert!(first_task.poll(first.as_mut()).is_pending());
    assert!(second_task.poll(second.as_mut()).is_pending());
    gate.set(true);
    assert_eq!(first_task.poll(first.as_mut()), Poll::Ready(Err("unavailable")));
    assert_eq!((cell.get(), second_task.wakes()), (None, 1));
    assert_eq!(second_task.poll(second.as_mut()), Poll::Ready(Ok(&5)));
}

#[test]
fn an_initializer_panic_reaches_only_its_caller_and_the_next_waiter_initializes() {
    let cell = OnceLock::<_, Async>::new();
    let gate = Rc::new(Cell::new(false));
    let (first_task, second_task) = (Task::new(), Task::new());
    let mut first = Box::pin(cell.get_or_init_async(|| {
        let opened = Gated::new(&gate, ());
        async move {
            opened.await;
            panic!("test initializer failure");
        }
    }));
    let mut second = pin!(cell.get_or_init_async(|| ready(3)));
    assert!(first_task.poll(first.as_mut()).is_pending());
    assert!(second_task.poll(second.as_mut()).is_pending());
    gate.set(true);
    let panic = catch_unwind(AssertUnwindSafe(|| first_task.poll(first.as_mut()))).unwrap_err();
    assert_eq!(panic.downcast_ref::<&str>(), Some(&"test initializer failure"));
    drop(first);
    assert_eq!((cell.get(), second_task.wakes()), (None, 1));
    assert_eq!(second_task.poll(second.as_mut()), Poll::Ready(&3));
}

#[test]
fn set_wins_over_a_running_initializer_whose_result_is_dropped() {
    let drops = Rc::new(Cell::new(0));
    let cell = OnceLock::<_, Async>::new();
    let gate = Rc::new(Cell::new(false));
    let calls = Cell::new(0);
    let (first_task, second_task) = (Task::new(), Task::new());
    let mut first = pin!(cell.get_or_init_async(|| Gated::new(&gate, Payload::new(1, &drops))));
    let mut second = pin!(cell.get_or_init_async(|| {
        calls.set(calls.get() + 1);
        ready(Payload::new(3, &drops))
    }));
    assert!(first_task.poll(first.as_mut()).is_pending());
    assert!(second_task.poll(second.as_mut()).is_pending());
    cell.set(Payload::new(2, &drops)).unwrap();
    assert_eq!(second_task.wakes(), 1);
    assert_eq!(second_task.poll(second.as_mut()).map(|payload| payload.value), Poll::Ready(2));
    gate.set(true);
    assert_eq!(first_task.poll(first.as_mut()).map(|payload| payload.value), Poll::Ready(2));
    assert_eq!((drops.get(), calls.get()), (1, 0));
    let rejected = cell.set(Payload::new(4, &drops)).unwrap_err();
    assert_eq!((rejected.value, drops.get()), (4, 1));
}

#[test]
fn an_initializer_that_fails_after_set_stored_a_value_returns_its_error() {
    let cell = OnceLock::<_, Async>::new();
    let gate = Rc::new(Cell::new(false));
    let task = Task::new();
    let mut failing = pin!(cell.get_or_try_init_async(|| Gated::new(&gate, Err("unavailable"))));
    assert!(task.poll(failing.as_mut()).is_pending());
    cell.set(2).unwrap();
    gate.set(true);
    assert_eq!(task.poll(failing.as_mut()), Poll::Ready(Err("unavailable")));
    assert_eq!(cell.get(), Some(&2));
}

#[test]
fn set_while_a_waiter_holds_the_turn_completes_every_waiter_and_leaves_the_cell_reusable() {
    let mut cell = OnceLock::<_, Async>::new();
    let gate = Rc::new(Cell::new(false));
    let calls = Cell::new(0);
    let counted = |value| {
        calls.set(calls.get() + 1);
        ready(Ok::<_, ()>(value))
    };
    {
        let tasks = [Task::new(), Task::new(), Task::new()];
        let mut first = pin!(cell.get_or_try_init_async(|| Gated::new(&gate, Err(()))));
        let mut second = pin!(cell.get_or_try_init_async(|| counted(2)));
        let mut third = pin!(cell.get_or_try_init_async(|| counted(3)));
        assert!(tasks[0].poll(first.as_mut()).is_pending());
        assert!(tasks[1].poll(second.as_mut()).is_pending());
        assert!(tasks[2].poll(third.as_mut()).is_pending());
        gate.set(true);
        assert_eq!(tasks[0].poll(first.as_mut()), Poll::Ready(Err(())));
        assert_eq!((tasks[1].wakes(), tasks[2].wakes()), (1, 0));
        cell.set(4).unwrap();
        assert_eq!((tasks[1].wakes(), tasks[2].wakes()), (1, 1));
        assert_eq!(tasks[1].poll(second.as_mut()), Poll::Ready(Ok(&4)));
        assert_eq!(tasks[2].poll(third.as_mut()), Poll::Ready(Ok(&4)));
        assert_eq!(calls.get(), 0);
    }
    assert_eq!(cell.take(), Some(4));
    // No turn remains taken, so the next call initializes without waiting.
    let task = Task::new();
    let mut next = pin!(cell.get_or_try_init_async(|| counted(5)));
    assert_eq!(task.poll(next.as_mut()), Poll::Ready(Ok(&5)));
    assert_eq!(calls.get(), 1);
}

#[test]
fn a_waiter_dropped_after_receiving_the_turn_passes_it_on() {
    let cell = OnceLock::<_, Async>::new();
    let gate = Rc::new(Cell::new(false));
    let tasks = [Task::new(), Task::new(), Task::new()];
    let mut first = Box::pin(cell.get_or_init_async(|| Gated::new(&gate, 1)));
    let mut second = Box::pin(cell.get_or_init_async(|| ready(2)));
    let mut third = Box::pin(cell.get_or_init_async(|| ready(3)));
    assert!(tasks[0].poll(first.as_mut()).is_pending());
    assert!(tasks[1].poll(second.as_mut()).is_pending());
    assert!(tasks[2].poll(third.as_mut()).is_pending());
    drop(first);
    assert_eq!((tasks[1].wakes(), tasks[2].wakes()), (1, 0));
    drop(second);
    assert_eq!(tasks[2].wakes(), 1);
    drop(third);
    // The last waiter left without initializing, so the next call starts at once.
    let task = Task::new();
    let mut next = pin!(cell.get_or_init_async(|| ready(4)));
    assert_eq!(task.poll(next.as_mut()), Poll::Ready(&4));
}

#[test]
fn polling_with_a_new_waker_releases_the_previous_one() {
    let cell = OnceLock::<_, Async>::new();
    let gate = Rc::new(Cell::new(false));
    let (initializer, previous, current) = (Task::new(), Task::new(), Task::new());
    let mut first = pin!(cell.get_or_init_async(|| Gated::new(&gate, 1)));
    let mut second = pin!(cell.get_or_init_async(|| ready(2)));
    assert!(initializer.poll(first.as_mut()).is_pending());
    assert!(previous.poll(second.as_mut()).is_pending());
    assert!(previous.poll(second.as_mut()).is_pending());
    // The queue holds one clone, not one per poll.
    assert_eq!(previous.references(), 3);
    assert!(current.poll(second.as_mut()).is_pending());
    assert_eq!((previous.references(), current.references()), (2, 3));
    gate.set(true);
    assert_eq!(initializer.poll(first.as_mut()), Poll::Ready(&1));
    assert_eq!((previous.wakes(), current.wakes()), (0, 1));
    assert_eq!(current.poll(second.as_mut()), Poll::Ready(&1));
    assert_eq!(current.references(), 2);
}

/// Counts the clones of a waker, so tests can see each copy that the cell makes.
#[derive(Default)]
struct Clones(AtomicUsize);

impl Clones {
    fn waker(clones: &Arc<Self>) -> Waker {
        let data = Arc::into_raw(Arc::clone(clones)).cast::<()>();
        // SAFETY: CLONES keeps one strong reference for every RawWaker that it creates.
        unsafe { Waker::from_raw(RawWaker::new(data, &CLONES)) }
    }

    fn count(&self) -> usize {
        self.0.load(Ordering::Relaxed)
    }
}

static CLONES: RawWakerVTable = RawWakerVTable::new(clone_counted, release_counted, ignore_wake, release_counted);

unsafe fn clone_counted(data: *const ()) -> RawWaker {
    // SAFETY: the waker that is cloned owns a strong reference, so the counter is alive.
    let clones = unsafe { &*data.cast::<Clones>() };
    clones.0.fetch_add(1, Ordering::Relaxed);
    // SAFETY: the new RawWaker takes ownership of the added strong reference.
    unsafe { Arc::increment_strong_count(data.cast::<Clones>()) };
    RawWaker::new(data, &CLONES)
}

unsafe fn release_counted(data: *const ()) {
    // SAFETY: a consuming wake or a drop releases the strong reference that its RawWaker owns.
    drop(unsafe { Arc::from_raw(data.cast::<Clones>()) });
}

unsafe fn ignore_wake(_data: *const ()) {}

#[test]
fn a_call_clones_its_waker_only_to_queue() {
    let cell = OnceLock::<_, Async>::new();
    let gate = Rc::new(Cell::new(false));
    let refusing = waker_support::clone_hook_waker(|| panic!("only a call that queues clones its waker"));
    let mut unqueued = Context::from_waker(&refusing);
    let clones = Arc::new(Clones::default());
    let counted = Clones::waker(&clones);
    let mut queued = Context::from_waker(&counted);
    let mut first = pin!(cell.get_or_init_async(|| Gated::new(&gate, 1)));
    let mut second = pin!(cell.get_or_init_async(|| ready(2)));
    assert!(first.as_mut().poll(&mut unqueued).is_pending());
    for _ in 0..3 {
        assert!(second.as_mut().poll(&mut queued).is_pending());
    }
    // The queue keeps one clone, and polling again with the same waker adds none.
    assert_eq!(clones.count(), 1);
    gate.set(true);
    assert_eq!(first.as_mut().poll(&mut unqueued), Poll::Ready(&1));
    // The woken call returns the stored value without queueing again.
    assert_eq!(second.as_mut().poll(&mut unqueued), Poll::Ready(&1));
    assert_eq!(clones.count(), 1);
}

#[test]
fn a_waiter_dropped_while_queued_releases_its_waker_and_keeps_the_queue_order() {
    let cell = OnceLock::<_, Async>::new();
    let gate = Rc::new(Cell::new(false));
    let tasks = [Task::new(), Task::new(), Task::new(), Task::new()];
    let mut first = Box::pin(cell.get_or_init_async(|| Gated::new(&gate, 1)));
    let mut second = pin!(cell.get_or_init_async(|| ready(2)));
    let mut third = Box::pin(cell.get_or_init_async(|| ready(3)));
    let mut fourth = pin!(cell.get_or_init_async(|| ready(4)));
    assert!(tasks[0].poll(first.as_mut()).is_pending());
    assert!(tasks[1].poll(second.as_mut()).is_pending());
    assert!(tasks[2].poll(third.as_mut()).is_pending());
    assert!(tasks[3].poll(fourth.as_mut()).is_pending());
    drop(first);
    assert_eq!(tasks[1].wakes(), 1);
    assert_eq!(tasks[2].references(), 3);
    // Leaving the queue does not pass on the turn that `second` received.
    drop(third);
    assert_eq!(tasks[2].references(), 2);
    assert_eq!((tasks[2].wakes(), tasks[3].wakes()), (0, 0));
    assert_eq!(tasks[1].poll(second.as_mut()), Poll::Ready(&2));
    assert_eq!(tasks[3].wakes(), 1);
    assert_eq!(tasks[3].poll(fourth.as_mut()), Poll::Ready(&2));
}

#[test]
fn a_waker_clone_that_stores_a_value_completes_the_waiting_call() {
    let cell = Arc::new(OnceLock::<_, Async>::new());
    let gate = Rc::new(Cell::new(false));
    let initializer = Task::new();
    let mut first = pin!(cell.get_or_init_async(|| Gated::new(&gate, 1)));
    assert!(initializer.poll(first.as_mut()).is_pending());
    let storing = Arc::clone(&cell);
    let waker = waker_support::clone_hook_waker(move || storing.set(2).unwrap());
    let mut second = pin!(cell.get_or_init_async(|| ready(3)));
    assert_eq!(second.as_mut().poll(&mut Context::from_waker(&waker)), Poll::Ready(&2));
    gate.set(true);
    assert_eq!(initializer.poll(first.as_mut()), Poll::Ready(&2));
}

/// Stores a value when the last reference to the waker drops.
struct SetOnDrop(Arc<OnceLock<u32, Async>>);

impl Wake for SetOnDrop {
    fn wake(self: Arc<Self>) {
        unreachable!("the test replaces this waker before any wake");
    }
}

impl Drop for SetOnDrop {
    #[expect(clippy::unwrap_used, reason = "a rejected store must fail the test")]
    fn drop(&mut self) {
        self.0.set(4).unwrap();
    }
}

#[test]
fn a_replaced_or_cancelled_waker_drops_outside_the_lock() {
    for cancel in [false, true] {
        let cell = Arc::new(OnceLock::<_, Async>::new());
        let gate = Rc::new(Cell::new(false));
        let initializer = Task::new();
        let mut first = pin!(cell.get_or_init_async(|| Gated::new(&gate, 1)));
        assert!(initializer.poll(first.as_mut()).is_pending());
        let mut second = Box::pin(cell.get_or_init_async(|| ready(3)));
        let storing = Waker::from(Arc::new(SetOnDrop(Arc::clone(&cell))));
        assert!(second.as_mut().poll(&mut Context::from_waker(&storing)).is_pending());
        // The queue now holds the only reference to the storing waker.
        drop(storing);
        if cancel {
            drop(second);
            assert_eq!(cell.get(), Some(&4));
        } else {
            let task = Task::new();
            assert!(task.poll(second.as_mut()).is_pending());
            assert_eq!(task.wakes(), 1);
            assert_eq!(task.poll(second.as_mut()), Poll::Ready(&4));
        }
        gate.set(true);
        assert_eq!(initializer.poll(first.as_mut()), Poll::Ready(&4));
    }
}

type BoxedCall = Pin<Box<dyn Future<Output = u32> + Send>>;

/// Drops another waiting call when woken.
struct DropOnWake(Mutex<Option<BoxedCall>>);

impl Wake for DropOnWake {
    #[expect(clippy::unwrap_used, reason = "a poisoned test lock must fail the test")]
    fn wake(self: Arc<Self>) {
        drop(self.0.lock().unwrap().take());
    }
}

#[test]
fn a_wake_that_drops_another_waiter_does_not_deadlock() {
    for complete in [true, false] {
        let cell = Arc::new(OnceLock::<_, Async>::new());
        let gate = Rc::new(Cell::new(false));
        let (initializer, dropped) = (Task::new(), Task::new());
        let mut first = Box::pin(cell.get_or_init_async(|| Gated::new(&gate, 1)));
        assert!(initializer.poll(first.as_mut()).is_pending());
        let dropping = Arc::new(DropOnWake(Mutex::new(None)));
        let waker = Waker::from(Arc::clone(&dropping));
        let mut second = pin!(cell.get_or_init_async(|| ready(2)));
        assert!(second.as_mut().poll(&mut Context::from_waker(&waker)).is_pending());
        let mut third: BoxedCall = Box::pin({
            let cell = Arc::clone(&cell);
            async move { *cell.get_or_init_async(|| ready(3)).await }
        });
        assert!(dropped.poll(third.as_mut()).is_pending());
        *dropping.0.lock().unwrap() = Some(third);
        if complete {
            gate.set(true);
            assert_eq!(initializer.poll(first.as_mut()), Poll::Ready(&1));
        } else {
            drop(first);
        }
        assert!(dropping.0.lock().unwrap().is_none());
        let expected = if complete { 1 } else { 2 };
        assert_eq!(second.as_mut().poll(&mut Context::from_waker(&waker)), Poll::Ready(&expected));
        assert_eq!((dropped.wakes(), dropped.references()), (0, 2));
    }
}

/// Polls `future` on this thread and parks between wakes, within the test deadline.
fn block_on<F: Future>(future: F) -> F::Output {
    struct Unpark(thread::Thread);

    impl Wake for Unpark {
        fn wake(self: Arc<Self>) {
            self.0.unpark();
        }
    }

    let waker = Waker::from(Arc::new(Unpark(thread::current())));
    let mut context = Context::from_waker(&waker);
    let mut future = pin!(future);
    let deadline = (!is_mutation_testing()).then(|| Instant::now() + DEADLINE);
    loop {
        if let Poll::Ready(output) = future.as_mut().poll(&mut context) {
            return output;
        }
        if let Some(deadline) = deadline {
            let remaining = deadline.saturating_duration_since(Instant::now());
            assert!(!remaining.is_zero(), "the future did not complete before the test deadline");
            thread::park_timeout(remaining);
        } else {
            thread::park();
        }
    }
}

#[test]
fn threads_that_retry_failed_initializers_share_one_stored_value() {
    const FAILURES: usize = 2;
    let workers = if cfg!(miri) { 3 } else { 8 };
    let cell = Arc::new(OnceLock::<_, Async>::new());
    let attempts = Arc::new(AtomicUsize::new(0));
    let start = Arc::new(Barrier::new(workers));
    let handles = (0..workers)
        .map(|worker| {
            let cell = Arc::clone(&cell);
            let attempts = Arc::clone(&attempts);
            let start = Arc::clone(&start);
            thread::spawn(move || {
                start.wait();
                loop {
                    let result = block_on(cell.get_or_try_init_async(|| {
                        let attempt = attempts.fetch_add(1, Ordering::Relaxed);
                        YieldOnce {
                            output: Some(if attempt < FAILURES { Err(attempt) } else { Ok(worker) }),
                            yielded: false,
                        }
                    }));
                    if let Ok(value) = result {
                        return *value;
                    }
                }
            })
        })
        .collect::<Vec<_>>();
    let mut values = Vec::with_capacity(workers);
    for handle in handles {
        values.push(join(handle));
    }
    assert!(values.iter().all(|value| *value == values[0]), "{values:?}");
    // Initializers run one at a time, and none runs after the value is stored.
    assert_eq!(attempts.load(Ordering::Relaxed), FAILURES + 1);
}

#[test]
fn a_blocking_call_returns_the_value_of_a_running_async_initializer() {
    let cell = Arc::new(OnceLock::<u32, Async>::new());
    let gate = Rc::new(Cell::new(false));
    let task = Task::new();
    let mut running = pin!(cell.get_or_init_async(|| Gated::new(&gate, 1)));
    assert!(task.poll(running.as_mut()).is_pending());
    // The blocking call waits in the turn queue, or it finds the stored value.
    let blocked = thread::spawn({
        let cell = Arc::clone(&cell);
        move || *cell.get_or_init(|| unreachable!("the running async initializer stores the value"))
    });
    gate.set(true);
    assert_eq!(task.poll(running.as_mut()), Poll::Ready(&1));
    assert_eq!(join(blocked), 1);
}

#[test]
fn a_blocking_call_runs_its_initializer_after_a_failed_async_one() {
    let cell = OnceLock::<u32, Async>::new();
    let task = Task::new();
    let mut failed = pin!(cell.get_or_try_init_async(|| ready(Err::<u32, ()>(()))));
    assert_eq!(task.poll(failed.as_mut()), Poll::Ready(Err(())));
    assert_eq!(cell.get_or_init(|| 5), &5);
    assert_eq!(cell.get_or_init(|| unreachable!("the cell holds a value")), &5);
}

#[test]
fn a_panicking_blocking_initializer_passes_the_turn_on() {
    let cell = OnceLock::<u32, Async>::new();
    catch_unwind(AssertUnwindSafe(|| cell.get_or_init(|| panic!("initializer panic")))).unwrap_err();
    // The panic ended the turn, so the next call runs its own initializer.
    let task = Task::new();
    let mut next = pin!(cell.get_or_init_async(|| ready(6)));
    assert_eq!(task.poll(next.as_mut()), Poll::Ready(&6));
}

#[test]
fn a_blocking_wait_returns_the_value_of_an_async_initializer() {
    let cell = Arc::new(OnceLock::<u32, Async>::new());
    let waiting = thread::spawn({
        let cell = Arc::clone(&cell);
        move || *cell.wait()
    });
    let task = Task::new();
    let mut initialize = pin!(cell.get_or_init_async(|| ready(4)));
    assert_eq!(task.poll(initialize.as_mut()), Poll::Ready(&4));
    assert_eq!(join(waiting), 4);
}

#[test]
fn initialization_futures_are_send_when_their_parts_are() {
    fn assert_send<T: Send>(_: &T) {}

    let cell = OnceLock::<String, Async>::new();
    let initialize = cell.get_or_init_async(|| async { String::from("ready") });
    assert_send(&initialize);
    let try_initialize = cell.get_or_try_init_async(|| async { Ok::<_, std::io::Error>(String::from("ready")) });
    assert_send(&try_initialize);
}

#[test]
fn owned_access_conversions_and_formatting() {
    let mut cell = const { OnceLock::<u32, Async>::new() };
    assert_eq!(cell.get_mut(), None);
    assert_eq!(cell.get(), None);
    assert_eq!(format!("{cell:?}"), "OnceLock(<uninit>)");
    assert_eq!(cell.clone(), OnceLock::<_, Async>::default());
    cell.set(7).unwrap();
    assert_eq!(cell.set(9), Err(9));
    *cell.get_mut().unwrap() = 8;
    assert_eq!(cell.get(), Some(&8));
    assert_eq!(format!("{cell:?}"), "OnceLock(8)");
    assert_eq!(cell.clone(), OnceLock::<_, Async>::from(8));
    assert_ne!(cell, OnceLock::<_, Async>::from(9));
    assert_ne!(cell, OnceLock::<_, Async>::new());
    assert_eq!(cell.take(), Some(8));
    assert_eq!(cell.take(), None);
    assert_eq!(cell.into_inner(), None);
    assert_eq!(OnceLock::<_, Async>::from(11).into_inner(), Some(11));
}

#[path = "support/edge_cases.rs"]
mod support;
#[path = "support/waker.rs"]
mod waker_support;
