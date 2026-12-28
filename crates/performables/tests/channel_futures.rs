// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! `futures` stream and sink integration of queue channels.

use std::future::poll_fn;
use std::pin::{Pin, pin};
use std::sync::Arc;
use std::task::{Context, Poll, Wake, Waker};
use std::thread::{Thread, current, park_timeout, spawn};
use std::time::Instant;

use futures_core::Stream;
use futures_sink::Sink;
use performables::Error;
use performables::sync::channel::{Receiver, Sender, bounded, unbounded};
use support::{DEADLINE, Task, join};
use testing_aids::is_mutation_testing;

#[path = "support/edge_cases.rs"]
mod support;

fn next<T>(receiver: &mut Receiver<T>, task: &Task) -> Poll<Option<T>> {
    task.poll(pin!(poll_fn(|cx| Pin::new(&mut *receiver).poll_next(cx))))
}

fn ready<T>(sender: &mut Sender<T>, task: &Task) -> Poll<Result<(), Error>> {
    task.poll(pin!(poll_fn(|cx| Pin::new(&mut *sender).poll_ready(cx))))
}

fn noop() -> Context<'static> {
    Context::from_waker(Waker::noop())
}

#[test]
fn a_receiver_stream_yields_buffered_values_then_ends_after_close() {
    let (sender, mut receiver) = unbounded();
    sender.try_send(1).unwrap();
    sender.try_send(2).unwrap();
    drop(sender);
    let task = Task::new();

    assert_eq!(next(&mut receiver, &task), Poll::Ready(Some(1)));
    assert_eq!(next(&mut receiver, &task), Poll::Ready(Some(2)));
    assert_eq!(next(&mut receiver, &task), Poll::Ready(None));
    assert_eq!(next(&mut receiver, &task), Poll::Ready(None));
    assert_eq!(task.references(), 2);
}

#[test]
fn a_pending_stream_is_woken_by_a_send_and_releases_its_waker_with_the_receiver() {
    let (sender, mut receiver) = bounded(1);
    let task = Task::new();
    assert!(next(&mut receiver, &task).is_pending());
    assert!(next(&mut receiver, &task).is_pending());
    assert_eq!(task.references(), 3);
    sender.try_send(7).unwrap();
    assert_eq!(task.wakes(), 1);
    assert_eq!(next(&mut receiver, &task), Poll::Ready(Some(7)));
    assert!(next(&mut receiver, &task).is_pending());
    assert_eq!(task.references(), 3);
    drop(receiver);
    assert_eq!(task.references(), 2);
    assert!(sender.is_closed());
}

#[test]
fn a_dropped_stream_passes_its_notification_to_the_next_receiver() {
    let (sender, mut first) = bounded(1);
    let second = first.clone();
    let task = Task::new();
    assert!(Pin::new(&mut first).poll_next(&mut noop()).is_pending());
    let mut waiting = Box::pin(second.recv_async());
    assert!(task.poll(waiting.as_mut()).is_pending());
    sender.try_send(11).unwrap();
    assert_eq!(task.wakes(), 0);
    drop(first);
    assert_eq!(task.wakes(), 1);
    assert_eq!(task.poll(waiting.as_mut()), Poll::Ready(Ok(11)));
}

#[test]
fn a_stream_receives_values_sent_from_another_thread() {
    struct Unpark(Thread);
    impl Wake for Unpark {
        fn wake(self: Arc<Self>) {
            self.0.unpark();
        }
    }

    let count = if cfg!(miri) { 4 } else { 200 };
    let (sender, mut receiver) = bounded(2);
    let producer = spawn(move || {
        for value in 0..count {
            sender.send(value).unwrap();
        }
    });
    let waker = Waker::from(Arc::new(Unpark(current())));
    let mut cx = Context::from_waker(&waker);
    let deadline = Instant::now() + DEADLINE;
    let mut values = Vec::new();
    loop {
        match Pin::new(&mut receiver).poll_next(&mut cx) {
            Poll::Ready(Some(value)) => values.push(value),
            Poll::Ready(None) => break,
            Poll::Pending if is_mutation_testing() => std::thread::park(),
            Poll::Pending => {
                park_timeout(deadline.saturating_duration_since(Instant::now()));
                assert!(Instant::now() < deadline, "the stream must observe every send");
            }
        }
    }
    join(producer);
    assert_eq!(values, (0..count).collect::<Vec<_>>());
}

#[test]
fn a_sink_reserves_capacity_before_sending() {
    let (mut sender, receiver) = bounded(1);
    let other = sender.clone();
    assert_eq!(Pin::new(&mut sender).poll_ready(&mut noop()), Poll::Ready(Ok(())));
    assert_eq!(Pin::new(&mut sender).poll_ready(&mut noop()), Poll::Ready(Ok(())));
    assert!(other.try_send(3).unwrap_err().is_full());
    Pin::new(&mut sender).start_send(5).unwrap();
    assert_eq!(Pin::new(&mut sender).poll_flush(&mut noop()), Poll::Ready(Ok(())));
    assert_eq!(receiver.try_recv(), Ok(5));
    other.try_send(3).unwrap();
}

#[test]
fn a_full_sink_waits_for_a_receive() {
    let (mut sender, receiver) = bounded(1);
    sender.try_send(1).unwrap();
    let task = Task::new();
    assert!(ready(&mut sender, &task).is_pending());
    assert!(ready(&mut sender, &task).is_pending());
    assert_eq!(task.references(), 3);
    assert_eq!(receiver.try_recv(), Ok(1));
    assert_eq!(task.wakes(), 1);
    assert_eq!(ready(&mut sender, &task), Poll::Ready(Ok(())));
    assert_eq!(task.references(), 2);
    Pin::new(&mut sender).start_send(2).unwrap();
    assert_eq!(receiver.try_recv(), Ok(2));
}

#[test]
fn closing_or_dropping_a_sink_returns_its_reservation_to_waiting_senders() {
    for close in [true, false] {
        let (mut sink, receiver) = bounded(1);
        let other = sink.clone();
        assert_eq!(Pin::new(&mut sink).poll_ready(&mut noop()), Poll::Ready(Ok(())));
        let task = Task::new();
        let mut waiting = Box::pin(other.send_async(9));
        assert!(task.poll(waiting.as_mut()).is_pending());
        if close {
            assert_eq!(Pin::new(&mut sink).poll_close(&mut noop()), Poll::Ready(Ok(())));
        } else {
            drop(sink);
        }
        assert_eq!(task.wakes(), 1);
        assert_eq!(task.poll(waiting.as_mut()), Poll::Ready(Ok(())));
        assert_eq!(receiver.try_recv(), Ok(9));
    }
}

#[test]
fn a_released_sink_reservation_lets_other_senders_try_again() {
    for close in [true, false] {
        let (mut sink, receiver) = bounded(1);
        let other = sink.clone();
        assert_eq!(Pin::new(&mut sink).poll_ready(&mut noop()), Poll::Ready(Ok(())));
        assert!(other.try_send(1).unwrap_err().is_full());
        if close {
            assert_eq!(Pin::new(&mut sink).poll_close(&mut noop()), Poll::Ready(Ok(())));
        } else {
            drop(sink);
        }
        other.try_send(2).unwrap();
        assert_eq!(receiver.try_recv(), Ok(2));
    }
}

#[test]
fn a_cancelled_sink_wait_releases_its_waker_and_passes_on_capacity() {
    let (mut sink, receiver) = bounded(1);
    sink.try_send(1).unwrap();
    let other = sink.clone();
    let sink_task = Task::new();
    let task = Task::new();
    assert!(ready(&mut sink, &sink_task).is_pending());
    let mut waiting = Box::pin(other.send_async(2));
    assert!(task.poll(waiting.as_mut()).is_pending());
    assert_eq!(receiver.try_recv(), Ok(1));
    assert_eq!((sink_task.wakes(), task.wakes()), (1, 0));
    drop(sink);
    assert_eq!((sink_task.references(), task.wakes()), (2, 1));
    assert_eq!(task.poll(waiting.as_mut()), Poll::Ready(Ok(())));
}

#[test]
fn a_sink_reports_closed_channels_and_unreserved_full_queues() {
    let (mut sender, receiver) = bounded(1);
    sender.try_send(1).unwrap();
    assert!(Pin::new(&mut sender).start_send(2).unwrap_err().is_full());
    drop(receiver);
    assert!(matches!(Pin::new(&mut sender).poll_ready(&mut noop()), Poll::Ready(Err(error)) if error.is_closed()));
    assert!(Pin::new(&mut sender).start_send(3).unwrap_err().is_closed());

    let (mut sender, receiver) = bounded(2);
    assert_eq!(Pin::new(&mut sender).poll_ready(&mut noop()), Poll::Ready(Ok(())));
    assert!(receiver.close());
    assert!(Pin::new(&mut sender).start_send(4).unwrap_err().is_closed());
}

#[test]
fn closing_the_only_sink_ends_the_stream_while_the_sender_lives() {
    let (mut sink, mut receiver) = bounded(1);
    assert_eq!(Pin::new(&mut sink).poll_ready(&mut noop()), Poll::Ready(Ok(())));
    Pin::new(&mut sink).start_send(1).unwrap();
    assert_eq!(Pin::new(&mut sink).poll_close(&mut noop()), Poll::Ready(Ok(())));
    assert!(sink.is_closed());
    assert!(receiver.is_closed());
    let task = Task::new();
    assert_eq!(next(&mut receiver, &task), Poll::Ready(Some(1)));
    assert_eq!(next(&mut receiver, &task), Poll::Ready(None));
    drop(sink);
}

#[test]
fn closing_a_sink_disconnects_it_and_its_later_clones_but_not_other_senders() {
    let (mut closed, mut receiver) = unbounded();
    let mut open = closed.clone();
    assert_eq!(Pin::new(&mut closed).poll_close(&mut noop()), Poll::Ready(Ok(())));
    assert_eq!(Pin::new(&mut closed).poll_close(&mut noop()), Poll::Ready(Ok(())));
    let mut clone = closed.clone();
    for sender in [&mut closed, &mut clone] {
        assert!(sender.is_closed());
        assert!(sender.try_send(1).unwrap_err().is_closed());
        assert!(sender.send(2).unwrap_err().is_closed());
        assert!(matches!(pin!(sender.send_async(3)).poll(&mut noop()), Poll::Ready(Err(error)) if error.is_closed()));
        assert!(matches!(Pin::new(&mut *sender).poll_ready(&mut noop()), Poll::Ready(Err(error)) if error.is_closed()));
        assert!(Pin::new(&mut *sender).start_send(4).unwrap_err().is_closed());
    }
    drop(clone);
    drop(closed);
    assert!(!open.is_closed());
    assert!(!receiver.is_closed());
    open.try_send(5).unwrap();
    let task = Task::new();
    assert_eq!(next(&mut receiver, &task), Poll::Ready(Some(5)));
    assert!(next(&mut receiver, &task).is_pending());
    assert_eq!(Pin::new(&mut open).poll_close(&mut noop()), Poll::Ready(Ok(())));
    assert_eq!(task.wakes(), 1);
    assert_eq!(next(&mut receiver, &task), Poll::Ready(None));
}

#[test]
fn a_reserved_sink_reports_a_closure_that_came_after_its_reservation() {
    let (mut sender, receiver) = bounded(1);
    assert_eq!(Pin::new(&mut sender).poll_ready(&mut noop()), Poll::Ready(Ok(())));
    drop(receiver);
    assert!(matches!(Pin::new(&mut sender).poll_ready(&mut noop()), Poll::Ready(Err(error)) if error.is_closed()));
    assert!(Pin::new(&mut sender).start_send(1).unwrap_err().is_closed());
}

#[test]
fn an_unbounded_sink_is_ready_until_the_channel_closes() {
    let (mut sender, mut receiver) = unbounded();
    for value in 0..3 {
        assert_eq!(Pin::new(&mut sender).poll_ready(&mut noop()), Poll::Ready(Ok(())));
        Pin::new(&mut sender).start_send(value).unwrap();
    }
    for value in 0..3 {
        assert_eq!(Pin::new(&mut receiver).poll_next(&mut noop()), Poll::Ready(Some(value)));
    }
    drop(receiver);
    assert!(matches!(Pin::new(&mut sender).poll_ready(&mut noop()), Poll::Ready(Err(error)) if error.is_closed()));
}
