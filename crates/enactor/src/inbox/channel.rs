// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Flume-backed channels with Enactor-owned close and result semantics.
//!
//! The wrapper lets an inbox stop accepting new messages while it still owns
//! its receiver. Actor APIs use crate-owned result types instead of flume types.
//!
//! A send that waits for space keeps its message itself, instead of handing it
//! to a flume send future. Flume drops the message of a canceled send future,
//! so a close could not give a waiting message back to its sender.

use std::error::Error;
use std::fmt;
use std::future::poll_fn;
use std::marker::PhantomData;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::task::{Context, Poll, Waker};

use flume::{Receiver as FlumeReceiver, Sender as FlumeSender};

/// A message rejected because all channel receivers were dropped.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct SendError<T>(pub(crate) T);

/// A message not admitted by a non-waiting send.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum TrySendError<T> {
    /// The bounded channel has no available capacity.
    Full(T),
    /// The channel is closed or disconnected.
    Closed(T),
}

/// The inbox is closed, and no message is left to receive.
///
/// Returned by [`Inbox::recv`](crate::Inbox::recv). Like
/// [`std::sync::mpsc::RecvError`], it carries no data.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RecvError;

impl fmt::Display for RecvError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("the inbox is closed")
    }
}

impl Error for RecvError {}

/// A receive that does not wait returned no message.
///
/// Returned by [`Inbox::try_recv`](crate::Inbox::try_recv). It mirrors
/// [`std::sync::mpsc::TryRecvError`], but uses `Closed` because a stop or a
/// drain closes the inbox while senders still exist.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TryRecvError {
    /// The inbox is open, but no message is ready.
    Empty,
    /// The inbox is closed, and no message is left to receive.
    Closed,
}

impl fmt::Display for TryRecvError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Empty => "the inbox is empty",
            Self::Closed => "the inbox is closed",
        })
    }
}

impl Error for TryRecvError {}

#[derive(Debug)]
struct ChannelState {
    closed: AtomicBool,
    /// Wakers of sends that wait for space or for the channel to close.
    waiting_senders: Mutex<Vec<Waker>>,
    /// Whether `waiting_senders` may hold a waker. A receive checks this flag
    /// so that it takes the lock only when a send waits.
    has_waiting_senders: AtomicBool,
}

impl ChannelState {
    const fn new() -> Self {
        Self {
            closed: AtomicBool::new(false),
            waiting_senders: Mutex::new(Vec::new()),
            has_waiting_senders: AtomicBool::new(false),
        }
    }

    fn close(&self) {
        self.closed.store(true, Ordering::SeqCst);
        self.wake_senders();
    }

    fn is_closed(&self) -> bool {
        self.closed.load(Ordering::SeqCst)
    }

    /// Registers a send that waits for space or for the channel to close.
    fn register_sender(&self, waker: &Waker) {
        // A poisoned list holds only wakers, which stay valid.
        let mut waiting = self.waiting_senders.lock().unwrap_or_else(PoisonError::into_inner);
        if !waiting.iter().any(|registered| registered.will_wake(waker)) {
            waiting.push(waker.clone());
        }
        self.has_waiting_senders.store(true, Ordering::SeqCst);
    }

    /// Wakes every waiting send, after space frees up or the channel closes.
    fn wake_senders(&self) {
        // #[gamma::skip(cond.always_false, tag = "equivalent", reason = "The flag only lets a receive skip the lock when no send waits. Taking the lock finds the same empty list.")]
        if !self.has_waiting_senders.load(Ordering::SeqCst) {
            return;
        }
        let waiting = {
            let mut waiting = self.waiting_senders.lock().unwrap_or_else(PoisonError::into_inner);
            // #[gamma::skip(stmt.delete_call, literal.bool_flip, tag = "equivalent", reason = "A flag that stays true only makes the next receive take the lock and find no waker.")]
            self.has_waiting_senders.store(false, Ordering::SeqCst);
            std::mem::take(&mut *waiting)
        };
        for waker in waiting {
            waker.wake();
        }
    }
}

/// Creates typed channel endpoints.
#[derive(Debug)]
pub(crate) struct Channel<T>(PhantomData<fn() -> T>);

/// Sends values through a channel.
#[derive(Debug)]
pub(crate) struct Sender<T> {
    inner: FlumeSender<T>,
    state: Arc<ChannelState>,
}

/// Receives values from a channel.
#[derive(Debug)]
pub(crate) struct Receiver<T> {
    inner: FlumeReceiver<T>,
    state: Arc<ChannelState>,
}

impl<T> Clone for Sender<T> {
    fn clone(&self) -> Self {
        Self {
            inner: self.inner.clone(),
            state: Arc::clone(&self.state),
        }
    }
}

impl<T> Sender<T> {
    /// Returns whether sends are closed or no receiver remains.
    pub(crate) fn is_closed(&self) -> bool {
        self.state.is_closed() || self.inner.is_disconnected()
    }

    /// Sends a value after waiting for bounded channel capacity.
    ///
    /// A close wakes a waiting send, and the send returns its value. A receive
    /// wakes it to try again.
    ///
    /// # Errors
    ///
    /// Returns the original value if the channel is closed or disconnected.
    pub(crate) async fn send(&self, message: T) -> Result<(), SendError<T>> {
        let mut message = Some(message);
        poll_fn(|cx| self.poll_send(&mut message, cx)).await
    }

    fn poll_send(&self, message: &mut Option<T>, cx: &Context<'_>) -> Poll<Result<(), SendError<T>>> {
        let value = message
            .take()
            .expect("send polls this function until it returns Ready, and only Pending puts the value back");

        // Register before the second attempt. A receive or a close that happens
        // between the two attempts then still wakes this task.
        let sent = self.try_send(value).or_else(|error| match error {
            TrySendError::Full(value) => {
                self.state.register_sender(cx.waker());
                self.try_send(value)
            }
            closed @ TrySendError::Closed(_) => Err(closed),
        });
        match sent {
            Ok(()) => Poll::Ready(Ok(())),
            Err(TrySendError::Closed(value)) => Poll::Ready(Err(SendError(value))),
            Err(TrySendError::Full(value)) => {
                *message = Some(value);
                Poll::Pending
            }
        }
    }

    /// Tries to send a value without waiting for channel capacity.
    ///
    /// # Errors
    ///
    /// Returns [`TrySendError::Full`] if the bounded channel has no capacity,
    /// or [`TrySendError::Closed`] if the channel is closed or disconnected.
    pub(crate) fn try_send(&self, message: T) -> Result<(), TrySendError<T>> {
        if self.state.is_closed() {
            return Err(TrySendError::Closed(message));
        }

        match self.inner.try_send(message) {
            Ok(()) => Ok(()),
            Err(flume::TrySendError::Full(message)) => Err(TrySendError::Full(message)),
            Err(flume::TrySendError::Disconnected(message)) => Err(TrySendError::Closed(message)),
        }
    }

    /// Closes the channel to new sends.
    pub(crate) fn close(&self) {
        self.state.close();
    }
}

impl<T> Receiver<T> {
    /// Tries to receive a buffered value without waiting.
    ///
    /// # Errors
    ///
    /// Returns [`TryRecvError::Empty`] if the channel is open but empty, or
    /// [`TryRecvError::Closed`] if it is closed and exhausted.
    pub(crate) fn try_recv(&self) -> Result<T, TryRecvError> {
        match self.inner.try_recv() {
            Ok(message) => {
                self.state.wake_senders();
                Ok(message)
            }
            Err(flume::TryRecvError::Empty) if self.state.is_closed() => Err(TryRecvError::Closed),
            Err(flume::TryRecvError::Empty) => Err(TryRecvError::Empty),
            Err(flume::TryRecvError::Disconnected) => Err(TryRecvError::Closed),
        }
    }

    /// Receives the next value.
    ///
    /// # Errors
    ///
    /// Returns [`RecvError`] if every sender has disconnected.
    pub(crate) async fn recv(&self) -> Result<T, RecvError> {
        match self.inner.recv_async().await {
            Ok(message) => {
                self.state.wake_senders();
                Ok(message)
            }
            Err(flume::RecvError::Disconnected) => Err(RecvError),
        }
    }

    /// Closes the channel to new sends.
    pub(crate) fn close(&self) {
        self.state.close();
    }
}

impl<T> Channel<T> {
    /// Creates a bounded channel.
    pub(crate) fn bounded(capacity: usize) -> (Sender<T>, Receiver<T>) {
        let (tx, rx) = flume::bounded(capacity);
        let state = Arc::new(ChannelState::new());
        (
            Sender {
                inner: tx,
                state: Arc::clone(&state),
            },
            Receiver { inner: rx, state },
        )
    }

    /// Creates an unbounded channel.
    pub(crate) fn unbounded() -> (Sender<T>, Receiver<T>) {
        let (tx, rx) = flume::unbounded();
        let state = Arc::new(ChannelState::new());
        (
            Sender {
                inner: tx,
                state: Arc::clone(&state),
            },
            Receiver { inner: rx, state },
        )
    }
}

#[cfg(test)]
mod tests {
    use std::pin::pin;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::task::{Context, Poll, Wake, Waker};

    use super::{Channel, ChannelState, SendError, Sender, TrySendError};

    /// Records whether a waker was woken.
    #[derive(Default)]
    struct WakeFlag(AtomicBool);

    impl Wake for WakeFlag {
        fn wake(self: Arc<Self>) {
            self.0.store(true, Ordering::SeqCst);
        }
    }

    #[test]
    fn close_wakes_a_waiting_send_and_returns_its_value() {
        let (tx, _rx) = Channel::<u32>::bounded(1);
        tx.try_send(1).unwrap();
        let flag = Arc::new(WakeFlag::default());
        let waker = Waker::from(Arc::clone(&flag));
        let mut cx = Context::from_waker(&waker);
        let mut send = pin!(tx.send(2));
        assert!(send.as_mut().poll(&mut cx).is_pending());

        tx.close();

        assert!(flag.0.load(Ordering::SeqCst), "a close must wake a waiting send");
        assert_eq!(send.as_mut().poll(&mut cx), Poll::Ready(Err(SendError(2))));
    }

    #[test]
    fn receive_wakes_a_waiting_send() {
        let (tx, rx) = Channel::<u32>::bounded(1);
        tx.try_send(1).unwrap();
        let flag = Arc::new(WakeFlag::default());
        let waker = Waker::from(Arc::clone(&flag));
        let mut cx = Context::from_waker(&waker);
        let mut send = pin!(tx.send(2));
        assert!(send.as_mut().poll(&mut cx).is_pending());
        // A second poll with the same waker does not register it again.
        assert!(send.as_mut().poll(&mut cx).is_pending());
        assert_eq!(tx.state.waiting_senders.lock().unwrap().len(), 1);

        assert_eq!(rx.try_recv(), Ok(1));

        assert!(flag.0.load(Ordering::SeqCst), "a receive must wake a waiting send");
        assert_eq!(send.as_mut().poll(&mut cx), Poll::Ready(Ok(())));
        assert_eq!(rx.try_recv(), Ok(2));
    }

    #[test]
    fn send_after_the_flume_receiver_drops_returns_the_value() {
        // The receiver can drop after a send checks the closed flag and before
        // the send reaches flume.
        let (inner, flume_rx) = flume::bounded(1);
        drop(flume_rx);
        let tx = Sender {
            inner,
            state: Arc::new(ChannelState::new()),
        };

        assert!(tx.is_closed());
        assert!(matches!(tx.try_send(5), Err(TrySendError::Closed(5))));
    }

    #[test]
    fn close_marks_the_sender_closed_while_the_receiver_lives() {
        let (tx, rx) = Channel::<u32>::bounded(1);
        assert!(!tx.is_closed());

        rx.close();

        assert!(tx.is_closed());
    }

    #[test]
    fn async_receive_wakes_a_waiting_send() {
        let (tx, rx) = Channel::<u32>::bounded(1);
        tx.try_send(1).unwrap();
        let flag = Arc::new(WakeFlag::default());
        let waker = Waker::from(Arc::clone(&flag));
        let mut cx = Context::from_waker(&waker);
        let mut send = pin!(tx.send(2));
        assert!(send.as_mut().poll(&mut cx).is_pending());

        assert_eq!(pin!(rx.recv()).poll(&mut Context::from_waker(Waker::noop())), Poll::Ready(Ok(1)));

        assert!(flag.0.load(Ordering::SeqCst), "a receive must wake a waiting send");
    }
}
