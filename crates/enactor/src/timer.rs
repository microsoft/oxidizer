// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Timers that send messages to their own actor.
//!
//! A [`Context`](crate::Context) starts a timer and sends it to the inbox of
//! its actor. The inbox keeps its timers in one map, ordered by deadline, and
//! waits on one [`Delay`] for the earliest deadline. It polls its timers in
//! `Inbox::recv`, after the control queue and before the mailbox. No timer
//! runs as a task of its own.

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

/// The most timer cancels that one poll of the timers reads.
///
/// Handles on other workers can cancel without end. Without a cap, one poll
/// could keep reading cancels and hold the worker of the actor.
const CANCELS_PER_POLL: usize = 64;

/// Cancels a timer of an actor.
///
/// [`Context::start_timer`](crate::Context::start_timer) and
/// [`Context::start_interval`](crate::Context::start_interval) return a
/// `TimerHandle`. A clone cancels the same timer.
///
/// If you drop the handle, the timer continues. Every timer ends when its actor
/// ends, so a timer cannot outlive its actor.
///
/// See [`Context::start_timer`](crate::Context::start_timer) and
/// [`cancel`](Self::cancel) for examples.
#[derive(Debug, Clone)]
pub struct TimerHandle {
    id: TimerId,
    cancels: UnboundedSender<TimerId>,
}

impl TimerHandle {
    /// Cancels the timer.
    ///
    /// If the actor's own handler cancels the timer, the actor gets no more
    /// messages from it. A call from another task queues a cancellation
    /// request. If the inbox already checked for cancellations, it can still
    /// select one more message from that timer after `cancel` returns.
    /// A second call has no effect.
    ///
    /// # Examples
    ///
    /// ```
    /// use std::time::Duration;
    ///
    /// use enactor::{Actor, Context, TimerHandle};
    ///
    /// enum Message {
    ///     Activity,
    ///     Idle,
    /// }
    ///
    /// /// Stops after 30 seconds without activity.
    /// struct Session {
    ///     idle: Option<TimerHandle>,
    /// }
    ///
    /// impl Session {
    ///     fn reset_idle_timer(&mut self, ctx: &Context<Message>) {
    ///         if let Some(idle) = self.idle.take() {
    ///             idle.cancel();
    ///         }
    ///         self.idle = Some(ctx.start_timer(Duration::from_secs(30), Message::Idle));
    ///     }
    /// }
    ///
    /// impl Actor for Session {
    ///     type Message = Message;
    ///
    ///     fn on_start(&mut self, ctx: &mut Context<Message>) {
    ///         self.reset_idle_timer(ctx);
    ///     }
    ///
    ///     async fn handle(&mut self, message: Message, ctx: &mut Context<Message>) {
    ///         match message {
    ///             Message::Activity => self.reset_idle_timer(ctx),
    ///             Message::Idle => ctx.stop(),
    ///         }
    ///     }
    /// }
    /// ```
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
    receivers: Option<TimerReceivers<M>>,
}

struct TimerReceivers<M> {
    started: UnboundedReceiver<Started<M>>,
    cancels: UnboundedReceiver<TimerId>,
}

impl<M: Message> TimerStarter<M> {
    pub(crate) fn new() -> Self {
        let (started_tx, started) = unbounded();
        let (cancels_tx, cancels) = unbounded();
        Self {
            started: started_tx,
            cancels: cancels_tx,
            // #[gamma::skip(literal.int_increment, tag = "equivalent", reason = "Ids only need to differ from each other, so any first id works.")]
            next_id: AtomicU64::new(0),
            receivers: Some(TimerReceivers { started, cancels }),
        }
    }

    /// The first call transfers both receivers to the inbox, including any queued starts and cancels.
    pub(crate) fn take_timers(&mut self, clock: &Clock) -> Option<Timers<M>> {
        let receivers = self.receivers.take()?;
        Some(Timers::new(clock.clone(), receivers))
    }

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
        // #[gamma::skip(literal.int_increment, tag = "equivalent", reason = "Any step above zero keeps the ids of one actor unique.")]
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        self.started
            .unbounded_send(Started { id, delay, timer })
            .expect("the starter or the inbox holds the receiver until the actor loop ends, and no handler runs after that");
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
    /// Whether cancels wait that the last call of `take_changes` did not read.
    /// The timers then give no message, because one of them can cancel the
    /// timer that is due.
    cancels_left: bool,
}

impl<M: Message> Timers<M> {
    fn new(clock: Clock, receivers: TimerReceivers<M>) -> Self {
        Self {
            clock,
            started: receivers.started,
            cancels: receivers.cancels,
            running: BTreeMap::new(),
            deadlines: HashMap::new(),
            restart: None,
            wake: None,
            // #[gamma::skip(literal.bool_flip, tag = "equivalent", reason = "The inbox calls take_changes, which sets this flag, before each poll_next, so the first value is never read.")]
            cancels_left: false,
        }
    }

    /// Returns the next message of a timer that is due.
    ///
    /// Call [`take_changes`](Self::take_changes) first in the same receive.
    pub(crate) fn poll_next(&mut self, cx: &mut TaskContext<'_>) -> Poll<M> {
        if self.cancels_left {
            return Poll::Pending;
        }

        let Some(earliest) = self.running.first_entry() else {
            // #[gamma::skip(stmt.delete_assign, tag = "equivalent", reason = "A delay kept for a timer that is gone only wakes the actor once more, and the next poll finds nothing due.")]
            self.wake = None;
            return Poll::Pending;
        };
        let (deadline, id) = *earliest.key();

        // A timer is due when the delay to its deadline ends. A deadline that
        // has passed gives a zero delay, which ends at once.
        // #[gamma::skip(cond.always_true, tag = "equivalent", reason = "A new delay for the same deadline ends at the same time as the one that it replaces.")]
        if self.wake.as_ref().is_some_and(|(wake_at, _)| *wake_at != deadline) {
            self.wake = None;
        }
        let (_, delay) = self.wake.get_or_insert_with(|| {
            let left = deadline.saturating_duration_since(self.clock.instant());
            (deadline, self.clock.delay(left))
        });
        ready!(delay.poll_unpin(cx));

        self.wake = None;
        let timer = earliest.remove();
        self.deadlines.remove(&id);
        Poll::Ready(self.fire(id, timer))
    }

    /// Adds the timers that started and removes the timers that were
    /// cancelled since the last receive.
    ///
    /// The inbox calls it once in each receive, before it picks the timers or
    /// the mailbox. So the delay of a new timer, and the next period of an
    /// interval, starts at that receive, even when the mailbox goes first. A
    /// delay is at least 1 millisecond, so such a timer is never due in the
    /// same receive.
    pub(crate) fn take_changes(&mut self, cx: &mut TaskContext<'_>) {
        // All timers that start in one receive share the same timestamp.
        let mut now = self.restart.take().map(|interval| {
            let now = self.clock.instant();
            self.schedule(now, interval);
            now
        });
        while let Poll::Ready(Some(started)) = self.started.poll_next_unpin(cx) {
            let now = *now.get_or_insert_with(|| self.clock.instant());
            self.schedule(now, started);
        }
        self.cancels_left = true;
        for _ in 0..CANCELS_PER_POLL {
            let Poll::Ready(Some(id)) = self.cancels.poll_next_unpin(cx) else {
                self.cancels_left = false;
                return;
            };
            if let Some(deadline) = self.deadlines.remove(&id) {
                self.running.remove(&(deadline, id));
            }
        }
        // The cancels left in the queue do not wake the actor again, so ask
        // for the next receive here.
        cx.waker().wake_by_ref();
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

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::sync::atomic::AtomicUsize;
    use std::task::{Wake, Waker};

    use tick::ClockControl;

    use super::*;

    /// Counts its wake-ups.
    #[derive(Default)]
    struct CountWakes(AtomicUsize);

    impl Wake for CountWakes {
        fn wake(self: Arc<Self>) {
            self.wake_by_ref();
        }

        fn wake_by_ref(self: &Arc<Self>) {
            self.0.fetch_add(1, Ordering::Relaxed);
        }
    }

    /// Polls the timers as one receive of the inbox does.
    fn receive(timers: &mut Timers<u32>, cx: &mut TaskContext<'_>) -> Poll<u32> {
        timers.take_changes(cx);
        timers.poll_next(cx)
    }

    #[test]
    fn first_receive_keeps_queued_starts_and_cancels() {
        let control = ClockControl::new();
        let mut starter = TimerStarter::new();
        let delay = Duration::from_millis(1);
        starter.start_once(delay, 1).cancel();
        starter.start_once(delay, 2);
        let mut timers = starter.take_timers(&control.to_clock()).unwrap();
        let mut cx = TaskContext::from_waker(Waker::noop());
        assert!(receive(&mut timers, &mut cx).is_pending());

        control.advance(delay);
        assert_eq!(receive(&mut timers, &mut cx), Poll::Ready(2));
        assert!(receive(&mut timers, &mut cx).is_pending());
    }

    #[test]
    fn a_timer_that_fired_leaves_no_entry() {
        let control = ClockControl::new();
        let mut starter = TimerStarter::new();
        let mut timers = starter.take_timers(&control.to_clock()).unwrap();
        let mut cx = TaskContext::from_waker(Waker::noop());
        let _timer = starter.start_once(Duration::from_millis(1), 7_u32);
        assert!(receive(&mut timers, &mut cx).is_pending());

        control.advance(Duration::from_millis(1));

        assert_eq!(
            (receive(&mut timers, &mut cx), timers.running.len(), timers.deadlines.len()),
            (Poll::Ready(7), 0, 0)
        );
    }

    /// Cancels another timer `cancels` times while a timer is due, then
    /// polls the timers twice. Returns both results and the wake-up count.
    fn poll_after_cancels(cancels: usize) -> (Poll<u32>, Poll<u32>, usize) {
        let control = ClockControl::new();
        let mut starter = TimerStarter::new();
        let mut timers = starter.take_timers(&control.to_clock()).unwrap();
        let counter = Arc::new(CountWakes::default());
        let waker = Waker::from(Arc::clone(&counter));
        let mut cx = TaskContext::from_waker(&waker);
        let other = starter.start_once(Duration::from_millis(1), 0_u32);
        let _due = starter.start_once(Duration::from_millis(1), 7_u32);
        assert!(receive(&mut timers, &mut cx).is_pending());
        for _ in 0..cancels {
            other.cancel();
        }
        control.advance(Duration::from_millis(1));
        let wakes_before = counter.0.load(Ordering::Relaxed);

        let first = receive(&mut timers, &mut cx);
        let second = receive(&mut timers, &mut cx);
        (first, second, counter.0.load(Ordering::Relaxed) - wakes_before)
    }

    #[test]
    fn a_poll_reads_63_cancels_and_gives_the_due_timer() {
        assert_eq!(poll_after_cancels(63), (Poll::Ready(7), Poll::Pending, 0));
    }

    #[test]
    fn a_poll_that_reads_64_cancels_waits_for_the_next_poll() {
        assert_eq!(poll_after_cancels(64), (Poll::Pending, Poll::Ready(7), 1));
    }
}
