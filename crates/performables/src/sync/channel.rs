// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Channels with optional telemetry.

use std::collections::VecDeque;
use std::fmt;
use std::num::NonZeroUsize;
use std::ops::Deref;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::task::{Context, Poll};
use std::time::Duration;

use crate::Error;
use crate::error::ErrorKind;
use crate::sync::broadcast::{Broadcast, Registration as BroadcastRegistration};
// Channel state is already heap-shared; another lazy sidecar would not shrink
// the endpoint handles and would add work to their notification path.
use crate::sync::raw_mutex::{RawMutex as StateMutex, RawMutexGuard as StateGuard};
use crate::sync::wait_queue::{EagerWaitQueue as WaitQueue, Timeout, Waiter, block_on, block_on_until};
use crate::telemetry::{self, EventKind};

const ERROR_FULL: ErrorKind = ErrorKind::Full;
const ERROR_EMPTY: ErrorKind = ErrorKind::Empty;
const ERROR_CLOSED: ErrorKind = ErrorKind::Closed;
const ERROR_TIMEOUT: ErrorKind = ErrorKind::Timeout;

/// Creates a bounded multi-producer, multi-consumer queue channel.
///
/// The channel allocates room for `capacity` values when you create it, so
/// putting a value in the buffer never allocates. A send that has to wait for
/// room still allocates the record of its wait. To allocate room only as
/// values queue up, use [`bounded_lazy`].
///
/// # Panics
///
/// Panics if `capacity` is zero.
#[must_use]
pub fn bounded<T>(capacity: usize) -> (Sender<T>, Receiver<T>) {
    assert!(capacity > 0, "bounded channel capacity must be nonzero");
    queue(Some(capacity), VecDeque::with_capacity(capacity))
}

/// Creates a bounded queue channel that allocates its buffer on demand.
///
/// The channel has many producers and many consumers. It starts with no
/// buffer. When a send finds the buffer full, the
/// buffer doubles in size, but it never grows past `capacity`. The buffer does
/// not shrink. So after the channel has held as many values as it ever will,
/// putting a value in the buffer does not allocate, as with [`bounded`].
///
/// Use it when you create many channels that usually hold few values, for
/// example the mailboxes of many actors. In every other way it works like
/// [`bounded`].
///
/// # Examples
///
/// ```
/// use std::num::NonZeroUsize;
///
/// use performables::sync::channel;
///
/// # fn main() -> Result<(), Box<dyn std::error::Error>> {
/// const CAPACITY: NonZeroUsize = NonZeroUsize::new(1024).expect("1024 is not zero");
/// let (sender, receiver) = channel::bounded_lazy::<u64>(CAPACITY);
///
/// // The channel has no buffer yet. This send allocates room for one value.
/// sender.try_send(7)?;
/// assert_eq!(receiver.try_recv()?, 7);
/// # Ok(())
/// # }
/// ```
#[must_use]
pub fn bounded_lazy<T>(capacity: NonZeroUsize) -> (Sender<T>, Receiver<T>) {
    queue(Some(capacity.get()), VecDeque::new())
}

/// Creates an unbounded multi-producer, multi-consumer queue channel.
#[must_use]
pub fn unbounded<T>() -> (Sender<T>, Receiver<T>) {
    queue(None, VecDeque::new())
}

fn queue<T>(capacity: Option<usize>, values: VecDeque<T>) -> (Sender<T>, Receiver<T>) {
    let shared = Arc::new(QueueShared {
        state: StateMutex::new(QueueState {
            values,
            capacity,
            senders: 1,
            receivers: 1,
            closed: false,
            high_watermark: 0,
        }),
        send_waiters: WaitQueue::new(),
        receive_waiters: WaitQueue::new(),
    });
    (
        Sender {
            shared: Arc::clone(&shared),
        },
        Receiver { shared, waiter: None },
    )
}

#[derive(Debug)]
struct QueueState<T> {
    values: VecDeque<T>,
    capacity: Option<usize>,
    senders: usize,
    receivers: usize,
    closed: bool,
    high_watermark: usize,
}

impl<T> QueueState<T> {
    fn send_is_closed(&self) -> bool {
        // #[gamma::skip(logical.or_remove_right, reason = "The last receiver sets closed under this same state lock when receivers reaches zero.")]
        self.closed || self.receivers == 0
    }

    fn receive_is_closed(&self) -> bool {
        self.closed || self.senders == 0
    }

    fn has_send_capacity(&self) -> bool {
        self.capacity.is_none_or(|capacity| self.values.len() < capacity)
    }

    /// Makes room for one more value. A full bounded buffer doubles, but it
    /// never grows past the capacity of the channel.
    fn reserve_one(&mut self) {
        let len = self.values.len();
        if let Some(capacity) = self.capacity
            && len == self.values.capacity()
        {
            self.values.reserve_exact(len.max(1).min(capacity.saturating_sub(len)));
        }
    }
}

#[derive(Debug)]
struct QueueShared<T> {
    state: StateMutex<QueueState<T>>,
    send_waiters: WaitQueue,
    receive_waiters: WaitQueue,
}

impl<T> QueueShared<T> {
    fn state(&self) -> StateGuard<'_, QueueState<T>> {
        self.state.lock()
    }

    #[track_caller]
    fn record(&self, kind: EventKind) {
        telemetry::record(kind, std::ptr::from_ref(self).cast::<()>());
    }

    fn record_at(&self, kind: EventKind, location: &'static std::panic::Location<'static>) {
        telemetry::record_at(kind, std::ptr::from_ref(self).cast::<()>(), location);
    }

    fn record_without_location(&self, kind: EventKind) {
        telemetry::record_without_location(kind, std::ptr::from_ref(self).cast::<()>());
    }

    fn try_send(&self, value: T, location: &'static std::panic::Location<'static>) -> Result<(), (ErrorKind, T)> {
        let mut state = self.state();
        if state.send_is_closed() {
            return Err((ERROR_CLOSED, value));
        }
        if !state.has_send_capacity() {
            return Err((ERROR_FULL, value));
        }
        state.reserve_one();
        state.values.push_back(value);
        let len = state.values.len();
        let new_high_watermark = (len > state.high_watermark).then(|| {
            state.high_watermark = len;
            len
        });
        drop(state);
        self.record_at(EventKind::ChannelSend, location);
        if let Some(high_watermark) = new_high_watermark {
            telemetry::record_channel_high_watermark_at(std::ptr::from_ref(self).cast::<()>(), high_watermark, location);
        }
        self.receive_waiters.wake_one();
        Ok(())
    }

    fn try_receive(&self, location: &'static std::panic::Location<'static>) -> Result<T, Error> {
        let mut state = self.state();
        if let Some(value) = state.values.pop_front() {
            drop(state);
            self.record_at(EventKind::ChannelReceive, location);
            self.send_waiters.wake_one();
            return Ok(value);
        }
        if state.receive_is_closed() {
            Err(Error::without_value(ERROR_CLOSED))
        } else {
            Err(Error::without_value(ERROR_EMPTY))
        }
    }

    fn send_wait_complete(&self) -> bool {
        let state = self.state();
        state.send_is_closed() || state.has_send_capacity()
    }

    fn receive_wait_complete(&self) -> bool {
        let state = self.state();
        !state.values.is_empty() || state.receive_is_closed()
    }

    /// Takes `waiter` out of the send queue. If a receive already woke it,
    /// and space remains, the wake-up passes to the next waiting sender.
    fn cancel_send_wait(&self, waiter: &Arc<Waiter>) {
        if !self.send_waiters.cancel(waiter) && self.send_wait_complete() {
            self.send_waiters.wake_one();
        }
    }

    /// Takes `waiter` out of the receive queue. If a send already woke it,
    /// and values remain, the wake-up passes to the next waiting receiver.
    fn cancel_receive_wait(&self, waiter: &Arc<Waiter>) {
        if !self.receive_waiters.cancel(waiter) && self.receive_wait_complete() {
            self.receive_waiters.wake_one();
        }
    }

    #[track_caller]
    fn close(&self) -> bool {
        let closed = {
            let mut state = self.state();
            if state.closed {
                false
            } else {
                state.closed = true;
                true
            }
        };
        if closed {
            self.record(EventKind::ChannelClose);
            self.send_waiters.wake_all();
            self.receive_waiters.wake_all();
        }
        closed
    }
}

/// Sending endpoint of a queue channel.
pub struct Sender<T> {
    shared: Arc<QueueShared<T>>,
}

/// Prevents duplicate contention events when a readiness probe hands off to waiting.
#[derive(Clone, Copy)]
enum ContentionRecording {
    Pending,
    Recorded,
}

impl<T> Sender<T> {
    /// Sends `value`, waiting asynchronously while a bounded channel is full.
    ///
    /// Cancelling the returned future before completion leaves the value
    /// unsent and does not consume channel capacity.
    ///
    /// # Errors
    ///
    /// Returns [`Error`] with `value` if all receivers are gone or the
    /// channel was closed.
    #[track_caller]
    pub fn send_async(&self, value: T) -> impl Future<Output = Result<(), Error<T>>> {
        let location = std::panic::Location::caller();
        async move { self.send_with_recording_async(value, ContentionRecording::Pending, location).await }
    }

    async fn send_with_recording_async(
        &self,
        value: T,
        mut contention_recording: ContentionRecording,
        location: &'static std::panic::Location<'static>,
    ) -> Result<(), Error<T>> {
        let mut value = value;
        #[cfg(test)]
        let deadline = test_channel_deadline();
        loop {
            #[cfg(test)]
            assert_test_channel_progress(deadline, "queue send must make progress");
            match self.shared.try_send(value, location) {
                Ok(()) => return Ok(()),
                Err((ERROR_CLOSED, value)) => return Err(Error::with_value(ERROR_CLOSED, value)),
                Err((_code, returned)) => {
                    value = returned;
                    if matches!(contention_recording, ContentionRecording::Pending) {
                        self.shared.record_at(EventKind::ChannelSendContention, location);
                        contention_recording = ContentionRecording::Recorded;
                    }
                    QueueWait::send(&self.shared).await;
                }
            }
        }
    }

    /// Sends `value`, blocking the current thread while a bounded channel is full.
    ///
    /// This method must not run on an executor thread required to make progress
    /// on a task receiving from this channel.
    ///
    /// # Errors
    ///
    /// Returns [`Error`] with `value` if all receivers are gone or the
    /// channel was closed.
    #[track_caller]
    pub fn send(&self, value: T) -> Result<(), Error<T>> {
        let location = std::panic::Location::caller();
        self.send_with(value, |value| {
            block_on(self.send_with_recording_async(value, ContentionRecording::Recorded, location))
        })
    }

    // Records contention before waiting on a full channel. The callback must not
    // record that same event again if it retries the send asynchronously.
    #[track_caller]
    fn send_with(&self, value: T, wait: impl FnOnce(T) -> Result<(), Error<T>>) -> Result<(), Error<T>> {
        let location = std::panic::Location::caller();
        match self.shared.try_send(value, location) {
            Ok(()) => Ok(()),
            Err((ERROR_CLOSED, value)) => Err(Error::with_value(ERROR_CLOSED, value)),
            Err((code, value)) => {
                debug_assert_eq!(code, ERROR_FULL, "queue send reports only full or closed");
                self.shared.record_at(EventKind::ChannelSendContention, location);
                wait(value)
            }
        }
    }

    /// Attempts to send `value` without waiting.
    ///
    /// # Errors
    ///
    /// Returns an error when a bounded channel has no capacity or receivers no
    /// longer accept values.
    #[track_caller]
    pub fn try_send(&self, value: T) -> Result<(), Error<T>> {
        let location = std::panic::Location::caller();
        let result = self
            .shared
            .try_send(value, location)
            .map_err(|(code, value)| Error::with_value(code, value));
        if result.as_ref().is_err_and(Error::is_full) {
            self.shared.record_at(EventKind::ChannelSendContention, location);
        }
        result
    }

    /// Prevents future sends and wakes blocked channel operations.
    ///
    /// Values already buffered remain available to receivers. Returns `true`
    /// when this call closes the channel.
    #[must_use]
    #[track_caller]
    pub fn close(&self) -> bool {
        self.shared.close()
    }

    /// Returns whether receivers no longer accept new values.
    #[must_use]
    pub fn is_closed(&self) -> bool {
        self.shared.state().send_is_closed()
    }

    /// Returns the number of buffered values.
    #[must_use]
    pub fn len(&self) -> usize {
        self.shared.state().values.len()
    }

    /// Returns whether the channel contains no buffered values.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.shared.state().values.is_empty()
    }

    /// Returns the configured bound, or `None` for an unbounded channel.
    #[must_use]
    pub fn capacity(&self) -> Option<usize> {
        self.shared.state().capacity
    }
}

impl<T> Clone for Sender<T> {
    fn clone(&self) -> Self {
        self.shared.state().senders += 1;
        Self {
            shared: Arc::clone(&self.shared),
        }
    }
}

impl<T> Drop for Sender<T> {
    fn drop(&mut self) {
        let final_sender = {
            let mut state = self.shared.state();
            state.senders -= 1;
            state.senders == 0
        };
        if final_sender {
            self.shared.record_without_location(EventKind::ChannelClose);
            self.shared.receive_waiters.wake_all();
        }
    }
}

impl<T> fmt::Debug for Sender<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let state = self.shared.state();
        f.debug_struct("Sender")
            .field("len", &state.values.len())
            .field("capacity", &state.capacity)
            .field("closed", &state.send_is_closed())
            .finish_non_exhaustive()
    }
}

/// Receiving endpoint of a queue channel.
pub struct Receiver<T> {
    shared: Arc<QueueShared<T>>,
    /// The registration of [`Self::poll_recv`]. It stays between calls, so
    /// that a receiver that waits again does not allocate.
    waiter: Option<Arc<Waiter>>,
}

impl<T> Receiver<T> {
    /// Receives the next value, waiting asynchronously while the channel is empty.
    ///
    /// Buffered values remain available after the final sender is dropped.
    /// Cancelling the returned future does not consume a value.
    ///
    /// # Errors
    ///
    /// Returns [`Error`] after the channel closes and all buffered values
    /// have been received.
    #[track_caller]
    pub fn recv_async(&self) -> impl Future<Output = Result<T, Error>> {
        let location = std::panic::Location::caller();
        async move { self.recv_with_recording_async(ContentionRecording::Pending, location).await }
    }

    async fn recv_with_recording_async(
        &self,
        mut contention_recording: ContentionRecording,
        location: &'static std::panic::Location<'static>,
    ) -> Result<T, Error> {
        #[cfg(test)]
        let deadline = test_channel_deadline();
        loop {
            #[cfg(test)]
            assert_test_channel_progress(deadline, "queue receive must make progress");
            match self.shared.try_receive(location) {
                Ok(value) => return Ok(value),
                Err(error) => {
                    if error.is_closed() {
                        return Err(error);
                    }
                    debug_assert!(error.is_empty(), "queue receive reports only empty or closed");
                    if matches!(contention_recording, ContentionRecording::Pending) {
                        self.shared.record_at(EventKind::ChannelReceiveContention, location);
                        contention_recording = ContentionRecording::Recorded;
                    }
                    QueueWait::receive(&self.shared).await;
                }
            }
        }
    }

    /// Polls for the next value.
    ///
    /// While the channel is empty, the task of `cx` gets a wake-up when a value
    /// arrives or the channel closes.
    ///
    /// Use it in your own `poll` function, for example to check this channel
    /// and other sources in a fixed order. The receiver keeps its registration
    /// between calls, so repeated polls of an empty channel do not allocate.
    /// When a value arrives during a wait without waking this receiver, for
    /// example while it registers or while another receiver has the wake-up,
    /// the receiver gives up its registration, and its next wait allocates a
    /// new one. Only the waker from the most recent call gets the wake-up.
    ///
    /// With more than one receiver, a receiver that returned
    /// [`Poll::Pending`] can take the wake-up for the next value. Poll it
    /// again or drop it, so that the value can reach another receiver. Until
    /// then, do not let another task wait on this receiver with
    /// [`recv_async`](Self::recv_async) or [`recv`](Self::recv): the next
    /// wake-up goes to the waker of the last `poll_recv` call.
    ///
    /// # Errors
    ///
    /// Returns [`Error`] after the channel closes and all buffered values
    /// have been received.
    ///
    /// # Examples
    ///
    /// Pass on the context that your own poll function gets. A value that
    /// arrives later then wakes the task that awaits your future.
    ///
    /// ```
    /// use std::future::poll_fn;
    ///
    /// use performables::sync::channel::Receiver;
    ///
    /// // Waits for the next value, or returns `None` after the channel closes.
    /// async fn next(receiver: &mut Receiver<u32>) -> Option<u32> {
    ///     // `poll_fn` gives the closure the context of the task that awaits it.
    ///     poll_fn(|cx| receiver.poll_recv(cx).map(Result::ok)).await
    /// }
    /// ```
    ///
    /// This probe polls with a waker that does nothing, to show the result of
    /// each call:
    ///
    /// ```
    /// use std::task::{Context, Poll, Waker};
    ///
    /// use performables::sync::channel;
    ///
    /// # fn main() -> Result<(), Box<dyn std::error::Error>> {
    /// let (sender, mut receiver) = channel::bounded::<u32>(4);
    /// let mut cx = Context::from_waker(Waker::noop());
    ///
    /// assert!(receiver.poll_recv(&mut cx).is_pending());
    /// sender.try_send(7)?;
    /// assert_eq!(receiver.poll_recv(&mut cx), Poll::Ready(Ok(7)));
    /// # Ok(())
    /// # }
    /// ```
    #[expect(
        clippy::needless_pass_by_ref_mut,
        reason = "poll functions take `&mut Context` like `Future::poll`, so a caller passes on the context it got"
    )]
    #[track_caller]
    pub fn poll_recv(&mut self, cx: &mut Context<'_>) -> Poll<Result<T, Error>> {
        let location = std::panic::Location::caller();
        loop {
            match self.shared.try_receive(location) {
                Ok(value) => {
                    self.cancel_wait();
                    return Poll::Ready(Ok(value));
                }
                // A close wakes every queued receiver, so no registration is
                // left to take back.
                // #[gamma::skip(match_guard.always_false, tag = "timeout", reason = "A closed channel then looks empty. Its registration is retired at once, so poll_recv retries forever.")]
                Err(error) if error.is_closed() => return Poll::Ready(Err(error)),
                Err(_empty) => {}
            }
            let waiter = self.waiter.get_or_insert_with(|| Arc::new(Waiter::new()));
            waiter.register(cx.waker());
            // A queued waiter still gets the next wake-up, now with the new waker.
            if waiter.is_queued() {
                return Poll::Pending;
            }
            self.shared.record_at(EventKind::ChannelReceiveContention, location);
            // #[gamma::skip(cond.always_false, tag = "timeout", reason = "A queued waiter then never returns Pending. poll_recv drops it and queues a new one on every turn of the loop, without end.")]
            // #[gamma::skip(cond.negate, unary.remove_not, tag = "outofmem", reason = "A queued waiter then never returns Pending. poll_recv drops it and queues a new one on every turn of the loop, without end.")]
            if !self
                .shared
                .receive_waiters
                .enqueue_if_needed(waiter, || self.shared.receive_wait_complete())
            {
                return Poll::Pending;
            }
            // A value or a close arrived during the registration, so the queue
            // retired the waiter. Read the channel again, and use a new waiter
            // for the next wait.
            self.waiter = None;
        }
    }

    /// Takes back a registration that a value made unneeded, so that it cannot
    /// take the wake-up for a value that another receiver waits for.
    fn cancel_wait(&mut self) {
        if let Some(waiter) = self.waiter.take_if(|waiter| waiter.is_queued()) {
            self.shared.cancel_receive_wait(&waiter);
        }
    }

    /// Receives the next value, blocking the current thread while the channel is empty.
    ///
    /// This method must not run on an executor thread required to make progress
    /// on a task sending to this channel.
    ///
    /// # Errors
    ///
    /// Returns [`Error`] after the channel closes and all buffered values
    /// have been received.
    #[track_caller]
    pub fn recv(&self) -> Result<T, Error> {
        let location = std::panic::Location::caller();
        match self.try_recv() {
            Err(error) if error.is_empty() => block_on(self.recv_with_recording_async(ContentionRecording::Recorded, location)),
            result => result,
        }
    }

    /// Receives the next value, blocking for at most `timeout`.
    ///
    /// # Errors
    ///
    /// Returns an error if the deadline expires or the channel closes while
    /// drained.
    #[track_caller]
    pub fn recv_timeout(&self, timeout: Duration) -> Result<T, Error> {
        let location = std::panic::Location::caller();
        let deadline = Timeout::new(timeout);
        match self.try_recv() {
            Err(error) if error.is_empty() => {}
            result => return result,
        }
        // Preserve both the original timeout budget and the first contention event.
        match block_on_until(self.recv_with_recording_async(ContentionRecording::Recorded, location), deadline) {
            Some(Ok(value)) => Ok(value),
            Some(Err(error)) => Err(error),
            None => Err(Error::without_value(ERROR_TIMEOUT)),
        }
    }

    /// Attempts to receive the next value without waiting.
    ///
    /// # Errors
    ///
    /// Returns an error when no value is currently buffered.
    #[track_caller]
    pub fn try_recv(&self) -> Result<T, Error> {
        let location = std::panic::Location::caller();
        let result = self.shared.try_receive(location);
        if result.as_ref().is_err_and(Error::is_empty) {
            self.shared.record_at(EventKind::ChannelReceiveContention, location);
        }
        result
    }

    /// Prevents future sends and wakes blocked senders.
    ///
    /// Values already buffered remain available to all receiver clones.
    /// Returns `true` when this call closes the channel.
    #[must_use]
    #[track_caller]
    pub fn close(&self) -> bool {
        self.shared.close()
    }

    /// Returns whether no additional values can be sent.
    #[must_use]
    pub fn is_closed(&self) -> bool {
        self.shared.state().receive_is_closed()
    }

    /// Returns the number of buffered values.
    #[must_use]
    pub fn len(&self) -> usize {
        self.shared.state().values.len()
    }

    /// Returns whether the channel contains no buffered values.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.shared.state().values.is_empty()
    }

    /// Returns the configured bound, or `None` for an unbounded channel.
    #[must_use]
    pub fn capacity(&self) -> Option<usize> {
        self.shared.state().capacity
    }
}

impl<T> Clone for Receiver<T> {
    fn clone(&self) -> Self {
        self.shared.state().receivers += 1;
        Self {
            shared: Arc::clone(&self.shared),
            waiter: None,
        }
    }
}

impl<T> Drop for Receiver<T> {
    fn drop(&mut self) {
        // Count the receiver out before the cancel below, which can run waker
        // code. A waker that panics then cannot leave the channel open with
        // no receiver.
        let (final_receiver, buffered) = {
            let mut state = self.shared.state();
            state.receivers -= 1;
            if state.receivers == 0 {
                state.closed = true;
                (true, Some(std::mem::take(&mut state.values)))
            } else {
                (false, None)
            }
        };
        if let Some(waiter) = self.waiter.take() {
            self.shared.cancel_receive_wait(&waiter);
        }
        if final_receiver {
            self.shared.record_without_location(EventKind::ChannelClose);
            self.shared.send_waiters.wake_all();
            drop(buffered);
        }
    }
}

impl<T> fmt::Debug for Receiver<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let state = self.shared.state();
        f.debug_struct("Receiver")
            .field("len", &state.values.len())
            .field("capacity", &state.capacity)
            .field("closed", &state.receive_is_closed())
            .finish_non_exhaustive()
    }
}

#[derive(Clone, Copy, Debug)]
enum QueueWaitKind {
    Send,
    Receive,
}

#[derive(Debug)]
struct QueueWait<'a, T> {
    shared: &'a QueueShared<T>,
    kind: QueueWaitKind,
    waiter: Option<Arc<Waiter>>,
}

impl<'a, T> QueueWait<'a, T> {
    fn send(shared: &'a QueueShared<T>) -> Self {
        Self {
            shared,
            kind: QueueWaitKind::Send,
            waiter: None,
        }
    }

    fn receive(shared: &'a QueueShared<T>) -> Self {
        Self {
            shared,
            kind: QueueWaitKind::Receive,
            waiter: None,
        }
    }

    fn complete(&self) -> bool {
        match self.kind {
            QueueWaitKind::Send => self.shared.send_wait_complete(),
            QueueWaitKind::Receive => self.shared.receive_wait_complete(),
        }
    }

    fn waiters(&self) -> &WaitQueue {
        match self.kind {
            QueueWaitKind::Send => &self.shared.send_waiters,
            QueueWaitKind::Receive => &self.shared.receive_waiters,
        }
    }

    fn poll_registered(&mut self, cx: &Context<'_>) -> Poll<()> {
        let waiter = Arc::clone(self.waiter.get_or_insert_with(|| Arc::new(Waiter::new())));
        waiter.register(cx.waker());
        if self.waiters().enqueue_if_needed(&waiter, || self.complete()) {
            self.waiter.take();
            Poll::Ready(())
        } else {
            Poll::Pending
        }
    }
}

impl<T> Future for QueueWait<'_, T> {
    type Output = ();

    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        if self.complete() {
            return Poll::Ready(());
        }
        self.poll_registered(cx)
    }
}

impl<T> Drop for QueueWait<'_, T> {
    fn drop(&mut self) {
        if let Some(waiter) = &self.waiter {
            match self.kind {
                QueueWaitKind::Send => self.shared.cancel_send_wait(waiter),
                QueueWaitKind::Receive => self.shared.cancel_receive_wait(waiter),
            }
        }
    }
}

/// Creates a channel that transfers at most one value.
pub fn oneshot<T>() -> (OneshotSender<T>, OneshotReceiver<T>) {
    let shared = Arc::new(OneshotShared {
        state: StateMutex::new(OneshotState {
            value: None,
            sender_alive: true,
            receiver_alive: true,
        }),
        receiver_waiters: WaitQueue::new(),
    });
    (
        OneshotSender {
            shared: Arc::clone(&shared),
            active: true,
        },
        OneshotReceiver {
            shared,
            waiter: None,
            active: true,
            contention_recorded: false,
            poll_location: None,
        },
    )
}

#[derive(Debug)]
struct OneshotState<T> {
    value: Option<T>,
    sender_alive: bool,
    receiver_alive: bool,
}

#[derive(Debug)]
struct OneshotShared<T> {
    state: StateMutex<OneshotState<T>>,
    receiver_waiters: WaitQueue,
}

impl<T> OneshotShared<T> {
    fn state(&self) -> StateGuard<'_, OneshotState<T>> {
        self.state.lock()
    }

    fn receiver_ready(&self) -> bool {
        let state = self.state();
        state.value.is_some() || !state.sender_alive
    }
}

/// Sending endpoint of a oneshot channel.
pub struct OneshotSender<T> {
    shared: Arc<OneshotShared<T>>,
    active: bool,
}

impl<T> OneshotSender<T> {
    /// Sends the channel's value, returning it if the receiver was cancelled.
    ///
    /// # Errors
    ///
    /// Returns [`Error`] with `value` if the receiver was dropped.
    #[track_caller]
    pub fn send(mut self, value: T) -> Result<(), Error<T>> {
        let mut state = self.shared.state();
        self.active = false;
        state.sender_alive = false;
        if !state.receiver_alive {
            return Err(Error::with_value(ERROR_CLOSED, value));
        }
        state.value = Some(value);
        drop(state);
        telemetry::record(EventKind::ChannelSend, std::ptr::from_ref(&*self.shared).cast::<()>());
        self.shared.receiver_waiters.wake_all();
        Ok(())
    }

    /// Returns whether the receiver has been dropped.
    #[must_use]
    pub fn is_closed(&self) -> bool {
        !self.shared.state().receiver_alive
    }
}

impl<T> Drop for OneshotSender<T> {
    fn drop(&mut self) {
        if !self.active {
            return;
        }
        self.shared.state().sender_alive = false;
        telemetry::record_without_location(EventKind::ChannelClose, std::ptr::from_ref(&*self.shared).cast::<()>());
        self.shared.receiver_waiters.wake_all();
    }
}

impl<T> fmt::Debug for OneshotSender<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("OneshotSender")
            .field("closed", &self.is_closed())
            .finish_non_exhaustive()
    }
}

/// Receiving endpoint and future of a oneshot channel.
///
/// The receiver can be awaited directly. Dropping it cancels the channel and
/// causes [`OneshotSender::send`] to return the unsent value.
#[must_use = "dropping the receiver cancels the oneshot channel"]
pub struct OneshotReceiver<T> {
    shared: Arc<OneshotShared<T>>,
    waiter: Option<Arc<Waiter>>,
    active: bool,
    contention_recorded: bool,
    poll_location: Option<&'static std::panic::Location<'static>>,
}

impl<T> OneshotReceiver<T> {
    /// Blocks the current thread until the value arrives or the sender is dropped.
    ///
    /// # Errors
    ///
    /// Returns [`Error`] if the sender is dropped without sending.
    #[track_caller]
    pub fn recv(mut self) -> Result<T, Error> {
        let location = std::panic::Location::caller();
        if let Some(result) = self.take_result(location) {
            return result;
        }
        block_on(OneshotWait {
            receiver: &mut self,
            location,
        })
    }

    /// Blocks for at most `timeout` until the value arrives.
    ///
    /// # Errors
    ///
    /// Returns an error if the deadline expires or the sender drops without
    /// sending.
    #[track_caller]
    pub fn recv_timeout(mut self, timeout: Duration) -> Result<T, Error> {
        let location = std::panic::Location::caller();
        let deadline = Timeout::new(timeout);
        if let Some(result) = self.take_result(location) {
            return result;
        }
        match block_on_until(
            OneshotWait {
                receiver: &mut self,
                location,
            },
            deadline,
        ) {
            Some(Ok(value)) => Ok(value),
            Some(Err(error)) => Err(error),
            None => Err(Error::without_value(ERROR_TIMEOUT)),
        }
    }

    /// Attempts to receive the value without waiting.
    ///
    /// # Errors
    ///
    /// Returns an error before the sender completes or if it drops without
    /// sending.
    #[track_caller]
    pub fn try_recv(&mut self) -> Result<T, Error> {
        let location = std::panic::Location::caller();
        match self.take_result(location) {
            Some(Ok(value)) => Ok(value),
            Some(Err(error)) => Err(error),
            None => {
                if self.contention_recorded {
                    return Err(Error::without_value(ERROR_EMPTY));
                }
                telemetry::record_at(
                    EventKind::ChannelReceiveContention,
                    std::ptr::from_ref(&*self.shared).cast::<()>(),
                    location,
                );
                self.contention_recorded = true;
                Err(Error::without_value(ERROR_EMPTY))
            }
        }
    }

    /// Returns whether the sender was dropped without sending.
    #[must_use]
    pub fn is_closed(&self) -> bool {
        let state = self.shared.state();
        !state.sender_alive && state.value.is_none()
    }

    fn take_result(&mut self, location: &'static std::panic::Location<'static>) -> Option<Result<T, Error>> {
        let mut state = self.shared.state();
        if let Some(value) = state.value.take() {
            self.active = false;
            state.receiver_alive = false;
            drop(state);
            if let Some(waiter) = self.waiter.take() {
                self.shared.receiver_waiters.cancel(&waiter);
            }
            telemetry::record_at(EventKind::ChannelReceive, std::ptr::from_ref(&*self.shared).cast::<()>(), location);
            telemetry::record_at(EventKind::ChannelClose, std::ptr::from_ref(&*self.shared).cast::<()>(), location);
            return Some(Ok(value));
        }
        if !state.sender_alive {
            self.active = false;
            state.receiver_alive = false;
            drop(state);
            if let Some(waiter) = self.waiter.take() {
                self.shared.receiver_waiters.cancel(&waiter);
            }
            return Some(Err(Error::without_value(ERROR_CLOSED)));
        }
        None
    }

    fn poll_at(&mut self, cx: &Context<'_>, location: &'static std::panic::Location<'static>) -> Poll<Result<T, Error>> {
        if let Some(result) = self.take_result(location) {
            return Poll::Ready(result);
        }
        if self.contention_recorded {
            return self.poll_waiter(cx, location);
        }
        telemetry::record_at(
            EventKind::ChannelReceiveContention,
            std::ptr::from_ref(&*self.shared).cast::<()>(),
            location,
        );
        self.contention_recorded = true;
        self.poll_waiter(cx, location)
    }
}

struct OneshotWait<'a, T> {
    receiver: &'a mut OneshotReceiver<T>,
    location: &'static std::panic::Location<'static>,
}

impl<T> Future for OneshotWait<'_, T> {
    type Output = Result<T, Error>;

    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        let location = self.location;
        self.receiver.poll_at(cx, location)
    }
}

impl<T> Future for OneshotReceiver<T> {
    type Output = Result<T, Error>;

    #[track_caller]
    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        let location = *self.poll_location.get_or_insert(std::panic::Location::caller());
        self.poll_at(cx, location)
    }
}

impl<T> OneshotReceiver<T> {
    fn poll_waiter(&mut self, cx: &Context<'_>, location: &'static std::panic::Location<'static>) -> Poll<Result<T, Error>> {
        let waiter = Arc::clone(self.waiter.get_or_insert_with(|| Arc::new(Waiter::new())));
        waiter.register(cx.waker());
        if self
            .shared
            .receiver_waiters
            .enqueue_if_needed(&waiter, || self.shared.receiver_ready())
        {
            // #[gamma::skip(stmt.delete_call, reason = "enqueue_if_needed already removed and deactivated this waiter; take_result also takes it on either terminal result.")]
            self.waiter.take();
            self.take_result(location).map_or(Poll::Pending, Poll::Ready)
        } else {
            Poll::Pending
        }
    }
}

impl<T> Drop for OneshotReceiver<T> {
    fn drop(&mut self) {
        if let Some(waiter) = &self.waiter {
            self.shared.receiver_waiters.cancel(waiter);
        }
        if !self.active {
            return;
        }
        let value = {
            let mut state = self.shared.state();
            state.receiver_alive = false;
            state.value.take()
        };
        telemetry::record_without_location(EventKind::ChannelClose, std::ptr::from_ref(&*self.shared).cast::<()>());
        drop(value);
    }
}

impl<T> fmt::Debug for OneshotReceiver<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("OneshotReceiver")
            .field("closed", &self.is_closed())
            .finish_non_exhaustive()
    }
}

/// Creates a latest-value channel initialized with `initial`.
///
/// Endpoints support cross-thread use when `T: Send`. Value borrows are
/// exclusive, including between readers; keep borrowed guards short. Endpoint
/// cloning, subscription and change checks do not acquire the value lock.
#[must_use]
pub fn watch<T>(initial: T) -> (WatchSender<T>, WatchReceiver<T>) {
    let shared = Arc::new(WatchShared {
        state: StateMutex::new(WatchState { value: initial }),
        status: WatchAtomic(AtomicU64::new(0)),
        senders: WatchAtomic(AtomicUsize::new(1)),
        receivers: WatchAtomic(AtomicUsize::new(1)),
        receiver_waiters: Broadcast::new(),
    });
    (
        WatchSender {
            shared: Arc::clone(&shared),
        },
        WatchReceiver {
            shared,
            observed: AtomicU64::new(0),
        },
    )
}

#[derive(Debug)]
struct WatchState<T> {
    value: T,
}

const WATCH_CLOSED: u64 = 1;
const WATCH_CHANGED: u64 = 2;

// Keep read-mostly publication separate from endpoint-count RMW traffic.
// The measured Windows/Linux hosts have 64-byte cache lines.
#[derive(Debug)]
#[repr(align(64))]
struct WatchAtomic<T>(T);

#[derive(Debug)]
// The value mutex owns access to T; release status updates publish completed
// replacements and acquire status reads observe them before borrowing. The final
// sender's AcqRel decrement joins earlier sender drops before publishing closure
// in that same status word, so closure cannot hide the last value.
//
// Endpoint increments only count an already-owned Arc and can be relaxed. Their
// AcqRel decrements order final-endpoint observations; they do not protect T.
// Each receiver's observed-version AcqRel CAS claims a version once across shared
// polls; acquire failure reads adopt the winning claim. Value access still locks.
struct WatchShared<T> {
    state: StateMutex<WatchState<T>>,
    status: WatchAtomic<AtomicU64>,
    senders: WatchAtomic<AtomicUsize>,
    receivers: WatchAtomic<AtomicUsize>,
    receiver_waiters: Broadcast,
}

impl<T> WatchShared<T> {
    fn state(&self) -> StateGuard<'_, WatchState<T>> {
        self.state.lock()
    }

    fn status(&self) -> u64 {
        self.status.0.load(Ordering::Acquire)
    }

    fn publish(&self) {
        // The low bit records closure; adding two wraps the version without
        // changing that bit. Writers still serialize the generic value.
        self.status.0.fetch_add(WATCH_CHANGED, Ordering::Release);
    }
}

/// Sending endpoint of a latest-value watch channel.
pub struct WatchSender<T> {
    shared: Arc<WatchShared<T>>,
}

impl<T> WatchSender<T> {
    /// Replaces the latest value, returning it unchanged if there are no receivers.
    ///
    /// # Errors
    ///
    /// Returns [`Error`] with `value` when no receivers remain.
    #[track_caller]
    pub fn send(&self, value: T) -> Result<(), Error<T>> {
        let mut state = self.shared.state();
        if self.shared.receivers.0.load(Ordering::Acquire) == 0 {
            return Err(Error::with_value(ERROR_CLOSED, value));
        }
        let previous = std::mem::replace(&mut state.value, value);
        self.shared.publish();
        drop(state);
        telemetry::record(EventKind::ChannelSend, std::ptr::from_ref(&*self.shared).cast::<()>());
        self.shared.receiver_waiters.wake_all();
        drop(previous);
        Ok(())
    }

    /// Replaces and returns the previous value even when there are no receivers.
    #[track_caller]
    pub fn send_replace(&self, value: T) -> T {
        let mut state = self.shared.state();
        let previous = std::mem::replace(&mut state.value, value);
        self.shared.publish();
        drop(state);
        telemetry::record(EventKind::ChannelSend, std::ptr::from_ref(&*self.shared).cast::<()>());
        self.shared.receiver_waiters.wake_all();
        previous
    }

    /// Modifies the latest value and notifies receivers.
    ///
    /// The closure executes while the value is locked and must not re-enter
    /// operations on this channel.
    #[track_caller]
    pub fn send_modify(&self, modify: impl FnOnce(&mut T)) {
        let mut state = self.shared.state();
        modify(&mut state.value);
        self.shared.publish();
        drop(state);
        telemetry::record(EventKind::ChannelSend, std::ptr::from_ref(&*self.shared).cast::<()>());
        self.shared.receiver_waiters.wake_all();
    }

    /// Borrows the latest value.
    ///
    /// Holding the returned guard blocks other value borrows and sender updates.
    #[must_use]
    #[track_caller]
    pub fn borrow(&self) -> WatchRef<'_, T> {
        telemetry::record(EventKind::ChannelReceive, std::ptr::from_ref(&*self.shared).cast::<()>());
        WatchRef {
            guard: self.shared.state(),
        }
    }

    /// Creates a receiver that initially considers the current value observed.
    #[must_use]
    pub fn subscribe(&self) -> WatchReceiver<T> {
        // Clone Arc first: its overflow guard bounds the logical endpoint count.
        let shared = Arc::clone(&self.shared);
        shared.receivers.0.fetch_add(1, Ordering::Relaxed);
        let version = shared.status() & !WATCH_CLOSED;
        WatchReceiver {
            shared,
            observed: AtomicU64::new(version),
        }
    }

    /// Returns whether all receivers have been dropped.
    #[must_use]
    pub fn is_closed(&self) -> bool {
        self.shared.receivers.0.load(Ordering::Acquire) == 0
    }
}

impl<T> Clone for WatchSender<T> {
    fn clone(&self) -> Self {
        let shared = Arc::clone(&self.shared);
        shared.senders.0.fetch_add(1, Ordering::Relaxed);
        Self { shared }
    }
}

impl<T> Drop for WatchSender<T> {
    fn drop(&mut self) {
        if self.shared.senders.0.fetch_sub(1, Ordering::AcqRel) == 1 {
            // Version and closure share one snapshot, so closure cannot hide
            // the final unobserved value published by a preceding sender.
            self.shared.status.0.fetch_or(WATCH_CLOSED, Ordering::Release);
            telemetry::record_without_location(EventKind::ChannelClose, std::ptr::from_ref(&*self.shared).cast::<()>());
            self.shared.receiver_waiters.wake_all();
        }
    }
}

impl<T> fmt::Debug for WatchSender<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("WatchSender")
            .field("closed", &self.is_closed())
            .finish_non_exhaustive()
    }
}

/// Receiving endpoint of a latest-value watch channel.
///
/// Each receiver clone maintains an independent observed version.
pub struct WatchReceiver<T> {
    shared: Arc<WatchShared<T>>,
    observed: AtomicU64,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum WatchChange {
    Version(u64),
    Closed,
    Pending,
}

impl<T> WatchReceiver<T> {
    /// Borrows the latest value without marking its version observed.
    ///
    /// Holding the returned guard blocks other value borrows and sender updates.
    #[track_caller]
    pub fn borrow(&self) -> WatchRef<'_, T> {
        telemetry::record(EventKind::ChannelReceive, std::ptr::from_ref(&*self.shared).cast::<()>());
        WatchRef {
            guard: self.shared.state(),
        }
    }

    /// Borrows the latest value and marks its version observed.
    ///
    /// Holding the returned guard blocks other value borrows and sender updates.
    #[track_caller]
    pub fn borrow_and_update(&self) -> WatchRef<'_, T> {
        let guard = self.shared.state();
        self.observed.store(self.shared.status() & !WATCH_CLOSED, Ordering::Release);
        telemetry::record(EventKind::ChannelReceive, std::ptr::from_ref(&*self.shared).cast::<()>());
        WatchRef { guard }
    }

    /// Returns whether a newer version is available.
    ///
    /// A final unobserved value is reported before channel closure.
    ///
    /// # Errors
    ///
    /// Returns [`Error`] when all senders are gone and no newer
    /// version remains unobserved.
    pub fn has_changed(&self) -> Result<bool, Error> {
        match self.change_status() {
            WatchChange::Version(_) => Ok(true),
            WatchChange::Closed => Err(Error::without_value(ERROR_CLOSED)),
            WatchChange::Pending => Ok(false),
        }
    }

    /// Waits asynchronously for a newer version and marks it observed.
    ///
    /// # Errors
    ///
    /// Returns [`Error`] when all senders are gone and no newer
    /// version remains unobserved.
    #[track_caller]
    pub fn changed_async(&self) -> impl Future<Output = Result<(), Error>> {
        let location = std::panic::Location::caller();
        async move { self.changed_with_recording_async(ContentionRecording::Pending, location).await }
    }

    async fn changed_with_recording_async(
        &self,
        mut contention_recording: ContentionRecording,
        location: &'static std::panic::Location<'static>,
    ) -> Result<(), Error> {
        #[cfg(test)]
        let deadline = test_channel_deadline();
        loop {
            #[cfg(test)]
            assert_test_channel_progress(deadline, "watch receive must make progress");
            if let Some(result) = self.try_changed(location) {
                return result;
            }
            if matches!(contention_recording, ContentionRecording::Pending) {
                telemetry::record_at(
                    EventKind::ChannelReceiveContention,
                    std::ptr::from_ref(&*self.shared).cast::<()>(),
                    location,
                );
                contention_recording = ContentionRecording::Recorded;
            }
            WatchChanged {
                receiver: self,
                registration: None,
            }
            .await;
        }
    }

    /// Waits asynchronously until `predicate` accepts the latest value and returns it borrowed.
    ///
    /// Every value examined by the predicate is considered observed. The
    /// predicate executes while the value is locked and must not re-enter
    /// operations on this channel. Holding the returned guard blocks updates.
    ///
    /// # Errors
    ///
    /// Returns [`Error`] when all senders are gone and the final value
    /// does not satisfy `predicate`.
    #[track_caller]
    pub fn wait_for_async(&self, mut predicate: impl FnMut(&T) -> bool) -> impl Future<Output = Result<WatchRef<'_, T>, Error>> {
        let location = std::panic::Location::caller();
        async move {
            loop {
                {
                    let state = self.shared.state();
                    let status = self.shared.status();
                    self.observed.store(status & !WATCH_CLOSED, Ordering::Release);
                    if predicate(&state.value) {
                        telemetry::record_at(EventKind::ChannelReceive, std::ptr::from_ref(&*self.shared).cast::<()>(), location);
                        return Ok(WatchRef { guard: state });
                    }
                    // #[gamma::skip(cond.always_false, reason = "changed_async immediately reports the same closed error when there is no unseen version.")]
                    if status & WATCH_CLOSED != 0 {
                        return Err(Error::without_value(ERROR_CLOSED));
                    }
                }
                self.changed_with_recording_async(ContentionRecording::Pending, location).await?;
            }
        }
    }

    /// Blocks the current thread until a newer version is available.
    ///
    /// # Errors
    ///
    /// Returns [`Error`] when all senders are gone and no newer
    /// version remains unobserved.
    #[track_caller]
    pub fn changed(&self) -> Result<(), Error> {
        self.changed_before_wait(|| {})
    }

    #[track_caller]
    fn changed_before_wait(&self, before_wait: impl FnOnce()) -> Result<(), Error> {
        let location = std::panic::Location::caller();
        if let Some(result) = self.try_changed(location) {
            return result;
        }
        telemetry::record_at(
            EventKind::ChannelReceiveContention,
            std::ptr::from_ref(&*self.shared).cast::<()>(),
            location,
        );
        // #[gamma::skip(stmt.delete_call, tag = "timeout", reason = "Windows CI mutant 8f1d8b00bd4a: removing the injected handoff prevents the controlled send and exceeded the test timeout")]
        before_wait();
        block_on(self.changed_with_recording_async(ContentionRecording::Recorded, location))
    }

    fn try_changed(&self, location: &'static std::panic::Location<'static>) -> Option<Result<(), Error>> {
        match self.observe_change() {
            WatchChange::Version(_) => {
                telemetry::record_at(EventKind::ChannelReceive, std::ptr::from_ref(&*self.shared).cast::<()>(), location);
                Some(Ok(()))
            }
            WatchChange::Closed => Some(Err(Error::without_value(ERROR_CLOSED))),
            WatchChange::Pending => None,
        }
    }

    /// Returns whether all senders have been dropped.
    #[must_use]
    pub fn is_closed(&self) -> bool {
        self.shared.status() & WATCH_CLOSED != 0
    }

    fn change_ready(&self) -> bool {
        self.change_status() != WatchChange::Pending
    }

    fn change_status(&self) -> WatchChange {
        let status = self.shared.status();
        let version = status & !WATCH_CLOSED;
        match (version == self.observed.load(Ordering::Acquire), status & WATCH_CLOSED) {
            (false, _) => WatchChange::Version(version),
            (true, WATCH_CLOSED) => WatchChange::Closed,
            (true, _) => WatchChange::Pending,
        }
    }

    fn observe_change(&self) -> WatchChange {
        let mut observed = self.observed.load(Ordering::Acquire);
        loop {
            let status = self.shared.status();
            let version = status & !WATCH_CLOSED;
            if version == observed {
                return if status & WATCH_CLOSED != 0 {
                    WatchChange::Closed
                } else {
                    WatchChange::Pending
                };
            }
            // One shared receiver may be polled from multiple threads. Claim
            // its version once without overwriting another observer's progress.
            match self
                .observed
                .compare_exchange_weak(observed, version, Ordering::AcqRel, Ordering::Acquire)
            {
                Ok(_) => return WatchChange::Version(version),
                Err(current) => observed = current,
            }
        }
    }
}

impl<T> Clone for WatchReceiver<T> {
    fn clone(&self) -> Self {
        let shared = Arc::clone(&self.shared);
        shared.receivers.0.fetch_add(1, Ordering::Relaxed);
        Self {
            shared,
            observed: AtomicU64::new(self.observed.load(Ordering::Acquire)),
        }
    }
}

impl<T> Drop for WatchReceiver<T> {
    fn drop(&mut self) {
        let remaining_receivers = self.shared.receivers.0.fetch_sub(1, Ordering::AcqRel) - 1;
        #[expect(clippy::single_match, reason = "only the transition to zero emits channel-close telemetry")]
        match remaining_receivers {
            0 => telemetry::record_without_location(EventKind::ChannelClose, std::ptr::from_ref(&*self.shared).cast::<()>()),
            _ => {}
        }
    }
}

impl<T> fmt::Debug for WatchReceiver<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("WatchReceiver")
            .field("closed", &self.is_closed())
            .field("changed", &self.has_changed().unwrap_or(false))
            .finish_non_exhaustive()
    }
}

#[derive(Debug)]
struct WatchChanged<'a, T> {
    receiver: &'a WatchReceiver<T>,
    registration: Option<BroadcastRegistration>,
}

impl<T> Future for WatchChanged<'_, T> {
    type Output = ();

    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        if self.receiver.change_ready() {
            return Poll::Ready(());
        }
        let receiver = self.receiver;
        if receiver
            .shared
            .receiver_waiters
            .register(&mut self.registration, cx.waker(), || receiver.change_ready())
        {
            Poll::Ready(())
        } else {
            Poll::Pending
        }
    }
}

impl<T> Drop for WatchChanged<'_, T> {
    fn drop(&mut self) {
        if let Some(registration) = self.registration.take() {
            self.receiver.shared.receiver_waiters.cancel(registration);
        }
    }
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
fn test_channel_deadline() -> Option<std::time::Instant> {
    (!testing_aids::is_mutation_testing()).then(|| std::time::Instant::now() + Duration::from_secs(if cfg!(miri) { 120 } else { 2 }))
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
fn assert_test_channel_progress(deadline: Option<std::time::Instant>, message: &str) {
    if let Some(deadline) = deadline {
        assert!(std::time::Instant::now() < deadline, "{message}");
    }
    std::thread::yield_now();
}

/// Guard that borrows the current value of a watch channel.
///
/// Holding this guard blocks other value borrows and updates through [`WatchSender`].
pub struct WatchRef<'a, T> {
    guard: StateGuard<'a, WatchState<T>>,
}

impl<T> Deref for WatchRef<'_, T> {
    type Target = T;

    fn deref(&self) -> &Self::Target {
        &self.guard.value
    }
}

impl<T: fmt::Debug> fmt::Debug for WatchRef<'_, T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Debug::fmt(&self.guard.value, f)
    }
}

impl<T: fmt::Display> fmt::Display for WatchRef<'_, T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(&self.guard.value, f)
    }
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    #[test]
    fn ready_queue_wait_skips_registration_at_its_initial_readiness_check() {
        let (sender, _receiver) = super::bounded::<u32>(1);
        let mut waiting = std::pin::pin!(super::QueueWait::send(&sender.shared));
        crate::sync::effects::take();
        assert!(
            waiting
                .as_mut()
                .poll(&mut std::task::Context::from_waker(std::task::Waker::noop()))
                .is_ready()
        );
        assert_eq!(crate::sync::effects::take().locks, 1);
    }

    #[test]
    fn closed_watch_changed_skips_shard_registration_at_its_initial_check() {
        let (sender, receiver) = super::watch(7_u32);
        drop(sender);
        let mut waiting = std::pin::pin!(super::WatchChanged {
            receiver: &receiver,
            registration: None,
        });
        crate::sync::effects::take();
        assert!(
            waiting
                .as_mut()
                .poll(&mut std::task::Context::from_waker(std::task::Waker::noop()))
                .is_ready()
        );
        assert_eq!(crate::sync::effects::take().locks, 0);
    }

    #[test]
    fn queue_waits_wake_when_capacity_or_a_value_becomes_available() {
        let (sender, receiver) = bounded(1);
        // The send and receive calls invoke this waker inline.
        let counter = Arc::new(WakeCounter::default());
        let waker = Waker::from(Arc::clone(&counter));
        let mut context = Context::from_waker(&waker);
        let mut reading = std::pin::pin!(QueueWait::receive(&sender.shared));
        assert!(reading.as_mut().poll(&mut context).is_pending());
        assert_eq!(counter.0.load(Ordering::Relaxed), 0);

        sender.try_send(7).unwrap();
        assert_eq!(counter.0.load(Ordering::Relaxed), 1);
        assert!(reading.as_mut().poll(&mut context).is_ready());
        let mut writing = std::pin::pin!(QueueWait::send(&sender.shared));
        assert!(writing.as_mut().poll(&mut context).is_pending());
        assert_eq!(counter.0.load(Ordering::Relaxed), 1);

        assert_eq!(receiver.try_recv().unwrap(), 7);
        assert_eq!(counter.0.load(Ordering::Relaxed), 2);
        assert!(writing.as_mut().poll(&mut context).is_ready());
    }

    #[test]
    #[cfg(any(test, feature = "seismograph"))]
    fn blocking_send_records_contention_before_waiting() {
        use seismograph::recorder::event::EventKind as RecordedEventKind;

        crate::telemetry_test_util::enable_recording();
        let (sender, receiver) = bounded(1);
        sender.try_send(7).unwrap();
        let before = crate::telemetry_test_util::recorded_test_events(RecordedEventKind::ChannelSendContention);

        sender
            .send_with(11, |value| {
                assert_eq!(
                    crate::telemetry_test_util::recorded_test_events(RecordedEventKind::ChannelSendContention),
                    before + 1
                );
                assert_eq!(receiver.try_recv().unwrap(), 7);
                sender.try_send(value)
            })
            .unwrap();
        assert_eq!(receiver.try_recv().unwrap(), 11);
    }

    #[test]
    fn watch_wait_registers_until_update_and_reports_close_without_waiting() {
        let (sender, receiver) = watch(7);
        // send_replace invokes this waker before it returns.
        let counter = Arc::new(WakeCounter::default());
        let waker = Waker::from(Arc::clone(&counter));
        let mut context = Context::from_waker(&waker);
        let mut wait = std::pin::pin!(WatchChanged {
            receiver: &receiver,
            registration: None,
        });
        assert!(receiver.try_changed(std::panic::Location::caller()).is_none());
        assert!(wait.as_mut().poll(&mut context).is_pending());

        sender.send_replace(11);
        assert_eq!(counter.0.load(Ordering::Relaxed), 1);
        assert!(wait.as_mut().poll(&mut context).is_ready());
        assert!(matches!(receiver.try_changed(std::panic::Location::caller()), Some(Ok(()))));
        assert_eq!(*receiver.borrow(), 11);

        drop(sender);
        assert!(matches!(receiver.try_changed(std::panic::Location::caller()), Some(Err(error)) if error.is_closed()));
    }

    #[cfg(any(test, feature = "seismograph"))]
    struct DropHook(std::sync::Mutex<Option<Box<dyn FnOnce() + Send>>>);

    #[cfg(any(test, feature = "seismograph"))]
    #[expect(clippy::allow_attributes, reason = "no-op waker detection differs between supported compilers")]
    #[allow(
        unknown_lints,
        clippy::manual_noop_waker,
        reason = "the owned waker runs a callback on drop to steal readiness"
    )]
    impl Wake for DropHook {
        fn wake(self: Arc<Self>) {}
    }

    #[cfg(any(test, feature = "seismograph"))]
    impl Drop for DropHook {
        fn drop(&mut self) {
            if let Some(callback) = self.0.get_mut().expect("only Drop accesses the hook mutex").take() {
                callback();
            }
        }
    }

    #[test]
    #[cfg(any(test, feature = "seismograph"))]
    fn synchronous_watch_records_contention_before_the_native_wait_without_double_counting() {
        use seismograph::recorder::event::EventKind as RecordedKind;

        crate::telemetry_test_util::enable_recording();
        let (sender, receiver) = watch(23);
        let before = crate::telemetry_test_util::recorded_test_events(RecordedKind::ChannelReceiveContention);
        receiver
            .changed_before_wait(|| {
                assert_eq!(
                    crate::telemetry_test_util::recorded_test_events(RecordedKind::ChannelReceiveContention),
                    before + 1
                );
                sender.send_replace(31);
            })
            .unwrap();
        assert_eq!(*receiver.borrow(), 31);
        assert_eq!(
            crate::telemetry_test_util::recorded_test_events(RecordedKind::ChannelReceiveContention),
            before + 1
        );
    }

    #[test]
    fn poll_recv_records_one_contention_for_each_wait() {
        use seismograph::recorder::event::EventKind as RecordedKind;

        crate::telemetry_test_util::enable_recording();
        let count = || crate::telemetry_test_util::recorded_test_events(RecordedKind::ChannelReceiveContention);
        let (sender, mut receiver) = bounded::<u32>(1);
        let mut cx = Context::from_waker(Waker::noop());

        let before = count();
        for _ in 0..3 {
            assert!(receiver.poll_recv(&mut cx).is_pending());
        }
        let after_wait = count();
        sender.try_send(1).unwrap();
        assert_eq!(receiver.poll_recv(&mut cx), Poll::Ready(Ok(1)));
        let after_value = count();
        assert!(receiver.poll_recv(&mut cx).is_pending());

        assert_eq!([after_wait - before, after_value - after_wait, count() - after_value], [1, 0, 1]);
    }

    #[test]
    #[cfg(any(test, feature = "seismograph"))]
    fn channel_retries_record_contention_once_after_readiness_is_stolen() {
        use seismograph::recorder::event::EventKind as RecordedKind;

        crate::telemetry_test_util::enable_recording();
        let hook = |callback| Waker::from(Arc::new(DropHook(std::sync::Mutex::new(Some(callback)))));
        {
            let (sender, receiver) = bounded(1);
            sender.try_send(7).unwrap();
            let filler = sender.clone();
            let waker = hook(Box::new(move || filler.try_send(99).unwrap()));
            let before = crate::telemetry_test_util::recorded_test_events(RecordedKind::ChannelSendContention);
            let mut future = Box::pin(sender.send_async(11));
            assert!(future.as_mut().poll(&mut Context::from_waker(&waker)).is_pending());
            drop(waker);
            // Model the state update before its wake, then steal readiness as the queued waker is released.
            assert_eq!(sender.shared.state().values.pop_front(), Some(7));
            assert!(future.as_mut().poll(&mut Context::from_waker(Waker::noop())).is_pending());
            assert_eq!(
                crate::telemetry_test_util::recorded_test_events(RecordedKind::ChannelSendContention),
                before + 1
            );
            assert_eq!(receiver.try_recv().unwrap(), 99);
            assert!(matches!(
                future.as_mut().poll(&mut Context::from_waker(Waker::noop())),
                Poll::Ready(Ok(()))
            ));
            assert_eq!(receiver.try_recv().unwrap(), 11);
        }
        {
            let (sender, receiver) = bounded(1);
            let stealer = receiver.clone();
            let waker = hook(Box::new(move || assert_eq!(stealer.try_recv().unwrap(), 17)));
            let before = crate::telemetry_test_util::recorded_test_events(RecordedKind::ChannelReceiveContention);
            let mut future = Box::pin(receiver.recv_async());
            assert!(future.as_mut().poll(&mut Context::from_waker(&waker)).is_pending());
            drop(waker);
            sender.shared.state().values.push_back(17);
            assert!(future.as_mut().poll(&mut Context::from_waker(Waker::noop())).is_pending());
            assert_eq!(
                crate::telemetry_test_util::recorded_test_events(RecordedKind::ChannelReceiveContention),
                before + 1
            );
            sender.try_send(19).unwrap();
            assert!(matches!(
                future.as_mut().poll(&mut Context::from_waker(Waker::noop())),
                Poll::Ready(Ok(19))
            ));
        }
        {
            let (sender, receiver) = watch(23);
            let receiver = Arc::new(receiver);
            let stealer = Arc::clone(&receiver);
            let waker = hook(Box::new(move || drop(stealer.borrow_and_update())));
            let before = crate::telemetry_test_util::recorded_test_events(RecordedKind::ChannelReceiveContention);
            let mut future = Box::pin(receiver.changed_async());
            assert!(future.as_mut().poll(&mut Context::from_waker(&waker)).is_pending());
            drop(waker);
            sender.shared.state().value = 29;
            sender.shared.status.0.fetch_add(super::WATCH_CHANGED, Ordering::Release);
            assert!(future.as_mut().poll(&mut Context::from_waker(Waker::noop())).is_pending());
            assert_eq!(
                crate::telemetry_test_util::recorded_test_events(RecordedKind::ChannelReceiveContention),
                before + 1
            );
            sender.send_replace(31);
            assert!(matches!(
                future.as_mut().poll(&mut Context::from_waker(Waker::noop())),
                Poll::Ready(Ok(()))
            ));
            assert_eq!(*receiver.borrow(), 31);
        }
    }

    #[test]
    fn cancelled_dequeued_waiter_does_not_handoff_without_readiness() {
        let (sender, receiver) = bounded(1);
        sender.try_send(7).unwrap();
        let counter = Arc::new(WakeCounter::default());
        let waker = Waker::from(Arc::clone(&counter));
        let mut first = QueueWait::send(&sender.shared);
        let mut second = QueueWait::send(&sender.shared);
        assert!(Pin::new(&mut first).poll(&mut Context::from_waker(Waker::noop())).is_pending());
        assert!(Pin::new(&mut second).poll(&mut Context::from_waker(&waker)).is_pending());
        assert_eq!(receiver.try_recv().unwrap(), 7);
        sender.try_send(11).unwrap();
        drop(first);
        assert_eq!(counter.0.load(Ordering::Relaxed), 0);
        drop(second);
    }

    #[test]
    fn last_receiver_publishes_the_closed_bit() {
        let (sender, receiver) = super::bounded::<u32>(1);
        drop(receiver);
        let state = sender.shared.state();
        assert_eq!(state.receivers, 0);
        assert!(state.closed);
        assert!(state.send_is_closed());
    }

    #[test]
    fn ready_queue_wait_does_not_materialize_waiter_storage() {
        let (sender, _receiver) = super::bounded::<u32>(1);
        let before = format!("{:?}", sender.shared.send_waiters);
        let mut wait = super::QueueWait::send(&sender.shared);
        assert!(
            std::pin::Pin::new(&mut wait)
                .poll(&mut std::task::Context::from_waker(std::task::Waker::noop()))
                .is_ready()
        );
        assert_eq!(format!("{:?}", sender.shared.send_waiters), before);
    }

    #[test]
    fn ready_watch_wait_does_not_materialize_registration_slots() {
        let (sender, receiver) = super::watch(1);
        sender.send_replace(2);
        let before = format!("{:?}", receiver.shared.receiver_waiters);
        let mut wait = super::WatchChanged {
            receiver: &receiver,
            registration: None,
        };
        assert!(
            std::pin::Pin::new(&mut wait)
                .poll(&mut std::task::Context::from_waker(std::task::Waker::noop()))
                .is_ready()
        );
        assert_eq!(format!("{:?}", receiver.shared.receiver_waiters), before);
    }

    use std::pin::Pin;

    #[test]
    fn oneshot_contention_is_marked_by_poll_and_try_recv() {
        let (_sender, mut receiver) = super::oneshot::<u32>();
        let mut context = Context::from_waker(Waker::noop());
        assert!(Pin::new(&mut receiver).poll(&mut context).is_pending());
        assert!(receiver.contention_recorded);
        assert!(Pin::new(&mut receiver).poll(&mut context).is_pending());
        assert!(receiver.contention_recorded);
        let (_sender, mut receiver) = super::oneshot::<u32>();
        assert!(receiver.try_recv().unwrap_err().is_empty());
        assert!(receiver.contention_recorded);
    }

    #[test]
    fn oneshot_terminal_paths_unlink_a_still_queued_registration() {
        for sent in [false, true] {
            let (_sender, mut receiver) = super::oneshot::<u32>();
            assert!(Pin::new(&mut receiver).poll(&mut Context::from_waker(Waker::noop())).is_pending());
            let waiter = Arc::clone(receiver.waiter.as_ref().unwrap());
            assert_eq!(Arc::strong_count(&waiter), 3);
            {
                let mut state = receiver.shared.state();
                if sent {
                    state.value = Some(23);
                } else {
                    state.sender_alive = false;
                }
            }
            let result = receiver.take_result(std::panic::Location::caller()).unwrap();
            if sent {
                assert_eq!(result, Ok(23));
            } else {
                assert!(result.unwrap_err().is_closed());
            }
            assert!(receiver.waiter.is_none());
            assert_eq!(Arc::strong_count(&waiter), 1);
        }
    }

    #[test]
    fn ready_queue_registration_releases_waiter_before_wait_drop() {
        for receiving in [false, true] {
            let (sender, receiver) = super::bounded::<u32>(1);
            let mut wait = if receiving {
                sender.try_send(7).unwrap();
                super::QueueWait::receive(&receiver.shared)
            } else {
                super::QueueWait::send(&sender.shared)
            };
            let observer = std::sync::Arc::new(super::Waiter::new());
            let weak = std::sync::Arc::downgrade(&observer);
            wait.waiter = Some(std::sync::Arc::clone(&observer));
            assert_eq!(std::sync::Arc::strong_count(&observer), 2);
            assert_eq!(
                wait.poll_registered(&std::task::Context::from_waker(std::task::Waker::noop())),
                std::task::Poll::Ready(())
            );
            assert!(wait.waiter.is_none());
            assert_eq!(std::sync::Arc::strong_count(&observer), 1);
            drop(observer);
            assert!(weak.upgrade().is_none());
            drop(wait);
        }
    }

    #[test]
    fn ready_oneshot_registration_releases_waiter_before_receiver_drop() {
        for sent in [false, true] {
            let (sender, mut receiver) = super::oneshot::<u32>();
            let observer = std::sync::Arc::new(super::Waiter::new());
            let weak = std::sync::Arc::downgrade(&observer);
            receiver.waiter = Some(std::sync::Arc::clone(&observer));
            if sent {
                sender.send(7).unwrap();
            } else {
                drop(sender);
            }
            let result = receiver.poll_waiter(
                &std::task::Context::from_waker(std::task::Waker::noop()),
                std::panic::Location::caller(),
            );
            assert_eq!(matches!(result, std::task::Poll::Ready(Ok(7))), sent);
            assert!(result.is_ready());
            assert!(receiver.waiter.is_none());
            assert_eq!(std::sync::Arc::strong_count(&observer), 1);
            drop(observer);
            assert!(weak.upgrade().is_none());
            drop(receiver);
        }
    }

    #[test]
    fn oneshot_terminal_receive_marks_shared_receiver_dead_before_future_drop() {
        use std::future::Future;
        use std::pin::Pin;
        use std::task::{Context, Waker};

        for sent in [false, true] {
            let (sender, mut receiver) = super::oneshot::<u32>();
            let shared = Arc::clone(&receiver.shared);
            if sent {
                sender.send(7).unwrap();
            } else {
                drop(sender);
            }
            let result = Pin::new(&mut receiver).poll(&mut Context::from_waker(Waker::noop()));
            assert!(result.is_ready());
            if sent {
                assert!(matches!(result, std::task::Poll::Ready(Ok(7))));
            } else {
                assert!(matches!(result, std::task::Poll::Ready(Err(_))));
            }
            assert!(!shared.state().receiver_alive);
        }
    }

    use std::collections::VecDeque;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::task::{Context, Poll, Wake, Waker};
    use std::time::{Duration, Instant};

    use super::{
        ERROR_CLOSED, ERROR_EMPTY, ERROR_FULL, ERROR_TIMEOUT, Error, OneshotShared, OneshotState, QueueState, QueueWait, WaitQueue,
        WatchChange, WatchChanged, bounded, oneshot, watch,
    };

    // This counter tracks wake calls without publishing any other state.
    #[derive(Default)]
    struct WakeCounter(AtomicUsize);

    impl Wake for WakeCounter {
        fn wake(self: Arc<Self>) {
            self.0.fetch_add(1, Ordering::Relaxed);
        }
    }

    fn wait_for_waiter<T>(has_waiters: impl Fn() -> bool, worker: &std::thread::JoinHandle<T>) {
        let deadline =
            (!testing_aids::is_mutation_testing()).then(|| Instant::now() + Duration::from_secs(if cfg!(miri) { 120 } else { 2 }));
        while !has_waiters() {
            assert!(!worker.is_finished(), "the blocking operation must await its counterpart");
            if let Some(deadline) = deadline {
                assert!(
                    Instant::now() < deadline,
                    "the blocking operation must register before the deadline"
                );
            }
            std::thread::yield_now();
        }
    }

    #[test]
    fn blocking_queue_send_waits_for_capacity() {
        let (sender, receiver) = bounded(1);
        sender.try_send(7).unwrap();
        let shared = Arc::clone(&sender.shared);
        let worker = std::thread::spawn(move || sender.send(11));
        wait_for_waiter(|| shared.send_waiters.has_waiters(), &worker);
        assert_eq!(receiver.try_recv(), Ok(7));
        assert_eq!(worker.join().unwrap(), Ok(()));
        assert_eq!(receiver.try_recv(), Ok(11));
    }

    #[test]
    fn blocking_queue_receive_waits_for_a_value() {
        let (sender, receiver) = bounded(1);
        let worker = std::thread::spawn(move || receiver.recv());
        wait_for_waiter(|| sender.shared.receive_waiters.has_waiters(), &worker);
        sender.try_send(17).unwrap();

        assert_eq!(worker.join().unwrap(), Ok(17));
    }

    #[test]
    fn timed_queue_receive_waits_for_value_and_close() {
        for close in [false, true] {
            let (sender, receiver) = bounded(1);
            let shared = Arc::clone(&sender.shared);
            let worker = std::thread::spawn(move || receiver.recv_timeout(Duration::from_mins(2)));
            wait_for_waiter(|| shared.receive_waiters.has_waiters(), &worker);
            if close {
                drop(sender);
            } else {
                sender.try_send(17).unwrap();
            }
            let result = worker.join().unwrap().map_err(|error| error.is_closed());
            assert_eq!(result, if close { Err(true) } else { Ok(17) });
        }
    }

    #[test]
    fn overflowing_queue_deadline_waits_for_a_value() {
        let (sender, receiver) = bounded(1);
        let worker = std::thread::spawn(move || receiver.recv_timeout(Duration::MAX));
        wait_for_waiter(|| sender.shared.receive_waiters.has_waiters(), &worker);
        sender.try_send(17).unwrap();

        assert_eq!(worker.join().unwrap(), Ok(17));
    }

    #[test]
    fn blocking_oneshot_receive_waits_for_a_value() {
        let (sender, receiver) = oneshot();
        let worker = std::thread::spawn(move || receiver.recv());
        wait_for_waiter(|| sender.shared.receiver_waiters.has_waiters(), &worker);
        sender.send(17).unwrap();

        assert_eq!(worker.join().unwrap(), Ok(17));
    }

    #[test]
    fn timed_oneshot_receive_waits_for_value_and_close() {
        for close in [false, true] {
            let (sender, receiver) = oneshot();
            let shared = Arc::clone(&sender.shared);
            let worker = std::thread::spawn(move || receiver.recv_timeout(Duration::from_mins(2)));
            wait_for_waiter(|| shared.receiver_waiters.has_waiters(), &worker);
            if close {
                drop(sender);
            } else {
                sender.send(17).unwrap();
            }
            let result = worker.join().unwrap().map_err(|error| error.is_closed());
            assert_eq!(result, if close { Err(true) } else { Ok(17) });
        }
    }

    #[test]
    fn blocking_watch_change_waits_for_update_and_close() {
        for close in [false, true] {
            let (sender, receiver) = watch(0);
            let shared = Arc::clone(&sender.shared);
            let worker = std::thread::spawn(move || receiver.changed());
            wait_for_waiter(|| shared.receiver_waiters.has_waiters(), &worker);
            if close {
                drop(sender);
            } else {
                sender.send(17).unwrap();
            }
            let result = worker.join().unwrap().map_err(|error| error.is_closed());
            assert_eq!(result, if close { Err(true) } else { Ok(()) });
        }
    }

    #[test]
    fn dropping_unpolled_queue_wait_has_no_registration_to_cancel() {
        let (sender, _receiver) = bounded::<()>(1);

        drop(QueueWait::send(&sender.shared));
    }

    #[test]
    fn capacity_change_during_waiter_registration_completes_wait() {
        let (sender, _receiver) = bounded::<()>(1);
        let mut wait = QueueWait::send(&sender.shared);
        let context = Context::from_waker(Waker::noop());

        assert_eq!(wait.poll_registered(&context), Poll::Ready(()));
    }

    #[test]
    fn unavailable_capacity_during_waiter_registration_stays_pending() {
        let (sender, _receiver) = bounded::<()>(1);
        sender.try_send(()).unwrap();
        let mut wait = QueueWait::send(&sender.shared);
        let context = Context::from_waker(Waker::noop());

        assert_eq!(wait.poll_registered(&context), Poll::Pending);
    }

    #[test]
    fn error_predicates_match_only_their_own_error_code() {
        let errors = [ERROR_FULL, ERROR_EMPTY, ERROR_CLOSED, ERROR_TIMEOUT].map(Error::without_value);

        assert_eq!(
            errors.map(|error| { (error.is_full(), error.is_empty(), error.is_closed(), error.is_timeout(),) }),
            [
                (true, false, false, false),
                (false, true, false, false),
                (false, false, true, false),
                (false, false, false, true),
            ]
        );
    }

    #[test]
    fn queue_closure_accounts_for_explicit_close_and_sender_lifetime() {
        let explicitly_closed = QueueState::<()> {
            values: VecDeque::new(),
            capacity: None,
            senders: 1,
            receivers: 1,
            closed: true,
            high_watermark: 0,
        };
        let no_senders = QueueState::<()> {
            values: VecDeque::new(),
            capacity: None,
            closed: false,
            senders: 0,
            receivers: 1,
            high_watermark: 0,
        };

        assert!(explicitly_closed.receive_is_closed());
        assert!(no_senders.receive_is_closed());
    }

    #[test]
    fn lazy_queue_doubles_its_buffer_up_to_its_capacity() {
        let (sender, _receiver) = super::bounded_lazy(std::num::NonZeroUsize::new(5).unwrap());
        let buffer_size = || sender.shared.state().values.capacity();
        assert_eq!(buffer_size(), 0);

        let mut sizes = Vec::new();
        for value in 0..5 {
            sender.shared.try_send(value, std::panic::Location::caller()).unwrap();
            sizes.push(buffer_size());
        }

        assert_eq!(sizes, [1, 2, 4, 4, 5]);
        assert_eq!(sender.shared.try_send(5, std::panic::Location::caller()), Err((ERROR_FULL, 5)));
        assert_eq!(buffer_size(), 5);
    }

    #[test]
    fn queue_try_send_stores_values_and_rejects_full_capacity() {
        let (sender, _receiver) = bounded(1);

        assert_eq!(sender.shared.try_send(7, std::panic::Location::caller()), Ok(()));
        assert_eq!(sender.shared.state().values.front(), Some(&7));
        assert_eq!(sender.shared.try_send(9, std::panic::Location::caller()), Err((ERROR_FULL, 9)));
    }

    #[test]
    fn queue_wait_completion_tracks_capacity_values_and_closure() {
        let (sender, receiver) = bounded(1);
        let shared = Arc::clone(&sender.shared);
        let send_wait = QueueWait::send(&shared);
        let receive_wait = QueueWait::receive(&shared);
        assert!(send_wait.complete());
        assert!(!receive_wait.complete());

        sender.try_send(1).unwrap();
        assert!(!send_wait.complete());
        assert!(receive_wait.complete());
        assert_eq!(receiver.try_recv(), Ok(1));
        drop(sender);
        assert!(receive_wait.complete());
    }

    #[test]
    fn bounded_send_remains_pending_after_a_spurious_wake() {
        let (sender, receiver) = bounded(1);
        sender.try_send(1).unwrap();
        let counter = Arc::new(WakeCounter::default());
        let waker = Waker::from(Arc::clone(&counter));
        let mut context = Context::from_waker(&waker);
        let mut send = Box::pin(sender.send_async(2));
        assert!(send.as_mut().poll(&mut context).is_pending());

        sender.shared.send_waiters.wake_one();
        assert!(send.as_mut().poll(&mut context).is_pending());
        assert_eq!(receiver.try_recv(), Ok(1));
        assert!(send.as_mut().poll(&mut context).is_ready());
        assert_eq!(receiver.try_recv(), Ok(2));
    }

    #[test]
    fn bounded_receive_remains_pending_after_a_spurious_wake() {
        let (sender, receiver) = bounded(1);
        let counter = Arc::new(WakeCounter::default());
        let waker = Waker::from(Arc::clone(&counter));
        let mut context = Context::from_waker(&waker);
        let mut receive = Box::pin(receiver.recv_async());
        assert!(receive.as_mut().poll(&mut context).is_pending());

        receiver.shared.receive_waiters.wake_one();
        assert!(receive.as_mut().poll(&mut context).is_pending());
        sender.try_send(1).unwrap();
        assert_eq!(receive.as_mut().poll(&mut context), Poll::Ready(Ok(1)));
    }

    #[test]
    fn queue_endpoint_closed_state_tracks_the_opposite_endpoint() {
        let (sender, receiver) = bounded::<()>(1);
        assert!(!sender.is_closed());
        assert!(!receiver.is_closed());

        let (sender_without_receiver, receiver) = bounded::<()>(1);
        drop(receiver);
        assert!(sender_without_receiver.is_closed());

        let (sender, receiver_without_sender) = bounded::<()>(1);
        drop(sender);
        assert!(receiver_without_sender.is_closed());
    }

    #[test]
    fn cancelled_selected_queue_waiter_wakes_the_next_waiter() {
        let (sender, receiver) = bounded(1);
        sender.try_send(1).unwrap();
        let first_counter = Arc::new(WakeCounter::default());
        let first_waker = Waker::from(Arc::clone(&first_counter));
        let mut first_context = Context::from_waker(&first_waker);
        let second_counter = Arc::new(WakeCounter::default());
        let second_waker = Waker::from(Arc::clone(&second_counter));
        let mut second_context = Context::from_waker(&second_waker);
        let mut first = Box::pin(QueueWait::send(&sender.shared));
        let mut second = Box::pin(QueueWait::send(&sender.shared));
        assert!(first.as_mut().poll(&mut first_context).is_pending());
        assert!(second.as_mut().poll(&mut second_context).is_pending());

        assert_eq!(receiver.try_recv(), Ok(1));
        assert_eq!(
            (
                first_counter.0.load(Ordering::Relaxed),
                second_counter.0.load(Ordering::Relaxed),
                first.as_ref().get_ref().complete(),
            ),
            (1, 0, true)
        );
        drop(first);

        assert_eq!(second_counter.0.load(Ordering::Relaxed), 1);
    }

    #[test]
    fn cancelling_a_still_queued_waiter_does_not_wake_the_next() {
        let (sender, _receiver) = bounded(1);
        sender.try_send(1).unwrap();
        let first_counter = Arc::new(WakeCounter::default());
        let first_waker = Waker::from(Arc::clone(&first_counter));
        let mut first_context = Context::from_waker(&first_waker);
        let second_counter = Arc::new(WakeCounter::default());
        let second_waker = Waker::from(Arc::clone(&second_counter));
        let mut second_context = Context::from_waker(&second_waker);
        let mut first = Box::pin(QueueWait::send(&sender.shared));
        let mut second = Box::pin(QueueWait::send(&sender.shared));
        assert!(first.as_mut().poll(&mut first_context).is_pending());
        assert!(second.as_mut().poll(&mut second_context).is_pending());
        assert_eq!(sender.shared.state().values.pop_front(), Some(1));

        drop(first);

        assert_eq!(
            (first_counter.0.load(Ordering::Relaxed), second_counter.0.load(Ordering::Relaxed),),
            (0, 0)
        );
    }

    #[test]
    fn oneshot_readiness_tracks_both_value_and_sender_lifetime() {
        let shared = OneshotShared {
            state: super::StateMutex::new(OneshotState {
                value: Some(7),
                sender_alive: true,
                receiver_alive: true,
            }),
            receiver_waiters: WaitQueue::new(),
        };
        assert!(shared.receiver_ready());
        shared.state().value = None;
        assert!(!shared.receiver_ready());
        shared.state().sender_alive = false;
        assert!(shared.receiver_ready());
    }

    #[test]
    fn oneshot_take_result_distinguishes_value_pending_and_closed() {
        let (sender, mut receiver) = oneshot();
        assert_eq!(receiver.take_result(std::panic::Location::caller()), None);
        sender.send(7).unwrap();
        assert_eq!(receiver.take_result(std::panic::Location::caller()), Some(Ok(7)));

        let (sender, mut receiver) = oneshot::<usize>();
        drop(sender);
        assert!(
            receiver
                .take_result(std::panic::Location::caller())
                .unwrap()
                .unwrap_err()
                .is_closed()
        );
    }

    #[test]
    fn oneshot_try_recv_records_empty_contention_once() {
        let (_sender, mut receiver) = oneshot::<usize>();

        assert!(receiver.try_recv().unwrap_err().is_empty());
        assert!(receiver.try_recv().unwrap_err().is_empty());
    }

    #[test]
    fn oneshot_closed_state_requires_a_dead_sender_without_a_value() {
        let (sender, receiver) = oneshot::<usize>();
        assert!(!receiver.is_closed());
        sender.send(7).unwrap();
        assert!(!receiver.is_closed());

        let (sender, receiver) = oneshot::<usize>();
        drop(sender);
        assert!(receiver.is_closed());
    }

    #[test]
    fn watch_readiness_tracks_versions_and_sender_lifetime() {
        let (sender, receiver) = watch(1);
        assert!(!receiver.change_ready());
        sender.send(2).unwrap();
        assert!(receiver.change_ready());
        receiver.observed.store(2, Ordering::Release);
        assert!(!receiver.change_ready());
        drop(sender);
        assert!(receiver.change_ready());
    }

    #[test]
    fn watch_change_status_distinguishes_pending_updated_and_closed() {
        let (sender, receiver) = watch(1);
        assert_eq!(receiver.change_status(), WatchChange::Pending);
        sender.send(2).unwrap();
        assert_eq!(receiver.change_status(), WatchChange::Version(2));
        receiver.observed.store(2, Ordering::Release);
        drop(sender);
        assert_eq!(receiver.change_status(), WatchChange::Closed);
    }

    #[test]
    fn observing_a_watch_change_updates_the_atomic_observed_version() {
        let (sender, receiver) = watch(1);
        sender.send(2).unwrap();

        assert_eq!(receiver.observe_change(), WatchChange::Version(2));
        assert_eq!(receiver.observed.load(Ordering::Acquire), 2);
        assert_eq!(receiver.observe_change(), WatchChange::Pending);
    }

    #[test]
    fn watch_changed_remains_pending_after_a_spurious_wake() {
        let (sender, receiver) = watch(1);
        let counter = Arc::new(WakeCounter::default());
        let waker = Waker::from(Arc::clone(&counter));
        let mut context = Context::from_waker(&waker);
        let mut changed = Box::pin(receiver.changed_async());
        assert!(changed.as_mut().poll(&mut context).is_pending());

        receiver.shared.receiver_waiters.wake_all();
        assert!(changed.as_mut().poll(&mut context).is_pending());
        sender.send(2).unwrap();
        assert!(changed.as_mut().poll(&mut context).is_ready());
    }

    #[test]
    fn dropping_watch_endpoints_updates_counts_without_premature_close() {
        let (sender, receiver) = watch(1);
        let sender_clone = sender.clone();
        let receiver_clone = receiver.clone();

        drop(sender);
        assert!(!receiver.is_closed());
        drop(sender_clone);
        assert!(receiver.is_closed());
        drop(receiver_clone);

        let (sender, receiver) = watch(1);
        let receiver_clone = receiver.clone();
        drop(receiver);
        assert!(!sender.is_closed());
        drop(receiver_clone);
        assert!(sender.is_closed());
    }

    #[test]
    fn dropping_watch_changed_releases_its_registered_waker() {
        let (_sender, receiver) = watch(1);
        let counter = Arc::new(WakeCounter::default());
        let weak = Arc::downgrade(&counter);
        {
            let waker = Waker::from(Arc::clone(&counter));
            let mut context = Context::from_waker(&waker);
            let mut changed = Box::pin(WatchChanged {
                receiver: &receiver,
                registration: None,
            });
            assert!(changed.as_mut().poll(&mut context).is_pending());
        }
        drop(counter);

        assert!(weak.upgrade().is_none());
    }
}
