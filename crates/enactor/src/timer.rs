// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Timers that send messages to their own actor.
//!
//! A [`Context`](crate::Context) starts a timer and sends it to the inbox of
//! its actor. The inbox keeps its timers in one map, ordered by deadline, and
//! waits on one [`Delay`] for the earliest deadline. It polls its timers in
//! [`Inbox::recv`](crate::Inbox::recv), after the control queue and before the
//! mailbox. No timer runs as a task of its own.

use std::collections::{BTreeMap, HashMap};
use std::sync::atomic::{AtomicU64, Ordering};
use std::task::{Context as TaskContext, Poll, ready};
use std::time::{Duration, Instant};

use futures::channel::mpsc::{UnboundedReceiver, UnboundedSender, unbounded};
use futures::{FutureExt, StreamExt};
use tick::{Clock, Delay};

use crate::Message;

/// Identifies one timer of an actor.
type TimerId = u64;

/// Cancels a timer of an actor.
///
/// [`Context::start_timer`](crate::Context::start_timer) and
/// [`Context::start_interval`](crate::Context::start_interval) return a
/// `TimerHandle`. A clone cancels the same timer.
///
/// If you drop the handle, the timer continues. Every timer ends when its actor
/// ends, so a timer cannot outlive its actor.
///
/// See [`Context::start_timer`](crate::Context::start_timer) for an example.
#[derive(Debug, Clone)]
pub struct TimerHandle {
    id: TimerId,
    cancels: UnboundedSender<TimerId>,
}

impl TimerHandle {
    /// Cancels the timer.
    ///
    /// If a handler of the actor cancels the timer, the actor gets no more
    /// messages from it. If another task cancels the timer, the actor can still
    /// get one message that it took before the cancel. A second call does
    /// nothing.
    pub fn cancel(&self) {
        // The send fails only when the actor has ended, and its timers with it.
        let _ = self.cancels.unbounded_send(self.id);
    }
}

/// What a timer sends.
enum Timer<M> {
    /// One message, once.
    Once(M),
    /// A new message every period.
    Every {
        period: Duration,
        make_message: Box<dyn FnMut() -> M + Send>,
    },
}

/// A timer whose delay starts at the next poll of its inbox.
struct Started<M> {
    id: TimerId,
    delay: Duration,
    timer: Timer<M>,
}

/// Starts timers for one actor. The context of the actor holds it.
pub(crate) struct TimerStarter<M: Message> {
    started: UnboundedSender<Started<M>>,
    cancels: UnboundedSender<TimerId>,
    next_id: AtomicU64,
}

impl<M: Message> TimerStarter<M> {
    /// Starts a timer that sends `message` once, after `delay`.
    pub(crate) fn start_once(&self, delay: Duration, message: M) -> TimerHandle {
        self.start(delay, Timer::Once(message))
    }

    /// Starts a timer that sends a message from `make_message` every `period`.
    pub(crate) fn start_every(&self, period: Duration, make_message: impl FnMut() -> M + Send + 'static) -> TimerHandle {
        let make_message = Box::new(make_message);
        self.start(period, Timer::Every { period, make_message })
    }

    fn start(&self, delay: Duration, timer: Timer<M>) -> TimerHandle {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        self.started
            .unbounded_send(Started { id, delay, timer })
            .expect("the inbox holds the receiver of started timers until the actor loop ends, and no handler runs after that");
        TimerHandle {
            id,
            cancels: self.cancels.clone(),
        }
    }
}

/// The timers of one actor. Its inbox holds them.
pub(crate) struct Timers<M: Message> {
    clock: Clock,
    started: UnboundedReceiver<Started<M>>,
    cancels: UnboundedReceiver<TimerId>,
    /// The running timers, ordered by deadline, then by start order.
    running: BTreeMap<(Instant, TimerId), Timer<M>>,
    /// The deadline of each running timer, to find the timer when it is cancelled.
    deadlines: HashMap<TimerId, Instant>,
    /// An interval that just sent a message. Its next period starts at the next poll.
    restart: Option<Started<M>>,
    /// Wakes the actor at the earliest deadline.
    wake: Option<(Instant, Delay)>,
}

impl<M: Message> Timers<M> {
    /// Creates an empty set of timers that `clock` measures, and its starter.
    pub(crate) fn new(clock: Clock) -> (Self, TimerStarter<M>) {
        let (started_tx, started) = unbounded();
        let (cancels_tx, cancels) = unbounded();
        let timers = Self {
            clock,
            started,
            cancels,
            running: BTreeMap::new(),
            deadlines: HashMap::new(),
            restart: None,
            wake: None,
        };
        let starts = TimerStarter {
            started: started_tx,
            cancels: cancels_tx,
            next_id: AtomicU64::new(0),
        };
        (timers, starts)
    }

    /// Returns the next message of a timer that is due.
    ///
    /// The delay of a new timer, and the next period of an interval, starts
    /// here. A delay is at least 1 millisecond, so such a timer is never due in
    /// the same poll, and the inbox reads its mailbox first.
    pub(crate) fn poll_next(&mut self, cx: &mut TaskContext<'_>) -> Poll<M> {
        self.take_changes(cx);

        loop {
            let Some(earliest) = self.running.first_entry() else {
                self.wake = None;
                return Poll::Pending;
            };
            let (deadline, id) = *earliest.key();
            let now = self.clock.instant();
            if deadline <= now {
                let timer = earliest.remove();
                self.deadlines.remove(&id);
                return Poll::Ready(self.fire(id, timer));
            }

            if self.wake.as_ref().is_some_and(|(wake_at, _)| *wake_at != deadline) {
                self.wake = None;
            }
            let (_, delay) = self.wake.get_or_insert_with(|| (deadline, self.clock.delay(deadline - now)));
            ready!(delay.poll_unpin(cx));
            self.wake = None;
        }
    }

    /// Adds the timers that started and removes the timers that were
    /// cancelled since the last poll.
    fn take_changes(&mut self, cx: &mut TaskContext<'_>) {
        let now = self.clock.instant();
        if let Some(interval) = self.restart.take() {
            self.schedule(now, interval);
        }
        while let Poll::Ready(Some(started)) = self.started.poll_next_unpin(cx) {
            self.schedule(now, started);
        }
        while let Poll::Ready(Some(id)) = self.cancels.poll_next_unpin(cx) {
            if let Some(deadline) = self.deadlines.remove(&id) {
                self.running.remove(&(deadline, id));
            }
        }
    }

    fn schedule(&mut self, now: Instant, Started { id, delay, timer }: Started<M>) {
        // A deadline past the range of `Instant` never comes.
        if let Some(deadline) = now.checked_add(delay) {
            self.running.insert((deadline, id), timer);
            self.deadlines.insert(id, deadline);
        }
    }

    fn fire(&mut self, id: TimerId, timer: Timer<M>) -> M {
        match timer {
            Timer::Once(message) => message,
            Timer::Every { period, mut make_message } => {
                let message = make_message();
                let timer = Timer::Every { period, make_message };
                self.restart = Some(Started { id, delay: period, timer });
                message
            }
        }
    }
}
