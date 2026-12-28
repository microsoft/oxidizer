// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Channels with Enactor-owned close and result semantics.
//!
//! The channels of `performables` hold the queue, the close flag, and the
//! waiting tasks under one lock. A send that finds the channel closed gets its
//! message back, and a send that you drop leaves the queue of waiting sends.
//! The channels also record Seismograph telemetry when the `seismograph`
//! feature of `performables` is on.
//!
//! A bounded channel allocates room for messages only as they queue up. An
//! actor that gets few messages then keeps a small mailbox.

use std::num::NonZeroUsize;
use std::task::{Context as TaskContext, Poll};

use futures::FutureExt;
use performables::sync::channel;
use performables::sync::channel::{Receiver as PerformablesReceiver, Sender as PerformablesSender};

/// A message rejected because the channel is closed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct SendError<T>(pub(crate) T);

/// A message not admitted by a non-waiting send.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum TrySendError<T> {
    /// The bounded channel has no available capacity.
    Full(T),
    /// The channel is closed.
    Closed(T),
}

/// Why a receive that does not wait returned no value.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum TryRecvKind {
    /// The channel is open, but no value is ready.
    Empty,
    /// The channel is closed, and no value is left to receive.
    Closed,
}

/// Sends values through a channel.
#[derive(Debug)]
pub(crate) struct Sender<T>(PerformablesSender<T>);

/// Receives values from a channel.
#[derive(Debug)]
pub(crate) struct Receiver<T>(PerformablesReceiver<T>);

impl<T> Clone for Sender<T> {
    fn clone(&self) -> Self {
        Self(self.0.clone())
    }
}

impl<T> Sender<T> {
    /// Returns whether the channel is closed or its receiver is gone.
    pub(crate) fn is_closed(&self) -> bool {
        self.0.is_closed()
    }

    /// Sends a value after waiting for bounded channel capacity.
    ///
    /// A close wakes a waiting send, and the send returns its value.
    ///
    /// # Errors
    ///
    /// Returns the original value if the channel is closed.
    pub(crate) fn send(&self, message: T) -> impl Future<Output = Result<(), SendError<T>>> {
        // Map the send future of `performables` instead of awaiting it in an
        // `async fn`, which would keep another copy of the message.
        self.0
            .send_async(message)
            .map(|result| result.map_err(|error| SendError(error.into_inner())))
    }

    /// Tries to send a value without waiting for channel capacity.
    ///
    /// # Errors
    ///
    /// Returns [`TrySendError::Full`] if the bounded channel has no capacity,
    /// or [`TrySendError::Closed`] if the channel is closed.
    pub(crate) fn try_send(&self, message: T) -> Result<(), TrySendError<T>> {
        self.0.try_send(message).map_err(|error| {
            if error.is_full() {
                TrySendError::Full(error.into_inner())
            } else {
                TrySendError::Closed(error.into_inner())
            }
        })
    }

    /// Closes the channel to new sends.
    pub(crate) fn close(&self) {
        // `false` means that the channel was already closed.
        _ = self.0.close();
    }
}

impl<T> Receiver<T> {
    /// Checks for buffered values without locking the queue or registering a waiter.
    pub(crate) fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// Tries to receive a buffered value without waiting.
    ///
    /// # Errors
    ///
    /// Returns [`TryRecvKind::Empty`] if the channel is open but empty, or
    /// [`TryRecvKind::Closed`] if it is closed and exhausted.
    pub(crate) fn try_recv(&self) -> Result<T, TryRecvKind> {
        self.0.try_recv().map_err(|error| {
            if error.is_empty() {
                TryRecvKind::Empty
            } else {
                TryRecvKind::Closed
            }
        })
    }

    /// Polls for the next value.
    ///
    /// While the channel is empty, the task of `cx` gets a wake-up when a value
    /// arrives or the channel closes.
    ///
    /// Returns `None` once the channel is closed and exhausted.
    pub(crate) fn poll_recv(&mut self, cx: &mut TaskContext<'_>) -> Poll<Option<T>> {
        self.0.poll_recv(cx).map(Result::ok)
    }

    /// Closes the channel to new sends.
    pub(crate) fn close(&self) {
        // `false` means that the channel was already closed.
        _ = self.0.close();
    }
}

/// Creates a bounded channel that allocates room for messages as they queue up.
pub(crate) fn bounded<T>(capacity: NonZeroUsize) -> (Sender<T>, Receiver<T>) {
    let (tx, rx) = channel::bounded_lazy(capacity.get());
    (Sender(tx), Receiver(rx))
}

/// Creates an unbounded channel.
pub(crate) fn unbounded<T>() -> (Sender<T>, Receiver<T>) {
    let (tx, rx) = channel::unbounded();
    (Sender(tx), Receiver(rx))
}

#[cfg(test)]
mod tests {
    use std::num::NonZeroUsize;
    use std::pin::pin;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::task::{Context, Poll, Wake, Waker};

    use super::{SendError, TryRecvKind, TrySendError, bounded};

    /// Records whether a waker was woken.
    ///
    /// `Wake` needs a type that threads can share, so the flag is atomic. The
    /// channel calls the waker on the test thread before its call returns,
    /// and the flag guards no other data, so `Relaxed` is enough.
    #[derive(Default)]
    struct WakeFlag(AtomicBool);

    impl Wake for WakeFlag {
        fn wake(self: Arc<Self>) {
            self.0.store(true, Ordering::Relaxed);
        }
    }

    #[test]
    fn close_wakes_a_waiting_send_and_returns_its_value() {
        let (tx, _rx) = bounded::<u32>(NonZeroUsize::MIN);
        tx.try_send(1).unwrap();
        let flag = Arc::new(WakeFlag::default());
        let waker = Waker::from(Arc::clone(&flag));
        let mut cx = Context::from_waker(&waker);
        let mut send = pin!(tx.send(2));
        assert!(send.as_mut().poll(&mut cx).is_pending());

        tx.close();

        assert!(flag.0.load(Ordering::Relaxed), "a close must wake a waiting send");
        assert_eq!(send.as_mut().poll(&mut cx), Poll::Ready(Err(SendError(2))));
    }

    #[test]
    fn receive_wakes_a_waiting_send() {
        let (tx, mut rx) = bounded::<u32>(NonZeroUsize::MIN);
        tx.try_send(1).unwrap();
        let flag = Arc::new(WakeFlag::default());
        let waker = Waker::from(Arc::clone(&flag));
        let mut cx = Context::from_waker(&waker);
        let mut send = pin!(tx.send(2));
        assert!(send.as_mut().poll(&mut cx).is_pending());

        assert_eq!(rx.poll_recv(&mut Context::from_waker(Waker::noop())), Poll::Ready(Some(1)));

        assert!(flag.0.load(Ordering::Relaxed), "a receive must wake a waiting send");
        assert_eq!(send.as_mut().poll(&mut cx), Poll::Ready(Ok(())));
        assert_eq!(rx.try_recv(), Ok(2));
    }

    #[test]
    fn try_send_tells_a_full_channel_from_a_closed_one() {
        let (tx, rx) = bounded::<u32>(NonZeroUsize::MIN);
        tx.try_send(1).unwrap();

        assert_eq!(tx.try_send(2), Err(TrySendError::Full(2)));
        rx.close();
        assert_eq!(tx.try_send(3), Err(TrySendError::Closed(3)));
    }

    #[test]
    fn close_marks_the_sender_closed_and_keeps_buffered_values() {
        let (tx, rx) = bounded::<u32>(NonZeroUsize::new(2).unwrap());
        tx.try_send(1).unwrap();
        assert!(!tx.is_closed());

        rx.close();

        assert!(tx.is_closed());
        assert!(!rx.is_empty());
        assert_eq!(rx.try_recv(), Ok(1));
        assert!(rx.is_empty());
        assert_eq!(rx.try_recv(), Err(TryRecvKind::Closed));
    }

    #[test]
    fn try_recv_tells_an_empty_channel_from_a_closed_one() {
        let (tx, rx) = bounded::<u32>(NonZeroUsize::MIN);

        assert_eq!(rx.try_recv(), Err(TryRecvKind::Empty));
        tx.close();
        assert_eq!(rx.try_recv(), Err(TryRecvKind::Closed));
    }
}
