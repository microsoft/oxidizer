// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Actor mailboxes and lifecycle control.
//!
//! An [`Inbox`] combines actor messages with a control queue so stop and drain
//! requests can be applied before more messages are delivered.

pub(crate) mod channel;
pub(crate) mod control;
mod delivery;
mod state;

use std::cell::Cell;
use std::fmt;
use std::future::poll_fn;
use std::task::{Context as TaskContext, Poll, ready};

use tick::Clock;

pub(crate) use self::channel::{Receiver, SendError, Sender, TryRecvKind, TrySendError};
pub(crate) use self::control::{Control, Signal};
use self::delivery::Delivery;
pub(crate) use self::delivery::MessageStream;
use self::state::State;
use crate::exit::LoopExit;
use crate::timer::{TimerStarter, Timers};
use crate::{Message, RecvError, TryRecvError};

/// Number of [`Inbox::recv`] calls between two cooperative yields.
///
/// Arty moves to the next task on a worker only when the current poll returns.
/// A mailbox or stream that always has a message ready, with a handler that
/// never waits, would keep the actor inside one poll forever. Other tasks on the
/// worker, including a caller that wants to stop the actor, would never run.
/// One yield per 64 messages lets them run, and costs one extra wake-up for 64
/// handled messages.
const MESSAGES_PER_YIELD: u8 = 64;

/// The most stop and drain requests that one receive reads.
///
/// Handles on other workers can add requests without end. Without a cap, one
/// receive could keep reading them and hold its worker. The requests after the
/// cap wait for the next receive, which reads them in order, so a stop behind
/// many drains still takes effect after a few receives. Every request moves
/// the inbox to draining or stopped, so a receive that reaches the cap goes on
/// to deliver a message or to end the actor. It never waits with requests
/// left unread.
const REQUESTS_PER_RECEIVE: u8 = 64;

/// Lets the other ready tasks on this worker run once before this task continues.
async fn yield_now() {
    let mut yielded = false;
    poll_fn(|cx| {
        // #[gamma::skip(cond.always_false, tag = "timeout", reason = "The yield never completes, so every actor stops at its 65th receive and each test that waits for it hangs.")]
        if yielded {
            Poll::Ready(())
        } else {
            // #[gamma::skip(stmt.delete_assign, tag = "timeout", reason = "The yield never completes, so every actor stops at its 65th receive and each test that waits for it hangs.")]
            yielded = true;
            cx.waker().wake_by_ref();
            Poll::Pending
        }
    })
    .await;
}

/// The mailbox of one actor, which a receive-loop actor reads.
///
/// Messages and stop or drain requests arrive on separate queues, so a stop or
/// a drain takes effect before the next message. A message from a timer of
/// the actor arrives before mailbox messages, but after a timer message, a
/// mailbox message that waits goes first. An actor that implements
/// [`Actor`](crate::Actor) never sees its inbox. A receive-loop actor gets
/// `&mut Inbox` and calls [`recv`](Self::recv) itself. See
/// [`ActorBuilder::spawn_with`](crate::ActorBuilder::spawn_with) for an example.
pub struct Inbox<M: Message> {
    delivery: Delivery<M>,
    control_rx: Receiver<Control>,
    /// The timers of the actor. The actor loop creates them with the clock of its worker.
    timers: Option<Timers<M>>,
    /// Whether the last message came from a timer. A mailbox message that
    /// waits then goes first, so timers cannot keep the mailbox waiting.
    after_timer: bool,
    state: Cell<State>,
    /// `recv` calls left before the next cooperative yield.
    recv_budget: u8,
}

/// Prints the delivery state, so the message type needs no `Debug` impl.
impl<M: Message> fmt::Debug for Inbox<M> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Inbox").field("state", &self.state()).finish_non_exhaustive()
    }
}

impl<M: Message> Inbox<M> {
    pub(crate) fn new(message_rx: Receiver<M>, control_rx: Receiver<Control>, stream: Option<MessageStream<M>>) -> Self {
        Self {
            delivery: Delivery::new(message_rx, stream),
            control_rx,
            timers: None,
            after_timer: false,
            state: Cell::new(State::Running),
            recv_budget: MESSAGES_PER_YIELD,
        }
    }

    /// Creates the timers of this inbox, measured by `clock`, and returns their starter.
    pub(crate) fn timer_starter(&mut self, clock: Clock) -> TimerStarter<M> {
        let (timers, starter) = Timers::new(clock);
        self.timers = Some(timers);
        starter
    }

    /// Waits for the next message.
    ///
    /// The inbox applies stop and drain requests before it takes a message.
    /// Then it takes a message from a timer that is due, and then a message
    /// from the mailbox. After a timer message, it takes a mailbox message that
    /// waits first, so timers cannot keep the mailbox waiting. During a drain,
    /// it returns the messages left in the mailbox without waiting, then
    /// returns an error. Timers give no messages after a stop or a drain
    /// request.
    ///
    /// Every 64 calls, `recv` yields once to the other tasks on the worker, even
    /// when a message is ready. A busy actor then cannot keep its worker to
    /// itself.
    ///
    /// # Errors
    ///
    /// Returns [`RecvError`] after a stop, or after a drain delivers the last
    /// message in the mailbox.
    pub async fn recv(&mut self) -> Result<M, RecvError> {
        if self.recv_budget == 0 {
            self.recv_budget = MESSAGES_PER_YIELD;
            yield_now().await;
        }
        self.recv_budget = self.recv_budget.saturating_sub(1);

        poll_fn(|cx| self.poll_recv(cx)).await
    }

    /// Checks the sources of the inbox: stop and drain requests, then timers
    /// that are due, then the mailbox. After a timer message, the mailbox goes
    /// before the timers.
    ///
    /// Each source keeps its registration for a wake-up between polls. So when
    /// a message is ready, a poll creates no future and does not allocate.
    fn poll_recv(&mut self, cx: &mut TaskContext<'_>) -> Poll<Result<M, RecvError>> {
        loop {
            let mut budget = REQUESTS_PER_RECEIVE;
            while budget > 0 {
                // A closed control queue only means that no more requests can come.
                let Poll::Ready(Some(control)) = self.control_rx.poll_recv(cx) else {
                    // #[gamma::skip(loop.break_to_continue, tag = "timeout", reason = "The loop then polls the empty control queue forever, because the cap counts only the requests that it reads.")]
                    break;
                };
                budget -= 1;
                self.transition(control);
            }
            match self.state() {
                State::Running => {}
                State::Draining => return Poll::Ready(self.recv_while_draining()),
                State::Stopped => return Poll::Ready(Err(RecvError::new())),
            }

            if let Some(timers) = &mut self.timers {
                // Timers that started since the last receive start their
                // delays here, even when the mailbox goes first.
                timers.take_changes(cx);
            }
            let timers_first = !self.after_timer;
            if timers_first && let Poll::Ready(message) = self.poll_timers(cx) {
                return Poll::Ready(Ok(message));
            }
            match self.delivery.poll_recv(cx) {
                Poll::Ready(Some(message)) => {
                    self.after_timer = false;
                    return Poll::Ready(Ok(message));
                }
                // A stop or drain request from a handle queues itself before
                // it closes the mailbox, so read the request that closed it.
                Poll::Ready(None) => match self.control_rx.try_recv() {
                    Ok(control) => self.transition(control),
                    Err(_) => return Poll::Ready(Err(RecvError::new())),
                },
                // #[gamma::skip(match_guard.always_false, tag = "equivalent", reason = "The timers were already polled in this receive, so a second poll finds nothing new.")]
                Poll::Pending if timers_first => return Poll::Pending,
                Poll::Pending => return self.poll_timers(cx).map(Ok),
            }
        }
    }

    /// Returns the next message of a timer that is due.
    fn poll_timers(&mut self, cx: &mut TaskContext<'_>) -> Poll<M> {
        let Some(timers) = &mut self.timers else {
            return Poll::Pending;
        };
        let message = ready!(timers.poll_next(cx));
        self.after_timer = true;
        Poll::Ready(message)
    }

    /// Returns the next message if one is ready, without waiting.
    ///
    /// Use it to handle a batch of waiting messages after one
    /// [`recv`](Self::recv). It reads only the mailbox. Timer messages come
    /// from `recv`. Each call applies at most 64 queued stop and drain
    /// requests, and the rest apply on a later call.
    ///
    /// # Errors
    ///
    /// Returns a [`TryRecvError`] for which [`is_empty`](TryRecvError::is_empty)
    /// is `true` if no message is ready. Its [`is_closed`](TryRecvError::is_closed)
    /// is `true` after a stop, or after a drain delivers the last
    /// message in the mailbox.
    ///
    /// # Examples
    ///
    /// ```
    /// # use enactor::Inbox;
    /// // Wait for one message, then take up to 63 more that are ready. The cap
    /// // stops busy senders from keeping the actor in one batch.
    /// async fn next_batch(inbox: &mut Inbox<u32>, batch: &mut Vec<u32>) {
    ///     batch.clear();
    ///     let Ok(first) = inbox.recv().await else {
    ///         return;
    ///     };
    ///     batch.push(first);
    ///     while batch.len() < 64
    ///         && let Ok(value) = inbox.try_recv()
    ///     {
    ///         batch.push(value);
    ///     }
    /// }
    /// ```
    pub fn try_recv(&self) -> Result<M, TryRecvError> {
        match self.advance() {
            State::Running => self.delivery.try_recv().map_err(TryRecvError::new),
            State::Draining => self.try_recv_while_draining(),
            State::Stopped => Err(TryRecvError::new(TryRecvKind::Closed)),
        }
    }

    /// Returns how the actor loop ended, from the delivery state.
    ///
    /// A loop that returns while the inbox still runs ended on its own, which
    /// counts as a stop.
    pub(crate) const fn exit(&self) -> LoopExit {
        match self.state() {
            State::Running | State::Stopped => LoopExit::Stopped,
            State::Draining => LoopExit::Drained,
        }
    }

    const fn state(&self) -> State {
        self.state.get()
    }

    fn transition(&self, control: Control) {
        let Control::Signal(signal) = control;
        self.request(signal);
    }

    fn try_recv_control(&self) -> Option<Control> {
        self.control_rx.try_recv().ok()
    }

    /// Applies up to [`REQUESTS_PER_RECEIVE`] queued control requests and
    /// returns the current delivery state.
    fn advance(&self) -> State {
        for control in std::iter::from_fn(|| self.try_recv_control()).take(REQUESTS_PER_RECEIVE.into()) {
            self.transition(control);
        }

        self.state()
    }

    fn recv_while_draining(&self) -> Result<M, RecvError> {
        self.delivery.try_recv().map_err(|_no_message| RecvError::new())
    }

    fn try_recv_while_draining(&self) -> Result<M, TryRecvError> {
        // During a drain, an empty mailbox means that the drain is done.
        self.delivery
            .try_recv()
            .map_err(|_no_message| TryRecvError::new(TryRecvKind::Closed))
    }

    /// Closes the mailbox and applies `signal` at once.
    ///
    /// After a drain, the inbox delivers the buffered messages, then stops.
    /// After a stop, it delivers nothing more. The inbox closes the mailbox
    /// itself, before it reads the mailbox again. So a drain delivers every
    /// message that a send put in the mailbox, even a send on another thread
    /// that raced with the request.
    pub(crate) fn request(&self, signal: Signal) {
        self.delivery.close();
        self.state.set(signal.apply(self.state()));
    }

    /// Ends delivery after a receive-loop body returns, and reports how the loop ended.
    ///
    /// A stop or drain request from a handle queues itself before it closes
    /// the mailbox. So when [`try_recv`](Self::try_recv) finds the mailbox
    /// closed after it read the requests, the request that closed it is still
    /// queued. `finish` reads it first, so a loop that a drain ended counts as
    /// drained.
    ///
    /// The mailbox closes next, so senders on other threads cannot keep it
    /// full while the inbox drops what is left. A drain that left messages
    /// unread did not finish, so it counts as a stop.
    pub(crate) fn finish(&self) -> LoopExit {
        self.advance();
        self.delivery.close();
        let unread = std::iter::from_fn(|| self.delivery.try_recv().ok()).count();
        match (self.exit(), unread) {
            (LoopExit::Drained, 0) => LoopExit::Drained,
            _ => LoopExit::Stopped,
        }
    }
}

#[cfg(test)]
mod tests {
    use std::num::NonZeroUsize;
    use std::pin::pin;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::task::{Context as TaskContext, Poll, Wake, Waker};

    use super::{Control, Inbox, LoopExit, Signal, TrySendError, channel};

    /// Counts its wake-ups.
    #[derive(Default)]
    struct WakeCount(AtomicUsize);

    impl Wake for WakeCount {
        fn wake(self: Arc<Self>) {
            self.0.fetch_add(1, Ordering::Relaxed);
        }
    }

    #[test]
    fn recv_reads_64_requests_then_delivers_a_message() {
        let (message_tx, message_rx) = channel::bounded::<u8>(NonZeroUsize::MIN);
        let (control_tx, control_rx) = channel::unbounded();
        let mut inbox = Inbox::new(message_rx, control_rx, None);
        message_tx.try_send(7).unwrap();
        for _ in 0..70 {
            control_tx.try_send(Control::Signal(Signal::Drain)).unwrap();
        }
        let wake_count = Arc::new(WakeCount::default());
        let waker = Waker::from(Arc::clone(&wake_count));
        let mut cx = TaskContext::from_waker(&waker);

        let first = pin!(inbox.recv()).poll(&mut cx);

        assert!(matches!(first, Poll::Ready(Ok(7))), "{first:?}");
        assert_eq!(wake_count.0.load(Ordering::Relaxed), 0);
    }

    #[test]
    fn recv_reads_a_stop_behind_the_cap_on_a_later_receive() {
        let (message_tx, message_rx) = channel::bounded::<u8>(NonZeroUsize::new(2).unwrap());
        let (control_tx, control_rx) = channel::unbounded();
        let mut inbox = Inbox::new(message_rx, control_rx, None);
        message_tx.try_send(7).unwrap();
        message_tx.try_send(8).unwrap();
        for _ in 0..70 {
            control_tx.try_send(Control::Signal(Signal::Drain)).unwrap();
        }
        control_tx.try_send(Control::Signal(Signal::Stop)).unwrap();
        let mut cx = TaskContext::from_waker(Waker::noop());

        // The first receive reads 64 drains and delivers a message. The second reads the rest and the stop.
        let first = pin!(inbox.recv()).poll(&mut cx);
        let second = pin!(inbox.recv()).poll(&mut cx);

        assert!(
            matches!(
                (&first, &second, inbox.exit()),
                (Poll::Ready(Ok(7)), Poll::Ready(Err(_)), LoopExit::Stopped)
            ),
            "{first:?} {second:?}"
        );
    }

    #[test]
    fn recv_reads_a_stop_that_is_the_64th_request() {
        let (message_tx, message_rx) = channel::bounded::<u8>(NonZeroUsize::MIN);
        let (control_tx, control_rx) = channel::unbounded();
        let mut inbox = Inbox::new(message_rx, control_rx, None);
        message_tx.try_send(7).unwrap();
        for _ in 0..63 {
            control_tx.try_send(Control::Signal(Signal::Drain)).unwrap();
        }
        control_tx.try_send(Control::Signal(Signal::Stop)).unwrap();
        let mut cx = TaskContext::from_waker(Waker::noop());

        assert!(matches!(pin!(inbox.recv()).poll(&mut cx), Poll::Ready(Err(_))));
    }

    #[test]
    fn try_recv_applies_at_most_64_requests_per_call() {
        let (message_tx, message_rx) = channel::bounded::<u8>(NonZeroUsize::MIN);
        let (control_tx, control_rx) = channel::unbounded();
        let inbox = Inbox::new(message_rx, control_rx, None);
        message_tx.try_send(7).unwrap();
        for _ in 0..64 {
            control_tx.try_send(Control::Signal(Signal::Drain)).unwrap();
        }
        control_tx.try_send(Control::Signal(Signal::Stop)).unwrap();

        // The stop is the 65th request, so the first call does not read it.
        assert_eq!(inbox.try_recv().ok(), Some(7));
        assert_eq!(
            inbox.try_recv().map_err(|error| (error.is_empty(), error.is_closed())).err(),
            Some((false, true))
        );
        assert!(matches!(inbox.exit(), LoopExit::Stopped));
    }

    #[test]
    fn try_recv_reads_a_stop_that_is_the_64th_request() {
        let (message_tx, message_rx) = channel::bounded::<u8>(NonZeroUsize::MIN);
        let (control_tx, control_rx) = channel::unbounded();
        let inbox = Inbox::new(message_rx, control_rx, None);
        message_tx.try_send(7).unwrap();
        for _ in 0..63 {
            control_tx.try_send(Control::Signal(Signal::Drain)).unwrap();
        }
        control_tx.try_send(Control::Signal(Signal::Stop)).unwrap();

        assert!(inbox.try_recv().is_err_and(|error| error.is_closed()));
    }

    #[test]
    fn recv_observes_stop_while_waiting() {
        let (_message_tx, message_rx) = channel::bounded::<u8>(NonZeroUsize::MIN);
        let (control_tx, control_rx) = channel::unbounded();
        let mut inbox = Inbox::new(message_rx, control_rx, None);

        let mut recv = pin!(inbox.recv());
        let waker = Waker::noop();
        let mut cx = TaskContext::from_waker(waker);

        assert!(matches!(recv.as_mut().poll(&mut cx), Poll::Pending));

        control_tx
            .try_send(Control::Signal(Signal::Stop))
            .expect("stop control should queue while recv waits");

        assert!(matches!(recv.as_mut().poll(&mut cx), Poll::Ready(Err(_))));
    }

    #[test]
    fn recv_prioritizes_stop_over_ready_message() {
        let (message_tx, message_rx) = channel::bounded::<u8>(NonZeroUsize::MIN);
        let (control_tx, control_rx) = channel::unbounded();
        let mut inbox = Inbox::new(message_rx, control_rx, None);

        let mut recv = pin!(inbox.recv());
        let waker = Waker::noop();
        let mut cx = TaskContext::from_waker(waker);

        assert!(matches!(recv.as_mut().poll(&mut cx), Poll::Pending));

        message_tx.try_send(7).expect("message should queue while recv waits");
        control_tx
            .try_send(Control::Signal(Signal::Stop))
            .expect("stop control should queue while recv waits");

        assert!(matches!(recv.as_mut().poll(&mut cx), Poll::Ready(Err(_))));
    }

    #[test]
    fn recv_returns_a_queued_message_on_the_first_poll() {
        let (message_tx, message_rx) = channel::bounded::<u8>(NonZeroUsize::MIN);
        let (_control_tx, control_rx) = channel::unbounded();
        let mut inbox = Inbox::new(message_rx, control_rx, None);
        message_tx.try_send(7).unwrap();
        let mut cx = TaskContext::from_waker(Waker::noop());

        assert!(matches!(pin!(inbox.recv()).poll(&mut cx), Poll::Ready(Ok(7))));
    }

    #[test]
    fn recv_applies_every_queued_request_before_a_message() {
        let (message_tx, message_rx) = channel::bounded::<u8>(NonZeroUsize::MIN);
        let (control_tx, control_rx) = channel::unbounded();
        let mut inbox = Inbox::new(message_rx, control_rx, None);
        message_tx.try_send(7).unwrap();
        control_tx.try_send(Control::Signal(Signal::Drain)).unwrap();
        control_tx.try_send(Control::Signal(Signal::Stop)).unwrap();
        let mut cx = TaskContext::from_waker(Waker::noop());

        // The stop behind the drain wins, so the queued message is not delivered.
        assert!(matches!(pin!(inbox.recv()).poll(&mut cx), Poll::Ready(Err(_))));
        assert!(matches!(inbox.exit(), LoopExit::Stopped));
    }

    #[test]
    fn recv_uses_latest_pending_lifecycle() {
        let (message_tx, message_rx) = channel::bounded::<u8>(NonZeroUsize::MIN);
        let (control_tx, control_rx) = channel::unbounded();
        let inbox = Inbox::new(message_rx, control_rx, None);

        message_tx.try_send(7).expect("message should queue before controls are observed");

        control_tx.try_send(Control::Signal(Signal::Drain)).expect("drain should enqueue");
        control_tx
            .try_send(Control::Signal(Signal::Stop))
            .expect("stop upgrade should enqueue");

        assert!(inbox.try_recv().is_err_and(|error| error.is_closed()));
    }

    #[test]
    fn spammy_drain_requests_still_process_buffered_messages() {
        let (message_tx, message_rx) = channel::bounded::<u8>(NonZeroUsize::new(2).unwrap());
        let (control_tx, control_rx) = channel::unbounded();
        let inbox = Inbox::new(message_rx, control_rx, None);

        message_tx.try_send(7).expect("first buffered message should queue");
        message_tx.try_send(8).expect("second buffered message should queue");

        for _ in 0..32 {
            control_tx
                .try_send(Control::Signal(Signal::Drain))
                .expect("drain requests should enqueue");
        }

        assert_eq!(inbox.try_recv().ok(), Some(7));
        assert_eq!(inbox.try_recv().ok(), Some(8));
        assert!(inbox.try_recv().is_err_and(|error| error.is_closed()));
    }

    #[test]
    fn recv_reads_the_request_that_closed_the_mailbox() {
        let (message_tx, message_rx) = channel::bounded::<u8>(NonZeroUsize::MIN);
        let (control_tx, control_rx) = channel::unbounded();
        // This stream acts like `ActorRef::drain` on another thread. It queues the
        // request and closes the mailbox after `recv` found no request, and
        // before `recv` reads the mailbox.
        let drain_from_another_thread = futures::stream::poll_fn(move |_| {
            control_tx.try_send(Control::Signal(Signal::Drain)).unwrap();
            message_tx.close();
            Poll::Ready(None)
        });
        let mut inbox = Inbox::new(message_rx, control_rx, Some(Box::pin(drain_from_another_thread)));
        let mut cx = TaskContext::from_waker(Waker::noop());

        assert!(matches!(pin!(inbox.recv()).poll(&mut cx), Poll::Ready(Err(_))));
        assert!(matches!(inbox.exit(), LoopExit::Drained));
    }

    #[test]
    fn reading_a_drain_request_closes_the_mailbox() {
        let (message_tx, message_rx) = channel::bounded::<u8>(NonZeroUsize::new(2).unwrap());
        let (control_tx, control_rx) = channel::unbounded();
        let inbox = Inbox::new(message_rx, control_rx, None);
        message_tx.try_send(7).unwrap();
        // The handle queued the request, but it has not closed the mailbox yet.
        control_tx.try_send(Control::Signal(Signal::Drain)).unwrap();

        assert_eq!(inbox.try_recv().ok(), Some(7));
        assert_eq!(message_tx.try_send(8), Err(TrySendError::Closed(8)));
        assert!(inbox.try_recv().is_err_and(|error| error.is_closed()));
    }

    #[test]
    fn finish_reads_the_drain_that_closed_the_mailbox_after_try_recv() {
        let (message_tx, message_rx) = channel::bounded::<u8>(NonZeroUsize::MIN);
        let (control_tx, control_rx) = channel::unbounded();
        let inbox = Inbox::new(message_rx, control_rx, None);
        // `try_recv` found no request. Then `ActorRef::drain` on another thread
        // queued its request and closed the mailbox before `try_recv` read it.
        control_tx.try_send(Control::Signal(Signal::Drain)).unwrap();
        message_tx.close();

        assert!(matches!(inbox.finish(), LoopExit::Drained));
    }

    #[test]
    fn finish_closes_the_mailbox_before_it_drops_unread_messages() {
        let (message_tx, message_rx) = channel::bounded::<u8>(NonZeroUsize::new(2).unwrap());
        let (_control_tx, control_rx) = channel::unbounded();
        let inbox = Inbox::new(message_rx, control_rx, None);
        message_tx.try_send(7).unwrap();

        assert!(matches!(inbox.finish(), LoopExit::Stopped));
        assert_eq!(message_tx.try_send(8), Err(TrySendError::Closed(8)));
    }

    #[test]
    fn recv_ends_when_the_mailbox_closes_without_a_request() {
        let (message_tx, message_rx) = channel::bounded::<u8>(NonZeroUsize::MIN);
        let (_control_tx, control_rx) = channel::unbounded();
        let mut inbox = Inbox::new(message_rx, control_rx, None);
        message_tx.close();
        let mut cx = TaskContext::from_waker(Waker::noop());

        assert!(matches!(pin!(inbox.recv()).poll(&mut cx), Poll::Ready(Err(_))));
        assert!(matches!(inbox.exit(), LoopExit::Stopped));
    }
}
