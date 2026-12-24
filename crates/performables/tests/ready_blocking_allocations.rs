// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Ready blocking operations must not allocate waiter storage.

use std::task::{Context, Poll, Waker};
use std::time::Duration;

use alloc_tracker::{Allocator, Session};
use performables::sync as mode;
use performables::sync::barrier::Barrier;
use performables::sync::channel::{bounded, bounded_lazy, oneshot, unbounded, watch};
use performables::sync::condition::Condvar;
use performables::sync::notify::Notify;

#[global_allocator]
#[cfg(not(miri))]
static ALLOCATOR: Allocator<std::alloc::System> = Allocator::system();

#[test]
#[cfg_attr(
    miri,
    ignore = "measures native global-allocator traffic; native and cargo careful cover allocation counts, while sync_modes.rs covers notification behavior under Miri"
)]
fn notification_coalescing_and_ready_waits_do_not_allocate() {
    let sync = Notify::<mode::Sync>::new();
    let asynchronous = Notify::<mode::Async>::new();
    let measured = measure_allocations(|| {
        sync.notify_one();
        sync.notify_one();
        sync.wait();
        asynchronous.notify_one();
        let mut wait = std::pin::pin!(asynchronous.wait_async());
        let mut cx = std::task::Context::from_waker(std::task::Waker::noop());
        assert!(wait.as_mut().poll(&mut cx).is_ready());
        assert!(!sync.wait_timeout(Duration::ZERO));
    });
    assert_eq!(measured, ((), 0));
}

#[test]
#[cfg_attr(
    miri,
    ignore = "measures native global-allocator traffic; native and cargo careful cover allocation counts, while portable channel behavior tests run under Miri"
)]
fn closing_a_queue_wakes_its_waiting_receives_with_at_most_one_allocation() {
    let mut cx = std::task::Context::from_waker(std::task::Waker::noop());
    // One waiter wakes from inline storage, and more waiters share one exact allocation.
    for (waiters, allocations) in [(1, 0), (8, 1)] {
        let (sender, receiver) = unbounded::<u64>();
        let mut waits = (0..waiters).map(|_| Box::pin(receiver.recv_async())).collect::<Vec<_>>();
        for wait in &mut waits {
            assert!(wait.as_mut().poll(&mut cx).is_pending());
        }
        assert_eq!(measure_allocations(|| drop(sender)), ((), allocations));
    }
}

fn measure_allocations<T>(operation: impl FnOnce() -> T) -> (T, u64) {
    let (output, allocations, _bytes) = measure_heap(operation);
    (output, allocations)
}

#[expect(clippy::unwrap_used, reason = "a missing allocation measurement is a test harness failure")]
fn measure_heap<T>(operation: impl FnOnce() -> T) -> (T, u64, u64) {
    let session = Session::new().no_stdout().no_file();
    let measurement = session.operation("ready_blocking");
    let output = {
        let _span = measurement.measure_thread().iterations(1);
        operation()
    };
    let report = session.to_report();
    let statistics = report.operations().next().unwrap().1;
    (output, statistics.total_allocations_count(), statistics.total_bytes_allocated())
}

#[test]
#[cfg_attr(
    miri,
    ignore = "measures native global-allocator traffic; native and cargo careful cover allocation counts, while portable channel behavior tests run under Miri"
)]
fn lazy_bounded_queue_creation_reserves_no_buffer() {
    let (channel, allocations, bytes) = measure_heap(|| bounded_lazy::<u64>(1024));
    assert_eq!(allocations, 1);
    assert!(bytes <= 200, "a lazy bounded queue's shared state needs {bytes} bytes");
    drop(channel);
}

#[test]
#[cfg_attr(
    miri,
    ignore = "measures native global-allocator traffic; native and cargo careful cover allocation counts, while portable channel behavior tests run under Miri"
)]
fn warmed_queue_waits_reuse_their_slot_without_allocating() {
    let mut context = std::task::Context::from_waker(std::task::Waker::noop());
    let (sender, receiver) = bounded::<u64>(1);
    let mut cycle = |value: u64| {
        let mut receive = std::pin::pin!(receiver.recv_async());
        assert!(receive.as_mut().poll(&mut context).is_pending());
        sender.try_send(value).unwrap();
        assert_eq!(receive.as_mut().poll(&mut context), std::task::Poll::Ready(Ok(value)));
        sender.try_send(value).unwrap();
        let mut send = std::pin::pin!(sender.send_async(value + 1));
        assert!(send.as_mut().poll(&mut context).is_pending());
        assert_eq!(receiver.try_recv(), Ok(value));
        assert!(send.as_mut().poll(&mut context).is_ready());
        assert_eq!(receiver.try_recv(), Ok(value + 1));
    };
    cycle(0);
    let measured = measure_allocations(|| {
        for value in 1..1_000 {
            cycle(value);
        }
    });
    assert_eq!(measured, ((), 0));
}

#[test]
#[cfg_attr(
    miri,
    ignore = "measures native global-allocator traffic; native and cargo careful cover allocation counts, while portable channel behavior tests run under Miri"
)]
fn oneshot_round_trip_allocates_one_small_block() {
    let mut context = std::task::Context::from_waker(std::task::Waker::noop());
    let (result, allocations, bytes) = measure_heap(|| {
        let (sender, mut receiver) = oneshot::<u64>();
        assert!(std::pin::Pin::new(&mut receiver).poll(&mut context).is_pending());
        sender.send(7).unwrap();
        std::pin::Pin::new(&mut receiver).poll(&mut context)
    });
    assert_eq!(result, std::task::Poll::Ready(Ok(7)));
    assert_eq!(allocations, 1);
    assert!(bytes <= 64, "a oneshot allocation needs {bytes} bytes");
}

#[test]
#[cfg_attr(
    miri,
    ignore = "measures native global-allocator traffic; native and cargo careful cover allocation counts, while portable channel behavior tests run under Miri"
)]
fn warmed_blocking_timeouts_do_not_allocate() {
    let (_sender, receiver) = unbounded::<u64>();
    assert!(receiver.recv_timeout(Duration::from_millis(1)).unwrap_err().is_timeout());
    let queue = measure_allocations(|| receiver.recv_timeout(Duration::from_millis(1)).unwrap_err().is_timeout());
    let (_sender, oneshot_receiver) = oneshot::<u64>();
    let single = measure_allocations(|| oneshot_receiver.recv_timeout(Duration::from_millis(1)).unwrap_err().is_timeout());

    assert_eq!((queue, single), ((true, 0), (true, 0)));
}

#[test]
#[cfg_attr(
    miri,
    ignore = "measures native global-allocator traffic; native and cargo careful cover allocation counts, while portable channel behavior tests run under Miri"
)]
fn ready_queue_send_and_receive_do_not_allocate() {
    for (sender, receiver) in [bounded(1), bounded_lazy(1), unbounded()] {
        sender.try_send(0).unwrap();
        receiver.try_recv().unwrap();
        let measured = measure_allocations(|| (sender.send(7), receiver.recv()));

        assert_eq!(measured, ((Ok(()), Ok(7)), 0));
    }
}

#[test]
#[cfg_attr(
    miri,
    ignore = "measures native global-allocator traffic; native and cargo careful cover allocation counts, while portable channel behavior tests run under Miri"
)]
fn lazy_bounded_queue_allocates_its_buffer_on_the_first_send() {
    let (eager, lazy) = measure_allocations(|| (bounded::<u64>(1024), bounded_lazy::<u64>(1024))).0;
    let ((), eager_send) = measure_allocations(|| eager.0.try_send(7).unwrap());
    let ((), lazy_send) = measure_allocations(|| lazy.0.try_send(7).unwrap());

    assert_eq!((eager_send, lazy_send > 0), (0, true));
}

#[test]
#[cfg_attr(
    miri,
    ignore = "measures native global-allocator traffic; native and cargo careful cover allocation counts, while portable channel behavior tests run under Miri"
)]
fn eager_bounded_queue_takes_values_up_to_its_capacity_without_allocating() {
    let (sender, _receiver) = bounded::<u64>(5);

    let accepted = measure_allocations(|| (0..5).filter(|&value| sender.try_send(value).is_ok()).count());

    assert_eq!((accepted, sender.try_send(5).unwrap_err().is_full()), ((5, 0), true));
}

#[test]
#[cfg_attr(
    miri,
    ignore = "measures native global-allocator traffic; native and cargo careful cover allocation counts, while portable channel behavior tests run under Miri"
)]
fn polling_a_queue_again_reuses_its_registration() {
    let (sender, mut receiver) = bounded::<u64>(1);
    let mut cx = Context::from_waker(Waker::noop());
    // The first wait allocates the registration of the receiver.
    assert!(receiver.poll_recv(&mut cx).is_pending());
    sender.try_send(7).unwrap();

    let measured = measure_allocations(|| {
        let ready = receiver.poll_recv(&mut cx);
        let waiting = receiver.poll_recv(&mut cx).is_pending();
        let still_waiting = receiver.poll_recv(&mut cx).is_pending();
        (ready, waiting, still_waiting)
    });

    assert_eq!(measured, ((Poll::Ready(Ok(7)), true, true), 0));
}

#[test]
#[cfg_attr(
    miri,
    ignore = "measures native global-allocator traffic; native and cargo careful cover allocation counts, while portable channel behavior tests run under Miri"
)]
fn ready_queue_timeout_does_not_allocate_with_zero_or_overflowing_deadline() {
    let (sender, receiver) = bounded(1);
    sender.try_send(7).unwrap();
    let zero = measure_allocations(|| receiver.recv_timeout(Duration::ZERO));
    sender.try_send(11).unwrap();
    let overflow = measure_allocations(|| receiver.recv_timeout(Duration::MAX));

    assert_eq!((zero, overflow), ((Ok(7), 0), (Ok(11), 0)));
}

#[test]
#[cfg_attr(
    miri,
    ignore = "measures native global-allocator traffic; native and cargo careful cover allocation counts, while portable channel behavior tests run under Miri"
)]
fn ready_oneshot_receives_do_not_allocate() {
    let (sender, receiver) = oneshot();
    sender.send(7).unwrap();
    let (timed_sender, timed_receiver) = oneshot();
    timed_sender.send(11).unwrap();

    assert_eq!(
        (
            measure_allocations(|| receiver.recv()),
            measure_allocations(|| timed_receiver.recv_timeout(Duration::ZERO)),
        ),
        ((Ok(7), 0), (Ok(11), 0)),
    );
}

#[test]
#[cfg_attr(
    miri,
    ignore = "measures native global-allocator traffic; native and cargo careful cover allocation counts, while channel.rs covers watch behavior under Miri"
)]
fn ready_watch_change_and_closed_channels_do_not_allocate() {
    let (watch_sender, watch_receiver) = watch(0);
    watch_sender.send(7).unwrap();
    let changed = measure_allocations(|| watch_receiver.changed());
    drop(watch_sender);
    let closed_watch = measure_allocations(|| watch_receiver.changed().unwrap_err().is_closed());
    let (sender, receiver) = bounded::<u64>(1);
    assert!(receiver.close());
    let closed_queue = measure_allocations(|| {
        (
            sender.send(7).unwrap_err().is_closed(),
            receiver.recv().unwrap_err().is_closed(),
            receiver.recv_timeout(Duration::ZERO).unwrap_err().is_closed(),
        )
    });

    assert_eq!(
        (changed, closed_watch, closed_queue),
        ((Ok(()), 0), (true, 0), ((true, true, true), 0)),
    );
}

#[test]
#[cfg_attr(
    miri,
    ignore = "measures native global-allocator traffic; native and cargo careful cover allocation counts, while channel.rs covers watch behavior under Miri"
)]
fn warmed_watch_registration_and_cancellation_reuse_their_slot_without_allocating() {
    let (_sender, receiver) = watch(false);
    let mut context = std::task::Context::from_waker(std::task::Waker::noop());
    {
        let mut wait = std::pin::pin!(receiver.changed_async());
        assert!(wait.as_mut().poll(&mut context).is_pending());
    }
    let measured = measure_allocations(|| {
        for _ in 0..1_000 {
            let mut wait = std::pin::pin!(receiver.changed_async());
            assert!(wait.as_mut().poll(&mut context).is_pending());
        }
    });
    assert_eq!(measured, ((), 0));
}

#[test]
#[cfg_attr(
    miri,
    ignore = "measures native global-allocator traffic; native and cargo careful cover allocation counts, while sync_modes.rs covers barriers and condition variables under Miri"
)]
fn single_participant_barriers_and_empty_notifications_do_not_allocate() {
    let native = Barrier::<mode::Sync>::new(1);
    let asynchronous = Barrier::<mode::Async>::new(1);
    let condition = Condvar::<mode::Sync>::new();

    assert_eq!(
        measure_allocations(|| {
            condition.notify_one();
            condition.notify_all();
            (native.wait().is_leader(), asynchronous.wait().is_leader())
        }),
        ((true, true), 0),
    );
}

#[test]
fn portable_send_receive_and_close_script_runs_under_miri() {
    let (sender, receiver) = bounded(2);
    sender.try_send(3).unwrap();
    sender.try_send(5).unwrap();
    assert!(sender.try_send(8).unwrap_err().is_full());
    assert_eq!(receiver.try_recv(), Ok(3));
    assert_eq!(receiver.try_recv(), Ok(5));
    assert!(sender.close());
    assert!(receiver.try_recv().unwrap_err().is_closed());
}
