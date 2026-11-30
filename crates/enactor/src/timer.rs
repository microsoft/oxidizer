// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Timers that send messages to their own actor.
//!
//! A [`Context`](crate::Context) starts a timer and sends it to the inbox of
//! its actor. The inbox polls its timers in [`Inbox::recv`](crate::Inbox::recv),
//! after the control queue and before the mailbox.

use std::fmt;
use std::pin::Pin;
use std::task::{Context as TaskContext, Poll};

use futures::channel::mpsc::{UnboundedReceiver, UnboundedSender, unbounded};
use futures::stream::{AbortHandle, Abortable, SelectAll};
use futures::{Stream, StreamExt};

use crate::Message;

/// The messages of one timer. Its [`TimerHandle`] can end the stream.
type TimerStream<M> = Abortable<Pin<Box<dyn Stream<Item = M> + Send>>>;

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
    abort: AbortHandle,
}

impl TimerHandle {
    /// Cancels the timer.
    ///
    /// If a handler of the actor cancels the timer, the actor gets no more
    /// messages from it. If another task cancels the timer, the actor can still
    /// get one message that it took before the cancel. A second call does
    /// nothing.
    pub fn cancel(&self) {
        self.abort.abort();
    }
}

/// Starts timers for one actor. The context of the actor holds it.
pub(crate) struct TimerStarter<M: Message> {
    started: UnboundedSender<TimerStream<M>>,
}

impl<M: Message> TimerStarter<M> {
    /// Starts a timer that gives the items of `messages` to the actor.
    pub(crate) fn start(&self, messages: impl Stream<Item = M> + Send + 'static) -> TimerHandle {
        let (abort, registration) = AbortHandle::new_pair();
        let messages: Pin<Box<dyn Stream<Item = M> + Send>> = Box::pin(messages);
        self.started
            .unbounded_send(Abortable::new(messages, registration))
            .expect("the inbox holds the receiver of started timers until the actor loop ends, and no handler runs after that");
        TimerHandle { abort }
    }
}

impl<M: Message> Clone for TimerStarter<M> {
    fn clone(&self) -> Self {
        Self {
            started: self.started.clone(),
        }
    }
}

impl<M: Message> fmt::Debug for TimerStarter<M> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TimerStarter").finish_non_exhaustive()
    }
}

/// The timers of one actor. Its inbox holds them.
pub(crate) struct Timers<M: Message> {
    starter: TimerStarter<M>,
    started: UnboundedReceiver<TimerStream<M>>,
    running: SelectAll<TimerStream<M>>,
}

impl<M: Message> Timers<M> {
    pub(crate) fn new() -> Self {
        let (started_tx, started) = unbounded();
        Self {
            starter: TimerStarter { started: started_tx },
            started,
            running: SelectAll::new(),
        }
    }

    /// Returns a starter that adds timers to this set.
    pub(crate) fn starter(&self) -> TimerStarter<M> {
        self.starter.clone()
    }

    /// Returns the next message of a timer that is due.
    ///
    /// The set keeps its own starter, so the queue of started timers never
    /// ends. A timer that ends or is cancelled leaves the set.
    pub(crate) fn poll_next(&mut self, cx: &mut TaskContext<'_>) -> Poll<M> {
        while let Poll::Ready(Some(timer)) = self.started.poll_next_unpin(cx) {
            self.running.push(timer);
        }

        match self.running.poll_next_unpin(cx) {
            Poll::Ready(Some(message)) => Poll::Ready(message),
            // An empty set wakes the actor through the queue of started timers.
            Poll::Ready(None) | Poll::Pending => Poll::Pending,
        }
    }
}

impl<M: Message> fmt::Debug for Timers<M> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Timers")
            .field("running", &self.running.len())
            .finish_non_exhaustive()
    }
}
