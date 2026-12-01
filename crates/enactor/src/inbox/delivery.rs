// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Message-side delivery source for an [`Inbox`](super::Inbox).
//!
//! An inbox pulls actor messages from a [`Delivery`]: a channel, optionally
//! merged with a stream installed at spawn time.

use std::pin::Pin;
use std::task::{Context as TaskContext, Poll};

use futures::{Stream, StreamExt};

use super::channel::{Receiver, RecvError, TryRecvError};
use crate::Message;

pub(crate) type MessageStream<M> = Pin<Box<dyn Stream<Item = M> + Send>>;

pub(crate) struct Delivery<M: Message> {
    channel: Receiver<M>,
    stream: Option<MessageStream<M>>,
}

impl<M: Message> Delivery<M> {
    /// Builds a delivery source from a channel and an optional merged stream.
    pub(crate) const fn new(channel: Receiver<M>, stream: Option<MessageStream<M>>) -> Self {
        Self { channel, stream }
    }

    /// Polls for the next message, and returns `Err(RecvError)` once the
    /// channel is closed and exhausted.
    ///
    /// The channel comes before the merged stream, so a hot stream cannot
    /// starve the messages sent to the actor. A closed channel ends delivery,
    /// even if the stream has more items.
    pub(crate) fn poll_recv(&mut self, cx: &mut TaskContext<'_>) -> Poll<Result<M, RecvError>> {
        loop {
            if let Poll::Ready(result) = self.channel.poll_recv(cx) {
                return Poll::Ready(result);
            }
            let Some(stream) = self.stream.as_mut() else {
                return Poll::Pending;
            };
            match stream.poll_next_unpin(cx) {
                Poll::Ready(Some(message)) => return Poll::Ready(Ok(message)),
                // Read the channel again: the stream may have sent or closed
                // something before it ended.
                Poll::Ready(None) => self.stream = None,
                Poll::Pending => return Poll::Pending,
            }
        }
    }

    /// Returns a buffered channel message without waiting.
    pub(crate) fn try_recv(&self) -> Result<M, TryRecvError> {
        self.channel.try_recv()
    }

    /// Closes the channel so further sends fail.
    pub(crate) fn close(&self) {
        self.channel.close();
    }
}

impl<M: Message> std::fmt::Debug for Delivery<M> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Delivery")
            .field("has_stream", &self.stream.is_some())
            .finish_non_exhaustive()
    }
}

#[cfg(test)]
mod tests {
    use std::future::poll_fn;
    use std::task::{Context as TaskContext, Poll, Waker};

    use futures::executor::block_on;
    use futures::stream;

    use super::{Delivery, MessageStream};
    use crate::inbox::{Channel, RecvError};

    fn stream_of(items: &[u8]) -> MessageStream<u8> {
        Box::pin(stream::iter(items.to_vec()))
    }

    fn recv(delivery: &mut Delivery<u8>) -> impl Future<Output = Result<u8, RecvError>> {
        poll_fn(|cx| delivery.poll_recv(cx))
    }

    #[test]
    fn recv_without_stream_delivers_channel_messages() {
        let (tx, rx) = Channel::<u8>::bounded(4);
        let mut delivery = Delivery::new(rx, None);
        tx.try_send(7).expect("message should queue");

        assert_eq!(block_on(recv(&mut delivery)), Ok(7));
    }

    #[test]
    fn recv_without_stream_errors_when_channel_closed() {
        let (tx, rx) = Channel::<u8>::bounded(1);
        let mut delivery = Delivery::new(rx, None);
        drop(tx);

        assert_eq!(block_on(recv(&mut delivery)), Err(RecvError));
    }

    #[test]
    fn recv_prefers_buffered_channel_message_over_stream() {
        let (tx, rx) = Channel::<u8>::bounded(4);
        tx.try_send(1).expect("message should queue");
        let mut delivery = Delivery::new(rx, Some(stream_of(&[10, 20])));

        assert_eq!(block_on(recv(&mut delivery)), Ok(1));
    }

    #[test]
    fn recv_delivers_stream_item_when_channel_empty() {
        // Keep the sender alive so the channel stays open but empty.
        let (_tx, rx) = Channel::<u8>::bounded(4);
        let mut delivery = Delivery::new(rx, Some(stream_of(&[10])));

        assert_eq!(block_on(recv(&mut delivery)), Ok(10));
    }

    #[test]
    fn recv_errors_when_channel_closes_even_with_live_stream() {
        let (tx, rx) = Channel::<u8>::bounded(1);
        let mut delivery = Delivery::new(rx, Some(stream_of(&[10, 20])));
        drop(tx);

        // A closed mailbox stops the actor even though the stream has items.
        assert_eq!(block_on(recv(&mut delivery)), Err(RecvError));
    }

    #[test]
    fn recv_retires_ended_stream_then_delivers_from_channel() {
        let (tx, rx) = Channel::<u8>::bounded(4);
        let mut delivery = Delivery::new(rx, Some(stream_of(&[])));

        let waker = Waker::noop();
        let mut cx = TaskContext::from_waker(waker);

        assert!(delivery.poll_recv(&mut cx).is_pending());

        tx.try_send(42).expect("message should queue");
        assert_eq!(block_on(recv(&mut delivery)), Ok(42));
    }

    #[test]
    fn recv_errors_when_channel_closes_while_stream_waits() {
        let (tx, rx) = Channel::<u8>::bounded(1);
        let mut delivery = Delivery::new(rx, Some(Box::pin(stream::pending())));
        let mut cx = TaskContext::from_waker(Waker::noop());
        assert!(delivery.poll_recv(&mut cx).is_pending());

        drop(tx);

        assert_eq!(delivery.poll_recv(&mut cx), Poll::Ready(Err(RecvError)));
    }

    #[test]
    fn try_recv_reads_only_the_channel() {
        let (tx, rx) = Channel::<u8>::bounded(4);
        let delivery = Delivery::new(rx, Some(stream_of(&[10])));

        delivery.try_recv().unwrap_err();

        tx.try_send(5).expect("message should queue");
        assert_eq!(delivery.try_recv(), Ok(5));
    }
}
