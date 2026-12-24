// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Tests for manual future polling assertions.

use std::cell::Cell;
use std::collections::VecDeque;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::pin::Pin;
use std::rc::Rc;
use std::task::{Context, Poll};

use future_assert::{FutureTestExt, poll_once};

struct ScriptedFuture {
    steps: VecDeque<Poll<u32>>,
    polls: Rc<Cell<usize>>,
}

impl ScriptedFuture {
    fn new(steps: Vec<Poll<u32>>) -> Self {
        Self {
            steps: VecDeque::from(steps),
            polls: Rc::new(Cell::new(0)),
        }
    }

    fn with_poll_count(steps: Vec<Poll<u32>>) -> (Self, Rc<Cell<usize>>) {
        let future = Self::new(steps);
        let polls = Rc::clone(&future.polls);
        (future, polls)
    }
}

impl Future for ScriptedFuture {
    type Output = u32;

    fn poll(mut self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<u32> {
        self.polls.set(self.polls.get() + 1);
        self.steps
            .pop_front()
            .expect("ScriptedFuture polled after its script was exhausted")
    }
}

fn panic_payload(payload: &(dyn std::any::Any + Send)) -> &str {
    payload
        .downcast_ref::<&str>()
        .copied()
        .or_else(|| payload.downcast_ref::<String>().map(String::as_str))
        .expect("panic payload must be a string")
}

#[test]
fn poll_once_returns_ready_value() {
    let mut fut = ScriptedFuture::new(vec![Poll::Ready(5)]);
    assert_eq!(poll_once(&mut fut), Poll::Ready(5));
}

#[test]
fn poll_once_returns_pending_and_can_be_repeated() {
    let (mut fut, polls) = ScriptedFuture::with_poll_count(vec![Poll::Pending, Poll::Ready(5)]);
    assert_eq!(poll_once(&mut fut), Poll::Pending);
    assert_eq!(poll_once(&mut fut), Poll::Ready(5));
    assert_eq!(polls.get(), 2, "each call must poll the future exactly once");
}

#[test]
fn poll_once_accepts_a_pinned_async_block() {
    let mut fut = std::pin::pin!(async { 3_u32 });
    assert_eq!(poll_once(&mut fut), Poll::Ready(3));
}

#[test]
fn unwrap_ready_returns_value() {
    assert_eq!(ScriptedFuture::new(vec![Poll::Ready(42)]).unwrap_ready(), 42);
}

#[test]
fn unwrap_ready_polls_exactly_once() {
    let (fut, polls) = ScriptedFuture::with_poll_count(vec![Poll::Ready(42)]);
    assert_eq!(fut.unwrap_ready(), 42);
    assert_eq!(polls.get(), 1);
}

#[test]
fn unwrap_ready_works_on_non_unpin_future() {
    assert_eq!(async { 11_u32 }.unwrap_ready(), 11);
}

#[test]
fn unwrap_ready_panics_when_pending() {
    let (fut, polls) = ScriptedFuture::with_poll_count(vec![Poll::Pending]);

    _ = catch_unwind(AssertUnwindSafe(|| fut.unwrap_ready())).unwrap_err();
    assert_eq!(polls.get(), 1);
}

#[test]
fn unwrap_pending_passes_when_pending() {
    ScriptedFuture::new(vec![Poll::Pending]).unwrap_pending();
}

#[test]
fn unwrap_pending_polls_exactly_once() {
    let (fut, polls) = ScriptedFuture::with_poll_count(vec![Poll::Pending]);
    fut.unwrap_pending();
    assert_eq!(polls.get(), 1);
}

#[test]
fn unwrap_pending_panics_when_ready() {
    let (fut, polls) = ScriptedFuture::with_poll_count(vec![Poll::Ready(3)]);

    _ = catch_unwind(AssertUnwindSafe(|| fut.unwrap_pending())).unwrap_err();
    assert_eq!(polls.get(), 1);
}

#[test]
fn unwrap_ready_within_drives_to_completion() {
    let fut = ScriptedFuture::new(vec![Poll::Pending, Poll::Pending, Poll::Ready(7)]);
    assert_eq!(fut.unwrap_ready_within(10), 7);
}

#[test]
fn unwrap_ready_within_stops_polling_once_ready() {
    let (fut, polls) = ScriptedFuture::with_poll_count(vec![Poll::Pending, Poll::Pending, Poll::Ready(7)]);
    assert_eq!(fut.unwrap_ready_within(10), 7);
    assert_eq!(polls.get(), 3, "must stop at the first Ready, not exhaust max_polls");
}

#[test]
fn unwrap_ready_within_panics_when_poll_limit_is_exhausted() {
    let (fut, polls) = ScriptedFuture::with_poll_count(vec![Poll::Pending, Poll::Pending]);

    let payload = catch_unwind(AssertUnwindSafe(|| fut.unwrap_ready_within(2))).unwrap_err();
    assert!(panic_payload(payload.as_ref()).contains('2'));
    assert_eq!(polls.get(), 2);
}

#[test]
fn unwrap_ready_within_accepts_ready_on_last_poll() {
    let (fut, polls) = ScriptedFuture::with_poll_count(vec![Poll::Pending, Poll::Ready(7)]);
    assert_eq!(fut.unwrap_ready_within(2), 7);
    assert_eq!(polls.get(), 2);
}

#[test]
fn unwrap_ready_within_zero_polls_does_not_poll() {
    let (fut, polls) = ScriptedFuture::with_poll_count(vec![]);

    let payload = catch_unwind(AssertUnwindSafe(|| fut.unwrap_ready_within(0))).unwrap_err();
    assert!(panic_payload(payload.as_ref()).contains('0'));
    assert_eq!(polls.get(), 0);
}

#[test]
fn unwrap_ready_after_matches_schedule() {
    let fut = ScriptedFuture::new(vec![Poll::Pending, Poll::Pending, Poll::Ready(9)]);
    assert_eq!(fut.unwrap_ready_after(2), 9);
}

#[test]
fn unwrap_ready_after_polls_exactly_n_plus_one_times() {
    let (fut, polls) = ScriptedFuture::with_poll_count(vec![Poll::Pending, Poll::Pending, Poll::Ready(9)]);
    assert_eq!(fut.unwrap_ready_after(2), 9);
    assert_eq!(polls.get(), 3);
}

struct NotDebug(u32);

struct PendingOnce {
    polled: bool,
}

impl Future for PendingOnce {
    type Output = NotDebug;

    fn poll(mut self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<NotDebug> {
        if self.polled {
            Poll::Ready(NotDebug(4))
        } else {
            self.polled = true;
            Poll::Pending
        }
    }
}

#[test]
fn unwrap_ready_after_accepts_non_debug_output() {
    let value = PendingOnce { polled: false }.unwrap_ready_after(1);
    assert_eq!(value.0, 4);
}

#[test]
fn unwrap_ready_after_panics_when_early_ready() {
    let (fut, polls) = ScriptedFuture::with_poll_count(vec![Poll::Ready(1)]);

    _ = catch_unwind(AssertUnwindSafe(|| fut.unwrap_ready_after(2))).unwrap_err();
    assert_eq!(polls.get(), 1);
}

#[test]
fn unwrap_ready_after_panics_when_never_ready() {
    let (fut, polls) = ScriptedFuture::with_poll_count(vec![Poll::Pending, Poll::Pending]);

    _ = catch_unwind(AssertUnwindSafe(|| fut.unwrap_ready_after(1))).unwrap_err();
    assert_eq!(polls.get(), 2);
}

#[test]
fn unwrap_ready_after_zero_pending_polls_returns_immediately() {
    let (fut, polls) = ScriptedFuture::with_poll_count(vec![Poll::Ready(9)]);
    assert_eq!(fut.unwrap_ready_after(0), 9);
    assert_eq!(polls.get(), 1);
}

#[test]
fn unwrap_ready_after_panics_on_the_failing_poll() {
    let (fut, polls) = ScriptedFuture::with_poll_count(vec![Poll::Pending, Poll::Ready(7)]);

    _ = catch_unwind(AssertUnwindSafe(|| fut.unwrap_ready_after(3))).unwrap_err();
    assert_eq!(polls.get(), 2);
}

#[test]
fn unwrap_pending_for_passes() {
    ScriptedFuture::new(vec![Poll::Pending, Poll::Pending]).unwrap_pending_for(2);
}

#[test]
fn unwrap_pending_for_polls_exactly_n_times() {
    let (fut, polls) = ScriptedFuture::with_poll_count(vec![Poll::Pending, Poll::Pending]);
    fut.unwrap_pending_for(2);
    assert_eq!(polls.get(), 2);
}

#[test]
fn unwrap_pending_for_panics_on_ready() {
    let (fut, polls) = ScriptedFuture::with_poll_count(vec![Poll::Ready(0)]);

    _ = catch_unwind(AssertUnwindSafe(|| fut.unwrap_pending_for(1))).unwrap_err();
    assert_eq!(polls.get(), 1);
}

#[test]
fn unwrap_pending_for_panics_on_zero_polls() {
    let (fut, polls) = ScriptedFuture::with_poll_count(vec![]);

    _ = catch_unwind(AssertUnwindSafe(|| fut.unwrap_pending_for(0))).unwrap_err();
    assert_eq!(polls.get(), 0);
}

#[test]
fn unwrap_pending_for_panics_on_the_failing_poll() {
    let (fut, polls) = ScriptedFuture::with_poll_count(vec![Poll::Pending, Poll::Ready(7)]);

    _ = catch_unwind(AssertUnwindSafe(|| fut.unwrap_pending_for(3))).unwrap_err();
    assert_eq!(polls.get(), 2);
}

#[test]
fn assertions_accept_reusable_pinned_references() {
    let (fut, polls) = ScriptedFuture::with_poll_count(vec![Poll::Pending, Poll::Ready(7)]);
    let mut fut = std::pin::pin!(fut);
    fut.as_mut().unwrap_pending();
    assert_eq!(fut.as_mut().unwrap_ready(), 7);
    assert_eq!(polls.get(), 2);
}
