// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

#![expect(clippy::panic, reason = "bounded deadlines turn deadlocks and lost wakeups into test failures")]

//! Integration tests for executor-independent channels.

#[path = "support/waker.rs"]
mod waker_support;

use std::iter::from_fn;
use std::pin::{Pin, pin};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::task::{Context, Poll, Wake, Waker};
use std::time::{Duration, Instant};

use performables::sync::channel::{Receiver, Sender, bounded, bounded_lazy, oneshot, unbounded, watch};
#[cfg(feature = "seismograph")]
use seismograph::recorder::Configuration;
#[cfg(feature = "seismograph")]
use seismograph::recorder::event::EventKind;
use waker_support::clone_hook_waker;

#[cfg(miri)]
const TEST_DEADLINE: Duration = Duration::from_secs(120);
#[cfg(not(miri))]
const TEST_DEADLINE: Duration = Duration::from_secs(2);
#[cfg(miri)]
const THREAD_POLL_INTERVAL: Duration = Duration::from_millis(10);
#[cfg(not(miri))]
const THREAD_POLL_INTERVAL: Duration = Duration::from_millis(1);
#[cfg(miri)]
const CHANNEL_ITEMS_PER_PRODUCER: usize = 8;
#[cfg(not(miri))]
const CHANNEL_ITEMS_PER_PRODUCER: usize = 200;

#[derive(Default)]
struct WakeCounter(AtomicUsize);

impl Wake for WakeCounter {
    fn wake(self: Arc<Self>) {
        self.0.fetch_add(1, Ordering::Relaxed);
    }
}

struct ThreadWaker(std::thread::Thread);

impl Wake for ThreadWaker {
    fn wake(self: Arc<Self>) {
        self.0.unpark();
    }
}

fn test_waker(counter: &Arc<WakeCounter>) -> Waker {
    Waker::from(Arc::clone(counter))
}

fn block_on<F: Future>(future: F) -> F::Output {
    let deadline = Instant::now() + TEST_DEADLINE;
    let waker = Waker::from(Arc::new(ThreadWaker(std::thread::current())));
    let mut context = Context::from_waker(&waker);
    let mut future = pin!(future);
    loop {
        match future.as_mut().poll(&mut context) {
            Poll::Ready(output) => return output,
            Poll::Pending => {
                let remaining = deadline
                    .checked_duration_since(Instant::now())
                    .unwrap_or_else(|| panic!("future did not complete within the bounded test deadline"));
                std::thread::park_timeout(remaining);
                assert!(
                    Instant::now() < deadline,
                    "future did not receive a wake before the bounded test deadline"
                );
            }
        }
    }
}

fn join_with_timeout<T>(thread: std::thread::JoinHandle<T>) -> T {
    let deadline = Instant::now() + TEST_DEADLINE;
    while !thread.is_finished() {
        assert!(Instant::now() < deadline, "thread did not finish within the bounded test deadline");
        std::thread::sleep(THREAD_POLL_INTERVAL);
    }
    #[expect(clippy::unwrap_used, reason = "a thread panic should fail the test with its captured backtrace")]
    let result = thread.join().unwrap();
    result
}

#[test]
fn bounded_channel_applies_async_backpressure() {
    let (sender, receiver) = bounded(1);
    sender.try_send(1).unwrap();
    let counter = Arc::new(WakeCounter::default());
    let waker = test_waker(&counter);
    let mut context = Context::from_waker(&waker);
    let mut send = pin!(sender.send_async(2));

    assert!(send.as_mut().poll(&mut context).is_pending());
    assert_eq!(receiver.try_recv(), Ok(1));
    assert_eq!(counter.0.load(Ordering::Relaxed), 1);
    assert_eq!(send.as_mut().poll(&mut context), Poll::Ready(Ok(())));
    assert_eq!(receiver.try_recv(), Ok(2));
}

#[test]
#[should_panic(expected = "bounded channel capacity must be nonzero")]
fn bounded_channel_rejects_zero_capacity() {
    let _ = bounded::<usize>(0);
}

#[test]
fn bounded_channel_applies_blocking_backpressure() {
    let (sender, receiver) = bounded(1);
    sender.send(1).unwrap();
    let (started_sender, started_receiver) = std::sync::mpsc::channel();
    let thread = std::thread::spawn(move || {
        started_sender.send(()).unwrap();
        sender.send(2)
    });
    started_receiver.recv().unwrap();

    std::thread::sleep(Duration::from_millis(10));
    assert!(!thread.is_finished());
    assert_eq!(receiver.recv(), Ok(1));
    assert_eq!(join_with_timeout(thread), Ok(()));
    assert_eq!(receiver.recv(), Ok(2));
}

#[test]
fn queue_endpoints_report_state_and_format_errors() {
    let (sender, receiver) = bounded(2);
    assert_eq!(
        (
            sender.is_closed(),
            sender.len(),
            sender.is_empty(),
            sender.capacity(),
            receiver.is_closed(),
            receiver.len(),
            receiver.is_empty(),
            receiver.capacity(),
        ),
        (false, 0, true, Some(2), false, 0, true, Some(2)),
    );

    sender.try_send(1).unwrap();
    sender.try_send(2).unwrap();
    let full = sender.try_send(3).unwrap_err();
    assert_eq!(
        (
            full.to_string(),
            format!("{full:?}"),
            format!("{sender:?}"),
            format!("{receiver:?}"),
            sender.len(),
            sender.is_empty(),
            receiver.len(),
            receiver.is_empty(),
        ),
        (
            "channel has no available capacity".to_owned(),
            "Error { kind: Full, .. }".to_owned(),
            "Sender { len: 2, capacity: Some(2), closed: false, .. }".to_owned(),
            "Receiver { len: 2, capacity: Some(2), closed: false, .. }".to_owned(),
            2,
            false,
            2,
            false,
        ),
    );

    assert_eq!(receiver.try_recv(), Ok(1));
    assert_eq!(receiver.try_recv(), Ok(2));
    let empty = receiver.try_recv().unwrap_err();
    let timeout = receiver.recv_timeout(Duration::from_millis(1)).unwrap_err();
    drop(sender);
    let closed = receiver.try_recv().unwrap_err();

    assert_eq!(
        (empty.to_string(), timeout.to_string(), closed.to_string()),
        (
            "channel has no value available".to_owned(),
            "channel operation timed out".to_owned(),
            "channel is closed".to_owned(),
        ),
    );
}

#[test]
fn queue_receive_timeout_returns_buffered_values() {
    let (sender, receiver) = unbounded();
    sender.try_send(17).unwrap();

    assert_eq!(receiver.recv_timeout(Duration::MAX), Ok(17));
}

#[test]
fn zero_timeout_drains_closed_queues_before_reporting_close() {
    for bounded_queue in [false, true] {
        let (sender, receiver) = if bounded_queue { bounded(2) } else { unbounded() };
        sender.send(17).unwrap();
        sender.send(23).unwrap();
        assert!(sender.close());

        assert_eq!(receiver.recv_timeout(Duration::ZERO), Ok(17));
        assert_eq!(receiver.recv_timeout(Duration::ZERO), Ok(23));
        assert!(receiver.recv_timeout(Duration::ZERO).unwrap_err().is_closed());
        assert_eq!(sender.send(29).unwrap_err().into_value(), Some(29));
    }
}

#[test]
fn zero_timeout_does_not_consume_the_next_queue_value() {
    let (sender, receiver) = bounded(1);
    assert!(receiver.recv_timeout(Duration::ZERO).unwrap_err().is_timeout());
    sender.try_send(17).unwrap();

    assert_eq!(receiver.recv(), Ok(17));
}

#[test]
fn zero_timeout_preserves_ready_closed_and_cancelled_oneshots() {
    let (sender, receiver) = oneshot();
    sender.send(17).unwrap();
    assert_eq!(receiver.recv_timeout(Duration::ZERO), Ok(17));

    let (sender, receiver) = oneshot::<usize>();
    drop(sender);
    assert!(receiver.recv_timeout(Duration::ZERO).unwrap_err().is_closed());

    let (sender, receiver) = oneshot::<usize>();
    assert!(receiver.recv_timeout(Duration::ZERO).unwrap_err().is_timeout());
    assert_eq!(sender.send(23).unwrap_err().into_value(), Some(23));
}

#[test]
fn blocking_watch_change_observes_the_final_version_before_close() {
    let (sender, receiver) = watch(1);
    sender.send(2).unwrap();
    drop(sender);

    assert_eq!(receiver.changed(), Ok(()));
    assert_eq!(*receiver.borrow(), 2);
    assert!(receiver.changed().unwrap_err().is_closed());
}

#[test]
fn unbounded_channel_supports_multiple_producers_and_consumers() {
    let (sender, receiver) = unbounded();
    let producer_a = sender.clone();
    let producer_b = sender.clone();
    let consumer_a = receiver.clone();
    let consumer_b = receiver.clone();
    drop(receiver);

    let first_consumer = std::thread::spawn(move || {
        let mut values = Vec::new();
        while let Ok(value) = consumer_a.recv() {
            values.push(value);
        }
        values
    });
    let second_consumer = std::thread::spawn(move || {
        let mut values = Vec::new();
        while let Ok(value) = consumer_b.recv() {
            values.push(value);
        }
        values
    });
    let first_producer = std::thread::spawn(move || {
        for value in 0..CHANNEL_ITEMS_PER_PRODUCER {
            producer_a.send(value).unwrap();
        }
    });
    let second_producer = std::thread::spawn(move || {
        for value in CHANNEL_ITEMS_PER_PRODUCER..(2 * CHANNEL_ITEMS_PER_PRODUCER) {
            producer_b.send(value).unwrap();
        }
    });
    drop(sender);
    join_with_timeout(first_producer);
    join_with_timeout(second_producer);

    let values = join_with_timeout(first_consumer)
        .into_iter()
        .chain(join_with_timeout(second_consumer))
        .collect::<Vec<_>>();
    let expected_count = 2 * CHANNEL_ITEMS_PER_PRODUCER;
    let expected_sum = CHANNEL_ITEMS_PER_PRODUCER * (expected_count - 1);
    assert_eq!((values.len(), values.into_iter().sum::<usize>()), (expected_count, expected_sum));
}

#[test]
fn cancelled_queue_operations_do_not_consume_values_or_capacity() {
    let (sender, receiver) = bounded(1);
    sender.try_send(1).unwrap();
    let counter = Arc::new(WakeCounter::default());
    let waker = test_waker(&counter);
    let mut context = Context::from_waker(&waker);
    {
        let mut cancelled_send = pin!(sender.send_async(2));
        assert!(cancelled_send.as_mut().poll(&mut context).is_pending());
    }
    assert_eq!(receiver.try_recv(), Ok(1));
    assert!(receiver.try_recv().unwrap_err().is_empty());
    sender.try_send(3).unwrap();
    assert_eq!(receiver.try_recv(), Ok(3));

    {
        let mut cancelled_receive = pin!(receiver.recv_async());
        assert!(cancelled_receive.as_mut().poll(&mut context).is_pending());
    }
    sender.try_send(4).unwrap();
    assert_eq!(receiver.try_recv(), Ok(4));
}

#[test]
fn cancelling_a_selected_queue_waiter_hands_readiness_to_the_next_waiter() {
    let (sender, receiver) = bounded(1);
    let first_counter = Arc::new(WakeCounter::default());
    let first_waker = test_waker(&first_counter);
    let mut first_context = Context::from_waker(&first_waker);
    let second_counter = Arc::new(WakeCounter::default());
    let second_waker = test_waker(&second_counter);
    let mut second_context = Context::from_waker(&second_waker);
    let mut first = Box::pin(receiver.recv_async());
    let mut second = Box::pin(receiver.recv_async());
    assert!(first.as_mut().poll(&mut first_context).is_pending());
    assert!(second.as_mut().poll(&mut second_context).is_pending());

    sender.try_send(1).unwrap();
    assert_eq!(first_counter.0.load(Ordering::Relaxed), 1);
    drop(first);
    assert_eq!(second_counter.0.load(Ordering::Relaxed), 1);
    assert_eq!(second.as_mut().poll(&mut second_context), Poll::Ready(Ok(1)));

    sender.try_send(2).unwrap();
    let mut first = Box::pin(sender.send_async(3));
    let mut second = Box::pin(sender.send_async(4));
    assert!(first.as_mut().poll(&mut first_context).is_pending());
    assert!(second.as_mut().poll(&mut second_context).is_pending());
    assert_eq!(receiver.try_recv(), Ok(2));
    drop(first);
    assert_eq!(second.as_mut().poll(&mut second_context), Poll::Ready(Ok(())));
    assert_eq!(receiver.try_recv(), Ok(4));
}

#[test]
fn cancelling_a_queue_wait_releases_its_registered_waker() {
    let (_sender, receiver) = bounded::<usize>(1);
    let counter = Arc::new(WakeCounter::default());
    let weak = Arc::downgrade(&counter);
    {
        let waker = test_waker(&counter);
        let mut context = Context::from_waker(&waker);
        let mut receive = pin!(receiver.recv_async());
        assert!(receive.as_mut().poll(&mut context).is_pending());
    }
    drop(counter);

    assert!(weak.upgrade().is_none());
}

#[test]
fn poll_recv_returns_buffered_values_and_then_the_close() {
    let (sender, mut receiver) = bounded(2);
    let mut context = Context::from_waker(Waker::noop());
    sender.try_send(1).unwrap();
    assert!(sender.close());

    assert_eq!(receiver.poll_recv(&mut context), Poll::Ready(Ok(1)));
    let Poll::Ready(Err(error)) = receiver.poll_recv(&mut context) else {
        panic!("a closed and empty channel must end the receive");
    };
    assert!(error.is_closed());
}

#[test]
fn poll_recv_wakes_only_the_waker_of_the_latest_poll() {
    let (sender, mut receiver) = bounded(1);
    let first = Arc::new(WakeCounter::default());
    let second = Arc::new(WakeCounter::default());
    assert!(receiver.poll_recv(&mut Context::from_waker(&test_waker(&first))).is_pending());
    assert!(receiver.poll_recv(&mut Context::from_waker(&test_waker(&second))).is_pending());

    sender.try_send(7).unwrap();

    assert_eq!((first.0.load(Ordering::Relaxed), second.0.load(Ordering::Relaxed)), (0, 1));
    assert_eq!(receiver.poll_recv(&mut Context::from_waker(Waker::noop())), Poll::Ready(Ok(7)));
}

#[test]
fn poll_recv_waits_again_after_each_value() {
    let (sender, mut receiver) = unbounded();
    let counter = Arc::new(WakeCounter::default());
    let waker = test_waker(&counter);
    let mut context = Context::from_waker(&waker);

    for value in 0..3 {
        assert!(receiver.poll_recv(&mut context).is_pending());
        sender.try_send(value).unwrap();
        assert_eq!(receiver.poll_recv(&mut context), Poll::Ready(Ok(value)));
    }

    assert_eq!(counter.0.load(Ordering::Relaxed), 3);
}

#[test]
fn poll_recv_takes_a_value_that_arrives_while_it_registers() {
    let (sender, mut receiver) = bounded(1);
    // A registration clones the waker, and this clone sends a value.
    let waker = clone_hook_waker({
        let sender = sender.clone();
        move || sender.try_send(7).unwrap()
    });

    assert_eq!(receiver.poll_recv(&mut Context::from_waker(&waker)), Poll::Ready(Ok(7)));

    // The next wait still gets a wake-up.
    let counter = Arc::new(WakeCounter::default());
    let waker = test_waker(&counter);
    let mut context = Context::from_waker(&waker);
    assert!(receiver.poll_recv(&mut context).is_pending());
    sender.try_send(8).unwrap();
    assert_eq!(counter.0.load(Ordering::Relaxed), 1);
    assert_eq!(receiver.poll_recv(&mut context), Poll::Ready(Ok(8)));
}

/// A receiver that waits with a waker that counts its wake-ups.
struct Waiting {
    receiver: Receiver<u32>,
    counter: Arc<WakeCounter>,
    waker: Waker,
}

impl Waiting {
    /// Polls `receiver` with a new counting waker. The channel must be empty.
    fn start(mut receiver: Receiver<u32>) -> Self {
        let counter = Arc::new(WakeCounter::default());
        let waker = test_waker(&counter);
        assert!(receiver.poll_recv(&mut Context::from_waker(&waker)).is_pending());
        Self { receiver, counter, waker }
    }

    fn poll(&mut self) -> Poll<Result<u32, performables::Error>> {
        self.receiver.poll_recv(&mut Context::from_waker(&self.waker))
    }

    fn wakes(&self) -> usize {
        self.counter.0.load(Ordering::Relaxed)
    }
}

/// Returns the waiting receiver that a send woke, and then the other one.
///
/// The channel can wake either receiver, so the tests take their roles from
/// the wake-up instead of from the order in which the receivers started.
fn split_by_wake([first, second]: [Waiting; 2]) -> (Waiting, Waiting) {
    match (first.wakes(), second.wakes()) {
        (1, 0) => (first, second),
        (0, 1) => (second, first),
        wakes => panic!("a send must wake exactly one waiting receiver, but the wake counts are {wakes:?}"),
    }
}

#[test]
fn poll_recv_takes_back_its_registration_when_it_gets_a_value_without_a_wake_up() {
    let (sender, receiver) = bounded(2);
    let waiting = [Waiting::start(receiver.clone()), Waiting::start(receiver)];
    sender.try_send(1).unwrap();
    let (mut woken, mut other) = split_by_wake(waiting);

    // The receiver that was not woken takes the value, and stops waiting.
    assert_eq!(other.poll(), Poll::Ready(Ok(1)));
    assert!(woken.poll().is_pending());
    sender.try_send(2).unwrap();

    assert_eq!((woken.wakes(), other.wakes()), (2, 0));
    assert_eq!(woken.poll(), Poll::Ready(Ok(2)));
}

#[test]
fn dropping_a_receiver_passes_on_only_a_wake_up_that_it_did_not_use() {
    let (sender, receiver) = bounded(1);
    let waiting = [Waiting::start(receiver.clone()), Waiting::start(receiver)];
    sender.try_send(1).unwrap();
    let (woken, mut other) = split_by_wake(waiting);

    // The woken receiver drops without taking the value, so the other one wakes.
    drop(woken);
    assert_eq!(other.wakes(), 1);
    assert_eq!(other.poll(), Poll::Ready(Ok(1)));

    let waiting = [Waiting::start(other.receiver.clone()), Waiting::start(other.receiver)];
    sender.try_send(2).unwrap();
    let (mut woken, other) = split_by_wake(waiting);

    // The woken receiver takes the value before it drops, so the other one does not wake.
    assert_eq!(woken.poll(), Poll::Ready(Ok(2)));
    drop(woken);
    assert_eq!(other.wakes(), 0);
}

#[test]
fn poll_recv_with_a_new_waker_gets_a_value_that_another_thread_sends_meanwhile() {
    let (sender, receiver) = bounded(1);
    let mut waiting = Waiting::start(receiver);
    let new_counter = Arc::new(WakeCounter::default());
    // The end of the thread must not close the channel, because a close would
    // also wake the receiver.
    let _keep_open = sender.clone();
    let sending = std::thread::spawn(move || sender.try_send(7).unwrap());

    // The send can come before, during, or after this poll replaces the waker.
    let polled = waiting.receiver.poll_recv(&mut Context::from_waker(&test_waker(&new_counter)));
    join_with_timeout(sending);
    let wakes = (waiting.wakes(), new_counter.0.load(Ordering::Relaxed));

    match polled {
        Poll::Ready(value) => assert_eq!(value, Ok(7)),
        Poll::Pending => {
            // A send that took the old waker first also cleared the queued
            // flag, so the poll would have retried and returned the value. A
            // poll that waits therefore left the new waker in the queue, and
            // only the new waker gets the wake-up.
            assert_eq!(wakes, (0, 1), "(old waker wakes, new waker wakes)");
            assert_eq!(waiting.poll(), Poll::Ready(Ok(7)));
        }
    }
}

/// A waker that panics when its last handle drops.
struct PanicOnDrop;

#[expect(
    clippy::manual_noop_waker,
    reason = "the waker exists to panic when its last handle drops, which `Waker::noop` cannot do"
)]
impl Wake for PanicOnDrop {
    fn wake(self: Arc<Self>) {}
}

impl Drop for PanicOnDrop {
    fn drop(&mut self) {
        panic!("the waker panicked on drop");
    }
}

#[test]
fn dropping_the_final_receiver_closes_the_channel_when_its_waker_panics() {
    let (sender, mut receiver) = bounded::<u32>(1);
    let waker = Waker::from(Arc::new(PanicOnDrop));
    assert!(receiver.poll_recv(&mut Context::from_waker(&waker)).is_pending());
    // The registration now holds the last handle to the waker.
    drop(waker);

    let dropped = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(receiver)));

    assert!(dropped.is_err());
    assert!(sender.is_closed());
}

#[cfg(feature = "futures-sink")]
#[test]
fn dropping_the_final_receiver_wakes_senders_before_its_waker_panics() {
    use futures_sink::Sink;

    let (mut reserving_sender, mut receiver) = bounded::<u32>(1);
    let sender = reserving_sender.clone();
    let mut context = Context::from_waker(Waker::noop());
    assert!(Pin::new(&mut reserving_sender).poll_ready(&mut context).is_ready());

    let receive_waker = Waker::from(Arc::new(PanicOnDrop));
    assert!(receiver.poll_recv(&mut Context::from_waker(&receive_waker)).is_pending());
    drop(receive_waker);

    let counter = Arc::new(WakeCounter::default());
    let send_waker = test_waker(&counter);
    let mut send = pin!(sender.send_async(7));
    assert!(send.as_mut().poll(&mut Context::from_waker(&send_waker)).is_pending());

    assert!(std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(receiver))).is_err());
    assert_eq!(counter.0.load(Ordering::Relaxed), 1);
    assert!(matches!(send.as_mut().poll(&mut Context::from_waker(&send_waker)), Poll::Ready(Err(error)) if error.is_closed()));
}

#[test]
fn dropping_final_endpoints_wakes_blocked_queue_operations() {
    let (sender, receiver) = bounded::<usize>(1);
    let counter = Arc::new(WakeCounter::default());
    let waker = test_waker(&counter);
    let mut context = Context::from_waker(&waker);
    let mut receive = pin!(receiver.recv_async());
    assert!(receive.as_mut().poll(&mut context).is_pending());
    drop(sender);
    assert_eq!(counter.0.load(Ordering::Relaxed), 1);
    let Poll::Ready(Err(error)) = receive.as_mut().poll(&mut context) else {
        panic!("dropping the final sender must close a pending receive");
    };
    assert!(error.is_closed());

    let (sender, receiver) = bounded(1);
    sender.try_send(1).unwrap();
    let counter = Arc::new(WakeCounter::default());
    let waker = test_waker(&counter);
    let mut context = Context::from_waker(&waker);
    let mut send = pin!(sender.send_async(2));
    assert!(send.as_mut().poll(&mut context).is_pending());
    drop(receiver);
    assert_eq!(counter.0.load(Ordering::Relaxed), 1);
    let Poll::Ready(Err(error)) = send.as_mut().poll(&mut context) else {
        panic!("dropping the final receiver must close a pending send");
    };
    assert!(error.is_closed());
    assert_eq!(error.into_value(), Some(2));
}

#[test]
fn closing_queue_preserves_buffered_values_and_rejects_sends() {
    let (sender, receiver) = bounded(2);
    sender.try_send(1).unwrap();

    assert!(receiver.close());
    assert!(!receiver.close());
    assert_eq!(sender.try_send(2).unwrap_err().into_value(), Some(2));
    assert_eq!(receiver.recv(), Ok(1));
    assert!(receiver.recv().unwrap_err().is_closed());
}

#[test]
fn root_error_retains_borrowed_send_values_and_implements_standard_error() {
    let value = String::from("rejected");
    let (sender, receiver) = bounded(1);
    drop(receiver);

    let error: performables::Error<_> = sender.try_send(value.as_str()).unwrap_err();
    assert!(error.is_closed());
    let standard_error: &dyn std::error::Error = &error;
    assert_eq!(standard_error.to_string(), "channel is closed");
    assert_eq!(error.into_value(), Some("rejected"));
}

#[test]
fn sender_close_wakes_receivers_and_preserves_buffered_values() {
    let (sender, receiver) = bounded(2);
    sender.try_send(1).unwrap();
    assert!(sender.close());
    assert!(!sender.close());
    assert_eq!(receiver.recv(), Ok(1));
    assert!(receiver.recv().unwrap_err().is_closed());

    let (sender, receiver) = unbounded::<usize>();
    let counter = Arc::new(WakeCounter::default());
    let waker = test_waker(&counter);
    let mut context = Context::from_waker(&waker);
    let mut receive = pin!(receiver.recv_async());
    assert!(receive.as_mut().poll(&mut context).is_pending());
    assert!(sender.close());
    assert_eq!(counter.0.load(Ordering::Relaxed), 1);
    let Poll::Ready(Err(error)) = receive.as_mut().poll(&mut context) else {
        panic!("closing the sender must close a pending receive");
    };
    assert!(error.is_closed());
}

#[test]
fn queue_receive_timeout_distinguishes_timeout_and_close() {
    let (sender, receiver) = unbounded::<usize>();
    assert!(receiver.recv_timeout(Duration::from_millis(1)).unwrap_err().is_timeout());
    drop(sender);
    assert!(receiver.recv_timeout(Duration::from_secs(1)).unwrap_err().is_closed());
}

#[test]
fn oneshot_sends_once_and_reports_sender_drop() {
    let (sender, receiver) = oneshot();
    sender.send(17).unwrap();
    assert_eq!(block_on(receiver), Ok(17));

    let (sender, receiver) = oneshot::<usize>();
    let counter = Arc::new(WakeCounter::default());
    let waker = test_waker(&counter);
    let mut context = Context::from_waker(&waker);
    let mut receiver = pin!(receiver);
    assert!(receiver.as_mut().poll(&mut context).is_pending());
    drop(sender);
    assert_eq!(counter.0.load(Ordering::Relaxed), 1);
    let Poll::Ready(Err(error)) = receiver.as_mut().poll(&mut context) else {
        panic!("dropping the oneshot sender must close the receiver");
    };
    assert!(error.is_closed());

    let (sender, receiver) = oneshot();
    drop(receiver);
    assert_eq!(sender.send(23).unwrap_err().into_value(), Some(23));
}

#[test]
fn oneshot_supports_blocking_timeout_and_nonblocking_receives() {
    let (sender, receiver) = oneshot();
    sender.send(11).unwrap();
    assert_eq!(receiver.recv(), Ok(11));

    let (sender, receiver) = oneshot();
    sender.send(12).unwrap();
    assert_eq!(receiver.recv_timeout(Duration::MAX), Ok(12));

    let (_sender, mut receiver) = oneshot::<usize>();
    assert!(receiver.try_recv().unwrap_err().is_empty());
    assert!(receiver.recv_timeout(Duration::from_millis(1)).unwrap_err().is_timeout());

    let (sender, mut receiver) = oneshot::<usize>();
    drop(sender);
    assert!(receiver.try_recv().unwrap_err().is_closed());

    let (sender, receiver) = oneshot::<usize>();
    drop(sender);
    assert!(receiver.recv().unwrap_err().is_closed());

    let (sender, receiver) = oneshot::<usize>();
    drop(sender);
    assert!(receiver.recv_timeout(Duration::MAX).unwrap_err().is_closed());
}

#[test]
fn oneshot_reports_endpoint_state_and_cancels_registered_waiters() {
    let (sender, mut receiver) = oneshot();
    assert_eq!(
        (
            sender.is_closed(),
            receiver.is_closed(),
            format!("{sender:?}"),
            format!("{receiver:?}"),
        ),
        (
            false,
            false,
            "OneshotSender { closed: false, .. }".to_owned(),
            "OneshotReceiver { closed: false, .. }".to_owned(),
        ),
    );

    let counter = Arc::new(WakeCounter::default());
    let waker = test_waker(&counter);
    let mut context = Context::from_waker(&waker);
    assert!(Pin::new(&mut receiver).poll(&mut context).is_pending());
    sender.send(13).unwrap();
    assert_eq!(receiver.try_recv(), Ok(13));

    let (sender, mut receiver) = oneshot::<usize>();
    let counter = Arc::new(WakeCounter::default());
    let waker = test_waker(&counter);
    let mut context = Context::from_waker(&waker);
    assert!(Pin::new(&mut receiver).poll(&mut context).is_pending());
    drop(receiver);
    assert!(sender.is_closed());
}

#[test]
fn oneshot_observes_values_sent_during_waiter_registration() {
    let (sender, mut receiver) = oneshot();
    let waker = clone_hook_waker(move || sender.send(17).unwrap());
    let mut context = Context::from_waker(&waker);

    assert_eq!(Pin::new(&mut receiver).poll(&mut context), Poll::Ready(Ok(17)));
}

#[test]
fn watch_tracks_versions_per_receiver() {
    let (sender, first) = watch("initial");
    let second = first.clone();
    assert_eq!(*sender.borrow(), "initial");
    assert_eq!(first.has_changed(), Ok(false));
    assert_eq!(sender.send_replace("replaced"), "initial");
    sender.send_modify(|value| *value = "updated");
    assert_eq!(first.has_changed(), Ok(true));
    assert_eq!(second.has_changed(), Ok(true));

    assert_eq!(block_on(first.changed_async()), Ok(()));
    assert_eq!(*first.borrow(), "updated");
    assert_eq!(first.has_changed(), Ok(false));
    assert_eq!(*second.borrow_and_update(), "updated");
    assert_eq!(second.has_changed(), Ok(false));

    let subscribed = sender.subscribe();
    assert_eq!(subscribed.has_changed(), Ok(false));
    drop(sender);
    assert!(subscribed.changed().unwrap_err().is_closed());
}

#[test]
fn watch_reports_closed_endpoints_and_final_unmatched_values() {
    let (sender, receiver) = watch(1);
    let sender_clone = sender.clone();
    drop(sender);
    assert!(!receiver.is_closed());
    drop(sender_clone);

    assert!(receiver.is_closed());
    assert!(receiver.has_changed().unwrap_err().is_closed());
    assert!(block_on(receiver.wait_for_async(|value| *value == 2)).unwrap_err().is_closed());
    assert_eq!(format!("{receiver:?}"), "WatchReceiver { closed: true, changed: false, .. }");

    let (sender, receiver) = watch(1);
    drop(receiver);
    assert!(sender.is_closed());
    let error = sender.send(2).unwrap_err();
    assert_eq!(
        (error.into_value(), format!("{sender:?}")),
        (Some(2), "WatchSender { closed: true, .. }".to_owned()),
    );
}

#[test]
fn watch_reference_formats_the_borrowed_value() {
    let (sender, receiver) = watch(17);
    let sender_ref = sender.borrow();
    assert_eq!(
        (format!("{sender_ref:?}"), format!("{sender_ref}")),
        ("17".to_owned(), "17".to_owned())
    );
    drop(sender_ref);

    let receiver_ref = receiver.borrow();
    assert_eq!(
        (format!("{receiver_ref:?}"), format!("{receiver_ref}")),
        ("17".to_owned(), "17".to_owned())
    );
}

#[test]
fn watch_wait_for_observes_values_until_the_predicate_matches() {
    let (sender, receiver) = watch(1);
    let counter = Arc::new(WakeCounter::default());
    let waker = test_waker(&counter);
    let mut context = Context::from_waker(&waker);
    let mut wait = pin!(receiver.wait_for_async(|value| *value >= 3));
    assert!(wait.as_mut().poll(&mut context).is_pending());

    sender.send_replace(2);
    assert_eq!(counter.0.load(Ordering::Relaxed), 1);
    assert!(wait.as_mut().poll(&mut context).is_pending());
    sender.send_modify(|value| *value += 1);
    let Poll::Ready(Ok(value)) = wait.as_mut().poll(&mut context) else {
        panic!("the matching watch value must complete wait_for");
    };
    assert_eq!(*value, 3);
}

#[test]
fn dropping_final_watch_sender_wakes_changed() {
    let (sender, receiver) = watch(1);
    let counter = Arc::new(WakeCounter::default());
    let waker = test_waker(&counter);
    let mut context = Context::from_waker(&waker);
    let mut changed = pin!(receiver.changed_async());
    assert!(changed.as_mut().poll(&mut context).is_pending());

    drop(sender);
    assert_eq!(counter.0.load(Ordering::Relaxed), 1);
    let Poll::Ready(Err(error)) = changed.as_mut().poll(&mut context) else {
        panic!("dropping the final watch sender must close changed");
    };
    assert!(error.is_closed());
}

#[test]
fn watch_observes_updates_sent_during_waiter_registration() {
    let (sender, receiver) = watch(1);
    let waker = clone_hook_waker(move || sender.send(2).unwrap());
    let mut context = Context::from_waker(&waker);
    let mut changed = pin!(receiver.changed_async());

    assert_eq!(changed.as_mut().poll(&mut context), Poll::Ready(Ok(())));
    assert_eq!(*receiver.borrow(), 2);
}

#[test]
fn watch_blocking_change_wakes_for_updates() {
    let (sender, receiver) = watch(1);
    let waiter = std::thread::spawn(move || {
        receiver.changed().unwrap();
        *receiver.borrow()
    });

    sender.send(2).unwrap();
    assert_eq!(join_with_timeout(waiter), 2);
}

#[test]
fn channel_futures_are_send_for_send_values() {
    fn assert_send<T: Send>(_: T) {}

    let (sender, receiver) = bounded(1);
    assert_send(sender.send_async(1));
    assert_send(receiver.recv_async());

    let (sender, receiver) = oneshot::<usize>();
    assert_send(sender);
    assert_send(receiver);

    let (sender, receiver) = watch(1);
    assert_send(sender);
    assert_send(receiver.changed_async());
    assert_send(receiver.wait_for_async(|value| *value == 2));
}

#[test]
#[cfg(feature = "seismograph")]
fn channel_operations_share_runtime_telemetry_identity() {
    let thread_id = seismograph::recorder::thread_id();
    seismograph::recorder(
        Configuration::default()
            .general_events(seismograph::recorder::Policy::enabled().capture_backtraces(true))
            .event_capacity_per_thread(if cfg!(miri) {
                seismograph::recorder::EventBufferCapacity::new(64)
            } else {
                seismograph::recorder::EventBufferCapacity::default()
            }),
    );
    let _ = seismograph::snapshot(
        seismograph::snapshot::SnapshotOptions::default().event_buffers(seismograph::snapshot::EventBufferDisposition::Release),
    );

    // Keep the watch allocation live so recycled addresses cannot satisfy its telemetry assertions.
    let (watch_sender, watch_receiver) = watch(1);
    let (bounded_sender, bounded_receiver) = bounded(1);
    bounded_sender.try_send(1).unwrap();
    assert!(bounded_sender.try_send(2).is_err());
    assert_eq!(bounded_receiver.try_recv(), Ok(1));

    let (sender, receiver) = unbounded();
    sender.try_send(1).unwrap();
    sender.try_send(2).unwrap();
    sender.try_send(3).unwrap();
    assert_eq!(receiver.try_recv(), Ok(1));
    sender.try_send(4).unwrap();
    drop((bounded_sender, bounded_receiver, sender, receiver));

    watch_sender.send(2).unwrap();
    drop(watch_receiver);

    let encoded = seismograph::snapshot(seismograph::snapshot::SnapshotOptions::default()).unwrap();
    let snapshot = seismograph::snapshot::decode(encoded.as_bytes()).unwrap().events;
    let watch_id = snapshot
        .events
        .iter()
        .rev()
        .find(|event| event.thread_id == thread_id && event.kind == EventKind::ChannelSend)
        .and_then(seismograph::recorder::event::Event::object_id)
        .unwrap();
    assert_eq!(
        snapshot
            .events
            .iter()
            .filter(|event| event.thread_id == thread_id)
            .filter(|event| event.object_id() == Some(watch_id) && event.kind == EventKind::ChannelClose)
            .count(),
        1
    );
    let channel_ids = snapshot
        .events
        .iter()
        .filter(|event| event.thread_id == thread_id)
        .filter(|event| event.kind == EventKind::ChannelSend)
        .filter_map(seismograph::recorder::event::Event::object_id)
        .collect::<std::collections::HashSet<_>>();
    assert!(channel_ids.iter().any(|object_id| {
        snapshot
            .events
            .iter()
            .filter(|event| event.thread_id == thread_id)
            .filter(|event| event.object_id() == Some(*object_id))
            .any(|event| event.kind == EventKind::ChannelReceive)
            && snapshot
                .events
                .iter()
                .filter(|event| event.thread_id == thread_id)
                .filter(|event| event.object_id() == Some(*object_id))
                .any(|event| event.kind == EventKind::ChannelSendContention)
            && snapshot
                .events
                .iter()
                .filter(|event| event.thread_id == thread_id)
                .filter(|event| event.object_id() == Some(*object_id))
                .any(|event| event.kind == EventKind::ChannelClose)
    }));
    let watermark_object = snapshot
        .events
        .iter()
        .find(|event| event.thread_id == thread_id && event.kind == EventKind::ChannelHighWatermark && event.measurement() == Some(3))
        .unwrap()
        .object_id()
        .unwrap();
    assert_eq!(
        snapshot
            .events
            .iter()
            .filter(|event| event.thread_id == thread_id)
            .filter(|event| event.object_id() == Some(watermark_object) && event.kind == EventKind::ChannelHighWatermark)
            .filter_map(seismograph::recorder::event::Event::measurement)
            .collect::<Vec<_>>(),
        vec![1, 2, 3],
    );

    seismograph::recorder(Configuration::default());
    drop(watch_sender);
}

// The bounded-queue cases below cover the same behaviors as the array-channel
// tests of flume and crossbeam-channel. Each case runs for both bounded
// constructors, which differ only in when they allocate their buffer.

/// Creates a bounded queue with the given capacity.
type BoundedConstructor<T> = fn(usize) -> (Sender<T>, Receiver<T>);

/// Returns each bounded constructor with its name, for assertion messages.
fn bounded_constructors<T>() -> [(&'static str, BoundedConstructor<T>); 2] {
    [("bounded", bounded::<T>), ("bounded_lazy", bounded_lazy::<T>)]
}

#[test]
fn bounded_queues_report_capacity_and_length() {
    for (name, make) in bounded_constructors::<u32>() {
        for capacity in 1..10 {
            let (sender, receiver) = make(capacity);
            assert_eq!((sender.capacity(), receiver.capacity()), (Some(capacity), Some(capacity)), "{name}");
        }

        let (sender, receiver) = make(2);
        let mut lengths = vec![(sender.len(), receiver.is_empty())];
        sender.try_send(1).unwrap();
        lengths.push((sender.len(), receiver.is_empty()));
        sender.try_send(2).unwrap();
        lengths.push((sender.len(), receiver.is_empty()));
        assert!(sender.try_send(3).unwrap_err().is_full(), "{name}");
        receiver.try_recv().unwrap();
        lengths.push((sender.len(), receiver.is_empty()));

        assert_eq!(lengths, [(0, true), (1, false), (2, false), (1, false)], "{name}");
    }
}

#[test]
fn bounded_queues_keep_order_while_the_buffer_grows_and_wraps_around() {
    const CAPACITY: usize = 10;
    for (name, make) in bounded_constructors::<usize>() {
        let (sender, receiver) = make(CAPACITY);
        let mut values = 0..;
        let mut delivered = Vec::new();
        // Each round sends two values and receives one. The queue grows by one
        // value per round, while its start moves along the ring buffer.
        for round in 1..CAPACITY {
            for value in values.by_ref().take(2) {
                sender.try_send(value).unwrap();
            }
            delivered.push(receiver.try_recv().unwrap());
            assert_eq!(receiver.len(), round, "{name}");
        }
        sender.try_send(values.next().unwrap()).unwrap();
        assert!(sender.try_send(usize::MAX).unwrap_err().is_full(), "{name}");
        delivered.extend(from_fn(|| receiver.try_recv().ok()));

        assert_eq!(delivered, (0..values.next().unwrap()).collect::<Vec<_>>(), "{name}");
    }
}

#[test]
fn bounded_queues_hand_values_from_one_thread_to_another_in_order() {
    let count = 10 * CHANNEL_ITEMS_PER_PRODUCER;
    for (name, make) in bounded_constructors::<usize>() {
        let (sender, receiver) = make(3);
        let producer = std::thread::spawn(move || {
            for value in 0..count {
                sender.send(value).unwrap();
            }
        });
        let consumer = std::thread::spawn(move || from_fn(|| receiver.recv().ok()).collect::<Vec<_>>());

        join_with_timeout(producer);

        assert_eq!(join_with_timeout(consumer), (0..count).collect::<Vec<_>>(), "{name}");
    }
}

#[test]
fn bounded_queues_deliver_each_value_to_exactly_one_of_many_receivers() {
    const THREADS: usize = 4;
    for (name, make) in bounded_constructors::<usize>() {
        let (sender, receiver) = make(3);
        #[expect(clippy::needless_collect, reason = "every thread must start before the test joins any of them")]
        let producers: Vec<_> = (0..THREADS)
            .map(|producer| {
                let sender = sender.clone();
                // Each producer sends its own range, so every sent value is different.
                let first = producer * CHANNEL_ITEMS_PER_PRODUCER;
                std::thread::spawn(move || {
                    for value in first..first + CHANNEL_ITEMS_PER_PRODUCER {
                        sender.send(value).unwrap();
                    }
                })
            })
            .collect();
        let consumers: Vec<_> = (0..THREADS)
            .map(|_| {
                let receiver = receiver.clone();
                std::thread::spawn(move || from_fn(|| receiver.recv().ok()).collect::<Vec<_>>())
            })
            .collect();
        drop((sender, receiver));
        producers.into_iter().for_each(join_with_timeout);

        let mut deliveries = vec![0; THREADS * CHANNEL_ITEMS_PER_PRODUCER];
        for value in consumers.into_iter().flat_map(join_with_timeout) {
            deliveries[value] += 1;
        }

        assert_eq!(deliveries, vec![1; THREADS * CHANNEL_ITEMS_PER_PRODUCER], "{name}");
    }
}

/// Counts how many of its values were dropped.
struct DropCounter(Arc<AtomicUsize>);

impl Drop for DropCounter {
    fn drop(&mut self) {
        self.0.fetch_add(1, Ordering::SeqCst);
    }
}

#[test]
fn bounded_queues_drop_each_value_exactly_once() {
    for (name, make) in bounded_constructors::<DropCounter>() {
        for (handed_over, left_queued) in [
            (0, 0),
            (1, 0),
            (0, 50),
            (CHANNEL_ITEMS_PER_PRODUCER, 7),
            (CHANNEL_ITEMS_PER_PRODUCER, 50),
        ] {
            let drops = Arc::new(AtomicUsize::new(0));
            let (sender, receiver) = make(50);
            for _ in 0..handed_over {
                sender.try_send(DropCounter(Arc::clone(&drops))).unwrap();
                drop(receiver.try_recv().unwrap());
            }
            for _ in 0..left_queued {
                sender.try_send(DropCounter(Arc::clone(&drops))).unwrap();
            }
            assert_eq!(drops.load(Ordering::SeqCst), handed_over, "{name}");

            drop((sender, receiver));

            assert_eq!(drops.load(Ordering::SeqCst), handed_over + left_queued, "{name}");
        }
    }
}

#[test]
fn bounded_queue_with_one_place_per_thread_never_rejects_a_send() {
    const THREADS: usize = 4;
    for (name, make) in bounded_constructors::<u8>() {
        let (sender, receiver) = make(THREADS);
        // Each thread sends before it receives, so the queue never holds more
        // values than threads, and it is never empty when a thread receives.
        #[expect(clippy::needless_collect, reason = "every thread must start before the test joins any of them")]
        let threads: Vec<_> = (0..THREADS)
            .map(|_| {
                let (sender, receiver) = (sender.clone(), receiver.clone());
                std::thread::spawn(move || {
                    for _ in 0..CHANNEL_ITEMS_PER_PRODUCER {
                        sender.try_send(0).unwrap();
                        receiver.try_recv().unwrap();
                    }
                })
            })
            .collect();
        threads.into_iter().for_each(join_with_timeout);

        assert!(receiver.is_empty(), "{name}");
    }
}

#[test]
fn an_idle_channel_releases_its_buffer_when_no_value_arrived_since_the_previous_call() {
    let (sender, receiver) = bounded_lazy::<u32>(8);
    sender.try_send(1).unwrap();
    assert_eq!(receiver.try_recv(), Ok(1));
    assert!(!receiver.release_idle_buffer());
    assert!(sender.release_idle_buffer());
    // A channel without a buffer has nothing to free.
    assert!(!receiver.release_idle_buffer());

    // The channel gets room again as values queue up, and keeps its bound.
    for value in 0..8 {
        sender.try_send(value).unwrap();
    }
    assert!(sender.try_send(8).unwrap_err().is_full());
    for value in 0..8 {
        assert_eq!(receiver.try_recv(), Ok(value));
    }
}

#[test]
fn a_channel_that_holds_values_keeps_its_buffer() {
    let (sender, receiver) = unbounded::<u32>();
    sender.try_send(1).unwrap();
    sender.try_send(2).unwrap();
    assert!(!receiver.release_idle_buffer());
    assert!(!receiver.release_idle_buffer());
    assert_eq!((receiver.try_recv(), receiver.try_recv()), (Ok(1), Ok(2)));
}

#[test]
fn a_bounded_channel_that_never_received_a_value_releases_its_buffer() {
    let (sender, receiver) = bounded::<u32>(2);
    assert!(receiver.release_idle_buffer());
    sender.try_send(1).unwrap();
    sender.try_send(2).unwrap();
    assert!(sender.try_send(3).unwrap_err().is_full());
    assert_eq!((receiver.try_recv(), receiver.try_recv()), (Ok(1), Ok(2)));
}

#[test]
fn a_channel_of_zero_sized_values_has_no_buffer_to_release() {
    let (sender, receiver) = bounded::<()>(4);
    assert!(!receiver.release_idle_buffer());
    sender.try_send(()).unwrap();
    assert_eq!(receiver.try_recv(), Ok(()));
    assert!(!receiver.release_idle_buffer());
    assert!(!sender.release_idle_buffer());
}

#[test]
fn a_bounded_channel_is_full_until_a_receive_makes_room() {
    let (sender, receiver) = bounded::<u32>(2);
    sender.try_send(1).unwrap();
    assert!(!sender.is_full());
    sender.try_send(2).unwrap();
    assert!(sender.is_full());
    assert_eq!(receiver.try_recv(), Ok(1));
    assert!(!sender.is_full());

    let (sender, _receiver) = unbounded::<u32>();
    sender.try_send(1).unwrap();
    assert!(!sender.is_full());
}
