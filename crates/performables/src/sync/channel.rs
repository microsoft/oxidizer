// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Channels with optional telemetry.

use std::cell::UnsafeCell;
use std::collections::VecDeque;
use std::fmt;
use std::num::NonZeroUsize;
use std::ops::Deref;
use std::panic::Location;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicU8, AtomicU64, AtomicUsize, Ordering};
use std::task::{Context, Poll, Waker};
use std::time::Duration;

use crate::Error;
use crate::error::ErrorKind;
use crate::sync::broadcast::{Broadcast, Registration as BroadcastRegistration};
// Channel state is already heap-shared; another lazy sidecar would not shrink
// the endpoint handles and would add work to their notification path.
use crate::sync::raw_mutex::{RawMutex as StateMutex, RawMutexGuard as StateGuard};
use crate::sync::slot_list::{Key, SlotList};
use crate::sync::wait_queue::{Timeout, WakeList, block_on, block_on_until, wait_briefly_until};
use crate::telemetry::{self, EventKind};

const ERROR_FULL: ErrorKind = ErrorKind::Full;
const ERROR_EMPTY: ErrorKind = ErrorKind::Empty;
const ERROR_CLOSED: ErrorKind = ErrorKind::Closed;
const ERROR_TIMEOUT: ErrorKind = ErrorKind::Timeout;

/// Creates a bounded multi-producer, multi-consumer queue channel.
///
/// The channel allocates room for `capacity` values when you create it, so
/// putting a value in the buffer never allocates. A send that has to wait for
/// room can still allocate, to add itself to the list of waiting sends. To
/// allocate room only as values queue up, use [`bounded_lazy`].
///
/// # Panics
///
/// Panics if `capacity` is zero.
#[must_use]
pub fn bounded<T>(capacity: usize) -> (Sender<T>, Receiver<T>) {
    queue(Some(nonzero_capacity(capacity)), VecDeque::with_capacity(capacity))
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
/// # Panics
///
/// Panics if `capacity` is zero.
///
/// # Examples
///
/// ```
/// use performables::sync::channel;
///
/// # fn main() -> Result<(), Box<dyn std::error::Error>> {
/// let (sender, receiver) = channel::bounded_lazy::<u64>(1024);
///
/// // The channel has no buffer yet. This send allocates room for one value.
/// sender.try_send(7)?;
/// assert_eq!(receiver.try_recv()?, 7);
/// # Ok(())
/// # }
/// ```
#[must_use]
pub fn bounded_lazy<T>(capacity: usize) -> (Sender<T>, Receiver<T>) {
    queue(Some(nonzero_capacity(capacity)), VecDeque::new())
}

/// Creates an unbounded multi-producer, multi-consumer queue channel.
#[must_use]
pub fn unbounded<T>() -> (Sender<T>, Receiver<T>) {
    queue(None, VecDeque::new())
}

fn nonzero_capacity(capacity: usize) -> NonZeroUsize {
    NonZeroUsize::new(capacity).expect("bounded channel capacity must be nonzero")
}

fn queue<T>(capacity: Option<NonZeroUsize>, values: VecDeque<T>) -> (Sender<T>, Receiver<T>) {
    let shared = Arc::new(QueueShared {
        state: StateMutex::new(QueueState {
            values,
            senders: 1,
            receivers: 1,
            closed: false,
            high_watermark: 0,
            receive_waiters: SlotList::new(),
            send_waiters: SlotList::new(),
            reserved: 0,
            published: 0,
            sent_since_idle_check: false,
        }),
        status: AtomicUsize::new(0),
        capacity,
    });
    (
        Sender {
            shared: Arc::clone(&shared),
            #[cfg(any(test, feature = "futures-sink"))]
            sink: SinkState::default(),
        },
        Receiver {
            shared,
            registration: None,
            confirmed: ConfirmedWait::default(),
        },
    )
}

// The queue status word mirrors flags of the locked state for lock-free
// checks. Every write happens under the state lock, and only when a flag or
// the receive wake count changes, so a queue that keeps a backlog leaves the
// word and its cache line unchanged. STATUS_NONEMPTY changes when the queue
// fills from empty or drains. STATUS_FULL changes when a bounded queue reaches
// or leaves its capacity.
//
// The bits above the flags count the receive waiters that a send took out of
// the wait list. A receiver whose poll returned `Pending` remembers this count
// from the locked state, where it found the queue empty. It also remembers the
// addresses of the waker in its entry, which the entry keeps alive. While the
// count and the flags stay the same, its entry is still in the list, so its
// next poll with a waker at those addresses needs no lock. Other removals need
// no count change. A forwarded wake hands
// on a value that a send queued after the receiver kept its count, and that
// send already changed the count. Closure sets STATUS_RECEIVE_CLOSED for good,
// which ends the checks as well. Every store of the word keeps the count bits,
// and every lock-free reader tests single flags.
const STATUS_RECEIVE_CLOSED: usize = 1;
const STATUS_SEND_CLOSED: usize = 2;
const STATUS_NONEMPTY: usize = 4;
const STATUS_FULL: usize = 8;
const STATUS_FLAGS: usize = STATUS_RECEIVE_CLOSED | STATUS_SEND_CLOSED | STATUS_NONEMPTY | STATUS_FULL;
const STATUS_RECEIVE_WAKE: usize = STATUS_FULL << 1;
// The receive wake count stops at this value instead of wrapping around, so a
// count that a receiver remembered cannot come back. A saturated count
// confirms no wait, and every later wait takes the lock. A 64-bit count cannot
// reach it in practice, but a 32-bit count reaches it after 2^28 wakes.
const RECEIVE_WAKES_SATURATED: usize = !STATUS_FLAGS;

#[derive(Debug)]
struct QueueState<T> {
    values: VecDeque<T>,
    senders: usize,
    receivers: usize,
    closed: bool,
    high_watermark: usize,
    // Waiters live under the state lock: one lock orders a value change with
    // the selection of the waiter it wakes. Each waiting future owns its key.
    receive_waiters: SlotList<Waker>,
    send_waiters: SlotList<Waker>,
    // Capacity that sinks reserved in `poll_ready` and have not filled yet. It
    // stays zero without the `futures-sink` feature.
    reserved: usize,
    // The flags last stored in the status word, so that unchanged flags cost no store.
    published: usize,
    // Whether a send queued a value since the last `release_idle_buffer` call.
    sent_since_idle_check: bool,
}

impl<T> QueueState<T> {
    /// Returns the buffered values plus the capacity reserved for coming values.
    fn occupied(&self) -> usize {
        self.values.len() + self.reserved
    }

    fn send_is_closed(&self) -> bool {
        // #[gamma::skip(logical.or_remove_right, reason = "The last receiver sets closed under this same state lock when receivers reaches zero.")]
        self.closed || self.receivers == 0
    }

    fn receive_is_closed(&self) -> bool {
        self.closed || self.senders == 0
    }

    fn status(&self, capacity: Option<NonZeroUsize>) -> usize {
        let mut status = 0;
        if !self.values.is_empty() {
            status |= STATUS_NONEMPTY;
        }
        if capacity.is_some_and(|capacity| self.occupied() >= capacity.get()) {
            status |= STATUS_FULL;
        }
        if self.receive_is_closed() {
            status |= STATUS_RECEIVE_CLOSED;
        }
        if self.send_is_closed() {
            status |= STATUS_SEND_CLOSED;
        }
        status
    }
}

#[derive(Debug)]
struct QueueShared<T> {
    state: StateMutex<QueueState<T>>,
    status: AtomicUsize,
    capacity: Option<NonZeroUsize>,
}

/// The result of registering a waiting future's waker under the state lock.
enum Registration {
    /// The stored waker already wakes the polling task.
    Current,
    /// A prepared clone replaced this older waker, which must be dropped unlocked.
    Replaced(Waker),
    /// A waker clone is needed; it must be made without holding the lock.
    NeedsClone,
}

/// Stores or refreshes a waiter's waker in `waiters`.
///
/// Waker clones and drops run caller code that may re-enter the channel, so
/// the caller makes clones before locking and drops replaced wakers after
/// unlocking. Comparing wakers runs no caller code.
fn register_waiter(
    waiters: &mut SlotList<Waker>,
    registration: &mut Option<Key>,
    waker: &Waker,
    prepared: &mut Option<Waker>,
) -> Registration {
    if let Some(stored) = registration.and_then(|key| waiters.get_mut(key)) {
        if stored.will_wake(waker) {
            return Registration::Current;
        }
        return match prepared.take() {
            Some(replacement) => Registration::Replaced(std::mem::replace(stored, replacement)),
            None => Registration::NeedsClone,
        };
    }
    // The key is absent or stale: a notification consumed it, so wait again at the back.
    match prepared.take() {
        Some(waker) => {
            *registration = Some(waiters.push_back(waker));
            Registration::Current
        }
        None => Registration::NeedsClone,
    }
}

/// Returns the wait of `registration` that a later poll can confirm without
/// the lock, if its entry is still in the wait list.
///
/// The wait records the addresses of the waker in the entry, which the entry
/// keeps alive. The waker of a poll can drop after the poll, and another task
/// can then poll with its addresses. A saturated count confirms no wait.
fn confirmable_wait<T>(state: &mut QueueState<T>, registration: Option<Key>) -> Option<ConfirmedWait> {
    let wakes = state.published & !STATUS_FLAGS;
    // #[gamma::skip(try.propagate_to_unwrap, tag = "equivalent", reason = "Both callers registered the wait before they confirm it, so `registration` is never `None` here.")]
    let key = registration?;
    let stored = state.receive_waiters.get_mut(key)?;
    (wakes != RECEIVE_WAKES_SATURATED).then(|| ConfirmedWait {
        waker: WakerIdentity::of(stored),
        wakes,
    })
}

impl<T> QueueShared<T> {
    fn state(&self) -> StateGuard<'_, QueueState<T>> {
        self.state.lock()
    }

    #[track_caller]
    fn record(&self, kind: EventKind) {
        telemetry::record(kind, std::ptr::from_ref(self).cast::<()>());
    }

    fn record_at(&self, kind: EventKind, location: &'static Location<'static>) {
        telemetry::record_at(kind, std::ptr::from_ref(self).cast::<()>(), location);
    }

    fn record_without_location(&self, kind: EventKind) {
        telemetry::record_without_location(kind, std::ptr::from_ref(self).cast::<()>());
    }

    /// Publishes every flag of `state`, recomputed. Call it under the lock after a rare change.
    fn publish(&self, state: &mut QueueState<T>) {
        let status = (state.published & !STATUS_FLAGS) | state.status(self.capacity);
        self.publish_flags(state, status);
    }

    /// Stores `status` unless lock-free readers already see it.
    fn publish_flags(&self, state: &mut QueueState<T>, status: usize) {
        // #[gamma::skip(cond.always_true, tag = "equivalent", reason = "Storing flags that readers already see writes the same value; the check only saves the store.")]
        if state.published != status {
            state.published = status;
            self.status.store(status, Ordering::Release);
        }
    }

    /// Returns whether no value is buffered.
    fn is_empty(&self) -> bool {
        self.status() & STATUS_NONEMPTY == 0
    }

    /// Frees the buffer of an empty queue that no send used since the previous call.
    fn release_idle_buffer(&self) -> bool {
        let mut state = self.state();
        let sent = std::mem::replace(&mut state.sent_since_idle_check, false);
        // A deque of zero-sized values has no buffer, although its capacity is `usize::MAX`.
        if sent || !state.values.is_empty() || state.values.capacity() == 0 || size_of::<T>() == 0 {
            return false;
        }
        // The deque is empty, so dropping it runs no value destructor under the lock.
        state.values = VecDeque::new();
        true
    }

    fn status(&self) -> usize {
        self.status.load(Ordering::Acquire)
    }

    fn has_capacity(&self, len: usize) -> bool {
        self.capacity.is_none_or(|capacity| len < capacity.get())
    }

    /// Returns whether a send can finish now, without taking the lock.
    fn send_ready_hint(&self) -> bool {
        let status = self.status();
        status & STATUS_SEND_CLOSED != 0 || status & STATUS_FULL == 0
    }

    /// Returns whether a receive can finish now, without taking the lock.
    fn receive_ready_hint(&self) -> bool {
        // A buffered value or receive closure both complete a receive.
        self.status() & (STATUS_NONEMPTY | STATUS_RECEIVE_CLOSED) != 0
    }

    /// Makes room for one more value. A full buffer of a lazy bounded queue
    /// doubles, but it never grows past the capacity of the channel.
    fn reserve_one(&self, values: &mut VecDeque<T>) {
        let len = values.len();
        if let Some(capacity) = self.capacity
            && len == values.capacity()
        {
            values.reserve_exact(len.max(1).min(capacity.get().saturating_sub(len)));
        }
    }

    /// Buffers `value` and selects the receiver it wakes, with a new high watermark.
    fn push(&self, state: &mut QueueState<T>, value: T) -> (Option<Waker>, Option<usize>) {
        self.reserve_one(&mut state.values);
        state.values.push_back(value);
        state.sent_since_idle_check = true;
        let len = state.values.len();
        let high_watermark = (len > state.high_watermark).then(|| {
            state.high_watermark = len;
            len
        });
        let receiver = state.receive_waiters.pop_front();
        let mut status = state.published | STATUS_NONEMPTY;
        if receiver.is_some() && status & !STATUS_FLAGS != RECEIVE_WAKES_SATURATED {
            status += STATUS_RECEIVE_WAKE;
        }
        if !self.has_capacity(state.occupied()) {
            status |= STATUS_FULL;
        }
        self.publish_flags(state, status);
        (receiver, high_watermark)
    }

    /// Records a completed send and wakes its selected receiver. Call it unlocked.
    fn sent(&self, receiver: Option<Waker>, high_watermark: Option<usize>, location: &'static Location<'static>) {
        self.record_at(EventKind::ChannelSend, location);
        if let Some(high_watermark) = high_watermark {
            telemetry::record_channel_high_watermark_at(std::ptr::from_ref(self).cast::<()>(), high_watermark, location);
        }
        if let Some(receiver) = receiver {
            receiver.wake();
        }
    }

    /// Takes the next value and selects the sender its free capacity wakes.
    fn pop(&self, state: &mut QueueState<T>) -> Option<(T, Option<Waker>)> {
        let value = state.values.pop_front()?;
        let sender = state.send_waiters.pop_front();
        // The pop frees space, so a full flag clears at once.
        let mut status = state.published & !STATUS_FULL;
        if state.values.is_empty() {
            status &= !STATUS_NONEMPTY;
            // `pop_front` leaves the head of an emptied deque after the taken
            // value, so a queue that drains after each value walks through its
            // whole buffer. `clear` moves the head back to the first slot.
            state.values.clear();
        }
        self.publish_flags(state, status);
        Some((value, sender))
    }

    /// Records a completed receive and wakes its selected sender. Call it unlocked.
    fn received(&self, sender: Option<Waker>, location: &'static Location<'static>) {
        self.record_at(EventKind::ChannelReceive, location);
        if let Some(sender) = sender {
            sender.wake();
        }
    }

    fn try_send(&self, value: T, location: &'static Location<'static>) -> Result<(), (ErrorKind, T)> {
        // Closure is permanent and a stale full flag linearizes before the
        // receive that frees space, so both failures can skip the lock.
        let status = self.status();
        if status & STATUS_SEND_CLOSED != 0 {
            return Err((ERROR_CLOSED, value));
        }
        if status & STATUS_FULL != 0 {
            return Err((ERROR_FULL, value));
        }
        let mut state = self.state();
        if state.send_is_closed() {
            return Err((ERROR_CLOSED, value));
        }
        if !self.has_capacity(state.occupied()) {
            return Err((ERROR_FULL, value));
        }
        let (receiver, high_watermark) = self.push(&mut state, value);
        drop(state);
        self.sent(receiver, high_watermark, location);
        Ok(())
    }

    fn try_receive(&self, location: &'static Location<'static>) -> Result<T, Error> {
        let status = self.status();
        if status & STATUS_NONEMPTY == 0 {
            // An empty queue whose senders are gone stays closed, so neither
            // answer needs the lock.
            return Err(Error::without_value(if status & STATUS_RECEIVE_CLOSED == 0 {
                ERROR_EMPTY
            } else {
                ERROR_CLOSED
            }));
        }
        let mut state = self.state();
        if let Some((value, sender)) = self.pop(&mut state) {
            drop(state);
            self.received(sender, location);
            return Ok(value);
        }
        let closed = state.receive_is_closed();
        drop(state);
        Err(Error::without_value(if closed { ERROR_CLOSED } else { ERROR_EMPTY }))
    }

    /// Waits until a send can proceed because the queue has free capacity or
    /// is closed, then runs `ready` on the locked state.
    ///
    /// `ready` runs at most once, after any remaining registration is removed.
    fn poll_send_ready<R>(&self, registration: &mut Option<Key>, waker: &Waker, ready: impl FnOnce(&mut QueueState<T>) -> R) -> Poll<R> {
        // A first wait on a full queue registers, so clone before locking.
        let mut prepared = (registration.is_none() && !self.send_ready_hint()).then(|| waker.clone());
        let mut replaced = false;
        let mut state = loop {
            let mut state = self.state();
            if state.send_is_closed() || self.has_capacity(state.occupied()) {
                break state;
            }
            if replaced {
                // The registration holds the current waker, or a wake already used it.
                drop(state);
                return Poll::Pending;
            }
            match register_waiter(&mut state.send_waiters, registration, waker, &mut prepared) {
                Registration::Current => {
                    drop(state);
                    drop(prepared);
                    return Poll::Pending;
                }
                Registration::Replaced(previous) => {
                    drop(state);
                    // The old waker's destructor can change the queue, so check it once more.
                    drop(previous);
                    replaced = true;
                }
                Registration::NeedsClone => {
                    drop(state);
                    // #[gamma::skip(stmt.delete_assign, option.some_to_none, tag = "timeout", reason = "Without a prepared clone the wait never registers and retries forever; Gamma reports the hang as a timeout.")]
                    prepared = Some(waker.clone());
                }
            }
        };
        let leftover = registration.take().and_then(|key| state.send_waiters.remove(key));
        let output = ready(&mut state);
        drop(state);
        drop((leftover, prepared));
        Poll::Ready(output)
    }

    fn poll_send(
        &self,
        value: &mut Option<T>,
        registration: &mut Option<Key>,
        waker: &Waker,
        location: &'static Location<'static>,
    ) -> Poll<Result<(), Error<T>>> {
        if registration.is_none() {
            // A first poll tries a plain send, which needs no waker.
            let attempt = value.take().expect("a send future completes once and then holds no value");
            match self.try_send(attempt, location) {
                Ok(()) => return Poll::Ready(Ok(())),
                Err((ERROR_CLOSED, returned)) => return Poll::Ready(Err(Error::with_value(ERROR_CLOSED, returned))),
                Err((_, returned)) => *value = Some(returned),
            }
        }
        self.poll_send_wait(value, registration, waker, location)
    }

    // Out of line, so the first poll of a ready send stays small.
    #[inline(never)]
    fn poll_send_wait(
        &self,
        value: &mut Option<T>,
        registration: &mut Option<Key>,
        waker: &Waker,
        location: &'static Location<'static>,
    ) -> Poll<Result<(), Error<T>>> {
        let pushed = std::task::ready!(self.poll_send_ready(registration, waker, |state| {
            let value = value.take().expect("a send future completes once and then holds no value");
            if state.send_is_closed() {
                Err(value)
            } else {
                Ok(self.push(state, value))
            }
        }));
        Poll::Ready(match pushed {
            Ok((receiver, high_watermark)) => {
                self.sent(receiver, high_watermark, location);
                Ok(())
            }
            Err(value) => Err(Error::with_value(ERROR_CLOSED, value)),
        })
    }

    /// Polls a receive that keeps its wait list entry in `registration`.
    ///
    /// A `Pending` result sets `confirmed` to the wait that a later poll can
    /// confirm without the lock.
    fn poll_receive(
        &self,
        registration: &mut Option<Key>,
        waker: &Waker,
        location: &'static Location<'static>,
        confirmed: &mut Option<ConfirmedWait>,
    ) -> Poll<Result<T, Error>> {
        if registration.is_none() {
            // A first poll tries a plain receive, which needs no waker.
            match self.try_receive(location) {
                Ok(value) => return Poll::Ready(Ok(value)),
                Err(error) if !error.is_empty() => return Poll::Ready(Err(error)),
                Err(_) => {}
            }
        }
        self.poll_receive_wait(registration, waker, location, confirmed)
    }

    // Out of line, so the first poll of a ready receive stays small.
    #[inline(never)]
    fn poll_receive_wait(
        &self,
        registration: &mut Option<Key>,
        waker: &Waker,
        location: &'static Location<'static>,
        confirmed: &mut Option<ConfirmedWait>,
    ) -> Poll<Result<T, Error>> {
        // A first wait on an empty, open queue registers, so clone before locking.
        let mut prepared = (registration.is_none() && !self.receive_ready_hint()).then(|| waker.clone());
        let mut replaced = false;
        loop {
            let mut state = self.state();
            if let Some((value, sender)) = self.pop(&mut state) {
                let leftover = registration.take().and_then(|key| state.receive_waiters.remove(key));
                drop(state);
                drop((leftover, prepared));
                self.received(sender, location);
                return Poll::Ready(Ok(value));
            }
            if state.receive_is_closed() {
                let leftover = registration.take().and_then(|key| state.receive_waiters.remove(key));
                drop(state);
                drop((leftover, prepared));
                return Poll::Ready(Err(Error::without_value(ERROR_CLOSED)));
            }
            if replaced {
                // The registration holds the current waker, or a wake already used it.
                *confirmed = confirmable_wait(&mut state, *registration);
                drop(state);
                return Poll::Pending;
            }
            match register_waiter(&mut state.receive_waiters, registration, waker, &mut prepared) {
                Registration::Current => {
                    *confirmed = confirmable_wait(&mut state, *registration);
                    drop(state);
                    drop(prepared);
                    return Poll::Pending;
                }
                Registration::Replaced(previous) => {
                    drop(state);
                    // The old waker's destructor can change the queue, so check it once more.
                    drop(previous);
                    replaced = true;
                }
                Registration::NeedsClone => {
                    drop(state);
                    // #[gamma::skip(stmt.delete_assign, option.some_to_none, tag = "timeout", reason = "Without a prepared clone the wait never registers and retries forever; Gamma reports the hang as a timeout.")]
                    prepared = Some(waker.clone());
                }
            }
        }
    }

    /// Unregisters a cancelled send. A consumed key means this sender was
    /// woken for capacity it will not use, so that wake passes to the next sender.
    // Out of line, so dropping a future that never waited stays small.
    #[inline(never)]
    fn cancel_send(&self, key: Key) {
        self.release_send(Some(key), false);
    }

    /// Removes a send registration and returns a sink's unused reservation.
    ///
    /// Capacity this sender was woken for, or held in reserve, passes to the next sender.
    fn release_send(&self, registration: Option<Key>, reserved: bool) {
        let mut state = self.state();
        let own = registration.and_then(|key| state.send_waiters.remove(key));
        // #[gamma::skip(logical.and_remove_left, tag = "equivalent", reason = "Callers pass no registration only together with a reservation, and a reservation forwards on its own.")]
        let notified = registration.is_some() && own.is_none();
        if reserved {
            state.reserved -= 1;
            // The released reservation can turn a full queue into one with space.
            self.publish(&mut state);
        }
        // Closing drains every waiter, so a closed queue has no sender to forward to.
        let forwarded = if (notified || reserved) && self.has_capacity(state.occupied()) {
            state.send_waiters.pop_front()
        } else {
            None
        };
        drop(state);
        drop(own);
        if let Some(forwarded) = forwarded {
            forwarded.wake();
        }
    }
    /// Unregisters a cancelled receive. A consumed key means this receiver was
    /// woken for a value it will not take, so that wake passes to the next receiver.
    // Out of line, so dropping a future that never waited stays small.
    #[inline(never)]
    fn cancel_receive(&self, key: Key) {
        let mut state = self.state();
        let own = state.receive_waiters.remove(key);
        let forwarded = if own.is_none() && !state.values.is_empty() {
            state.receive_waiters.pop_front()
        } else {
            None
        };
        drop(state);
        drop(own);
        if let Some(forwarded) = forwarded {
            forwarded.wake();
        }
    }

    /// Removes one sender. The last sender closes the receive side and wakes
    /// the waiting receivers.
    fn release_sender(&self) {
        let receivers = {
            let mut state = self.state();
            state.senders -= 1;
            if state.senders != 0 {
                return;
            }
            self.publish(&mut state);
            let mut receivers = WakeList::new();
            drain_waiters(&mut state.receive_waiters, &mut receivers);
            receivers
        };
        self.record_without_location(EventKind::ChannelClose);
        receivers.wake();
    }

    #[track_caller]
    fn close(&self) -> bool {
        let wakers = {
            let mut state = self.state();
            if state.closed {
                return false;
            }
            state.closed = true;
            self.publish(&mut state);
            let mut wakers = WakeList::new();
            drain_waiters(&mut state.send_waiters, &mut wakers);
            drain_waiters(&mut state.receive_waiters, &mut wakers);
            wakers
        };
        self.record(EventKind::ChannelClose);
        wakers.wake();
        true
    }
}

fn drain_waiters(waiters: &mut SlotList<Waker>, wakers: &mut WakeList) {
    while let Some(waker) = waiters.pop_front() {
        wakers.push(waker, waiters.len());
    }
}

/// Sending endpoint of a queue channel.
///
/// With the `futures-sink` feature, `Sender` implements [`futures_sink::Sink`].
/// Its `poll_ready` reserves capacity in a bounded queue, so the following
/// `start_send` cannot find the queue full. Flushing has nothing to wait for.
/// Closing the sink releases a reservation and disconnects this sender. Later
/// sends through it fail, and so do sends through clones made from it after
/// the close. Other senders, including clones made before the close, stay
/// connected.
///
/// The channel closes when its last connected sender is dropped or closed as a
/// sink, or when [`close`](Self::close) is called. Receivers then get the
/// buffered values first, and then see that the channel is closed.
pub struct Sender<T> {
    shared: Arc<QueueShared<T>>,
    #[cfg(any(test, feature = "futures-sink"))]
    sink: SinkState,
}

/// A sender's `Sink` progress: its send registration, whether it holds a
/// reservation, and whether `poll_close` disconnected it.
#[cfg(any(test, feature = "futures-sink"))]
#[derive(Debug, Default)]
struct SinkState {
    registration: Option<Key>,
    reserved: bool,
    // The sender no longer counts as an open sender, so its sends fail.
    disconnected: bool,
}

/// Prevents duplicate contention events when a readiness probe hands off to waiting.
#[derive(Clone, Copy, Debug)]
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
    /// Returns [`Error`] with `value` if all receivers are gone, the channel
    /// was closed, or closing this sender as a sink disconnected it.
    #[track_caller]
    pub fn send_async(&self, value: T) -> impl Future<Output = Result<(), Error<T>>> {
        self.send_future(value, Location::caller())
    }

    #[cfg(any(test, feature = "futures-sink"))]
    fn send_future(&self, value: T, location: &'static Location<'static>) -> SendFuture<'_, T> {
        SendFuture::new(&self.shared, value, ContentionRecording::Pending, location).disconnected(self.sink.disconnected)
    }

    #[cfg(not(any(test, feature = "futures-sink")))]
    fn send_future(&self, value: T, location: &'static Location<'static>) -> SendFuture<'_, T> {
        SendFuture::new(&self.shared, value, ContentionRecording::Pending, location)
    }

    // Returns whether `Sink::poll_close` disconnected this sender.
    #[cfg(any(test, feature = "futures-sink"))]
    const fn is_disconnected(&self) -> bool {
        self.sink.disconnected
    }

    #[cfg(not(any(test, feature = "futures-sink")))]
    #[expect(clippy::unused_self, reason = "only the Sink implementation can disconnect a sender")]
    const fn is_disconnected(&self) -> bool {
        false
    }

    /// Sends `value`, blocking the current thread while a bounded channel is full.
    ///
    /// If the channel is full, the thread first waits for a short time without
    /// blocking, because a receiver often frees space soon. Then it blocks.
    ///
    /// This method must not run on an executor thread required to make progress
    /// on a task receiving from this channel.
    ///
    /// # Errors
    ///
    /// Returns [`Error`] with `value` if all receivers are gone, the channel
    /// was closed, or closing this sender as a sink disconnected it.
    #[track_caller]
    pub fn send(&self, value: T) -> Result<(), Error<T>> {
        let location = Location::caller();
        if self.is_disconnected() {
            return Err(Error::with_value(ERROR_CLOSED, value));
        }
        match self.shared.try_send(value, location) {
            Ok(()) => Ok(()),
            Err((ERROR_CLOSED, value)) => Err(Error::with_value(ERROR_CLOSED, value)),
            Err((code, value)) => {
                debug_assert_eq!(code, ERROR_FULL, "queue send reports only full or closed");
                self.send_full(value, location)
            }
        }
    }

    // Out of line, so the ready send stays small enough to inline.
    #[cold]
    #[inline(never)]
    fn send_full(&self, value: T, location: &'static Location<'static>) -> Result<(), Error<T>> {
        self.shared.record_at(EventKind::ChannelSendContention, location);
        // A park and the matching unpark cost far more than a short wait, and
        // producers that outpace a receiver would pay them for most values.
        // The send future checks the queue again.
        // #[gamma::skip(stmt.delete_call, tag = "equivalent", reason = "The brief wait only avoids a park; the send future checks the queue again either way.")]
        wait_briefly_until(|| self.shared.send_ready_hint());
        block_on(SendFuture::new(&self.shared, value, ContentionRecording::Recorded, location))
    }

    /// Attempts to send `value` without waiting.
    ///
    /// # Errors
    ///
    /// Returns an error when a bounded channel has no capacity, receivers no
    /// longer accept values, or closing this sender as a sink disconnected it.
    #[track_caller]
    pub fn try_send(&self, value: T) -> Result<(), Error<T>> {
        let location = Location::caller();
        if self.is_disconnected() {
            return Err(Error::with_value(ERROR_CLOSED, value));
        }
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

    /// Returns whether this sender can no longer send: receivers no longer
    /// accept new values, or closing it as a sink disconnected it.
    #[must_use]
    pub fn is_closed(&self) -> bool {
        self.is_disconnected() || self.shared.status() & STATUS_SEND_CLOSED != 0
    }

    /// Returns the number of buffered values.
    #[must_use]
    pub fn len(&self) -> usize {
        self.shared.state().values.len()
    }

    /// Returns whether the channel contains no buffered values.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.shared.is_empty()
    }

    /// Returns whether a bounded channel has no room for another value.
    ///
    /// An unbounded channel is never full. Like [`is_empty`](Self::is_empty),
    /// the answer can change at once when another endpoint sends or receives.
    #[must_use]
    pub fn is_full(&self) -> bool {
        self.shared.status() & STATUS_FULL != 0
    }

    /// Returns the configured bound, or `None` for an unbounded channel.
    #[must_use]
    pub fn capacity(&self) -> Option<usize> {
        self.shared.capacity.map(NonZeroUsize::get)
    }

    /// Frees the buffer of an empty channel that received no value since the
    /// previous call.
    ///
    /// It works like [`Receiver::release_idle_buffer`], and both endpoints
    /// share one record of the previous call.
    ///
    /// # Examples
    ///
    /// ```
    /// use performables::sync::channel;
    ///
    /// let (sender, _receiver) = channel::bounded::<u64>(64);
    ///
    /// // No value arrived since the channel was created, so the call frees the
    /// // room that `bounded` allocated for 64 values.
    /// assert!(sender.release_idle_buffer());
    /// ```
    #[expect(
        clippy::must_use_candidate,
        reason = "a caller on a timer usually does not need to know whether a buffer was freed"
    )]
    pub fn release_idle_buffer(&self) -> bool {
        self.shared.release_idle_buffer()
    }
}

impl<T> Clone for Sender<T> {
    fn clone(&self) -> Self {
        // A clone of a disconnected sender is disconnected too and does not count.
        #[cfg(any(test, feature = "futures-sink"))]
        if self.sink.disconnected {
            return Self {
                shared: Arc::clone(&self.shared),
                sink: SinkState {
                    disconnected: true,
                    ..SinkState::default()
                },
            };
        }
        // The count only changes away from zero, so the published closure state holds.
        self.shared.state().senders += 1;
        Self {
            shared: Arc::clone(&self.shared),
            #[cfg(any(test, feature = "futures-sink"))]
            sink: SinkState::default(),
        }
    }
}

impl<T> Drop for Sender<T> {
    fn drop(&mut self) {
        #[cfg(any(test, feature = "futures-sink"))]
        {
            self.release_sink();
            // `poll_close` already removed a disconnected sender from the count.
            if self.sink.disconnected {
                return;
            }
        }
        self.shared.release_sender();
    }
}

impl<T> fmt::Debug for Sender<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Sender")
            .field("len", &self.len())
            .field("capacity", &self.capacity())
            .field("closed", &self.is_closed())
            .finish_non_exhaustive()
    }
}

/// Receiving endpoint of a queue channel.
///
/// With the `futures-stream` feature, `Receiver` implements
/// [`futures_core::Stream`]. The stream yields buffered values, waits while the
/// queue is empty, and ends once the channel is closed and drained.
pub struct Receiver<T> {
    shared: Arc<QueueShared<T>>,
    // The wait list entry of a pending `poll_recv` or `Stream::poll_next`.
    registration: Option<Key>,
    confirmed: ConfirmedWait,
}

/// The wait that the last `Pending` of a receiver left in the wait list.
///
/// Each poll that takes the lock replaces it. A poll that confirms no wait
/// leaves the default, which matches no waker. A recorded wait cannot match
/// after its entry leaves the list: a send that takes the entry changes the
/// count, a receive can take a value only after such a send queued it, and
/// closure sets `STATUS_RECEIVE_CLOSED`.
#[derive(Clone, Copy, Debug, Default)]
struct ConfirmedWait {
    // The addresses of the waker in the entry, which the entry keeps alive.
    // The default identity matches no waker.
    waker: WakerIdentity,
    // The receive wake count of the status word at that poll.
    wakes: usize,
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
        RecvFuture::new(&self.shared, ContentionRecording::Pending, Location::caller())
    }

    /// Polls for the next value.
    ///
    /// While the channel is empty, the task of `cx` gets a wake-up when a value
    /// arrives or the channel closes.
    ///
    /// Use it in your own `poll` function, for example to check this channel
    /// and other sources in a fixed order. The receiver keeps its place in the
    /// wait list between calls, and only the waker from the most recent call
    /// gets the wake-up. A value or a close ends the wait.
    ///
    /// With more than one receiver, a receiver that returned
    /// [`Poll::Pending`] can take the wake-up for the next value. Poll it
    /// again or drop it, so that the value can reach another receiver. Until
    /// then, do not let another task wait on this receiver with
    /// [`recv_async`](Self::recv_async) or [`recv`](Self::recv): the next
    /// wake-up can go to the waker of the last `poll_recv` call.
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
        if self.wait_is_confirmed(cx.waker()) {
            return Poll::Pending;
        }
        let location = Location::caller();
        let waiting = self.registration.is_some();
        let mut confirmed = None;
        let result = self
            .shared
            .poll_receive(&mut self.registration, cx.waker(), location, &mut confirmed);
        self.confirmed = confirmed.unwrap_or_default();
        // A wait records contention once, when it joins the wait list.
        if result.is_pending() && !waiting {
            self.shared.record_at(EventKind::ChannelReceiveContention, location);
        }
        result
    }

    /// Returns whether the wait of the last `Pending` still holds without the lock.
    ///
    /// It holds while no send took the entry out of the wait list, the channel
    /// is open, and `waker` has the addresses of the waker in the entry, so it
    /// wakes the same task. That poll found the queue empty, and a send that
    /// queues a value takes a waiter out, so a value in the queue also changes
    /// the count.
    fn wait_is_confirmed(&self, waker: &Waker) -> bool {
        if self.confirmed.waker != WakerIdentity::of(waker) {
            return false;
        }
        let status = self.shared.status();
        status & STATUS_RECEIVE_CLOSED == 0 && status & !STATUS_FLAGS == self.confirmed.wakes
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
        // Rebuilding the result field by field keeps the compiler from copying
        // it whole right after the callee wrote it, which stalls the CPU.
        match self.try_recv() {
            Ok(value) => Ok(value),
            Err(error) if error.is_empty() => self.recv_empty(Location::caller()),
            Err(error) => Err(error),
        }
    }

    // Out of line, so the ready receive stays small enough to inline.
    #[cold]
    #[inline(never)]
    fn recv_empty(&self, location: &'static Location<'static>) -> Result<T, Error> {
        block_on(RecvFuture::new(&self.shared, ContentionRecording::Recorded, location))
    }

    /// Receives the next value, blocking for at most `timeout`.
    ///
    /// # Errors
    ///
    /// Returns an error if the deadline expires or the channel closes while
    /// drained.
    #[track_caller]
    pub fn recv_timeout(&self, timeout: Duration) -> Result<T, Error> {
        let deadline = Timeout::new(timeout);
        match self.try_recv() {
            Err(error) if error.is_empty() => {}
            result => return result,
        }
        // Preserve both the original timeout budget and the first contention event.
        let receiving = RecvFuture::new(&self.shared, ContentionRecording::Recorded, Location::caller());
        match block_on_until(receiving, deadline) {
            Some(Ok(value)) => Ok(value),
            Some(Err(error)) => Err(error),
            None => Err(Error::without_value(ERROR_TIMEOUT)),
        }
    }

    /// Attempts to receive the next value without waiting.
    ///
    /// An empty or closed channel is reported without taking its lock.
    ///
    /// # Errors
    ///
    /// Returns an error when no value is currently buffered.
    #[track_caller]
    pub fn try_recv(&self) -> Result<T, Error> {
        let location = Location::caller();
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
        self.shared.status() & STATUS_RECEIVE_CLOSED != 0
    }

    /// Returns the number of buffered values.
    #[must_use]
    pub fn len(&self) -> usize {
        self.shared.state().values.len()
    }

    /// Returns whether the channel contains no buffered values.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.shared.is_empty()
    }

    /// Returns the configured bound, or `None` for an unbounded channel.
    #[must_use]
    pub fn capacity(&self) -> Option<usize> {
        self.shared.capacity.map(NonZeroUsize::get)
    }

    /// Frees the buffer of an empty channel that received no value since the
    /// previous call.
    ///
    /// The buffer of a channel keeps its largest size. A channel that was busy
    /// once and is quiet now, for example the mailbox of an idle actor, keeps
    /// memory that it does not use. Call this method from a slow timer, for
    /// example once a minute, for each channel that can stay quiet.
    ///
    /// The first call counts from the creation of the channel, and the
    /// endpoints of a channel share one record of the previous call. Values that
    /// arrive after a release get room as they queue up, as in a channel from
    /// [`bounded_lazy`]. This is also true for a channel from [`bounded`].
    ///
    /// Returns `true` if the call freed a buffer. Returns `false` if the
    /// channel holds values, received a value since the previous call, or has
    /// no buffer.
    ///
    /// # Examples
    ///
    /// ```
    /// use performables::sync::channel;
    ///
    /// # fn main() -> Result<(), Box<dyn std::error::Error>> {
    /// let (sender, receiver) = channel::bounded_lazy::<u64>(64);
    /// sender.try_send(1)?;
    /// assert_eq!(receiver.try_recv()?, 1);
    ///
    /// // A value arrived since the channel was created, so the buffer stays.
    /// assert!(!receiver.release_idle_buffer());
    /// // No value arrived since the previous call, so this call frees it.
    /// assert!(receiver.release_idle_buffer());
    /// # Ok(())
    /// # }
    /// ```
    #[expect(
        clippy::must_use_candidate,
        reason = "a caller on a timer usually does not need to know whether a buffer was freed"
    )]
    pub fn release_idle_buffer(&self) -> bool {
        self.shared.release_idle_buffer()
    }
}

impl<T> Clone for Receiver<T> {
    fn clone(&self) -> Self {
        // The count only changes away from zero, so the published closure state holds.
        self.shared.state().receivers += 1;
        Self {
            shared: Arc::clone(&self.shared),
            registration: None,
            confirmed: ConfirmedWait::default(),
        }
    }
}

impl<T> Drop for Receiver<T> {
    fn drop(&mut self) {
        // Count the receiver out before the cancel below, which can run waker
        // code. A waker that panics then cannot leave the channel open with
        // no receiver. The buffered values leave the lock first, because
        // their destructors can use this channel.
        let (senders, buffered) = {
            let mut state = self.shared.state();
            state.receivers -= 1;
            if state.receivers != 0 {
                (None, VecDeque::new())
            } else {
                state.closed = true;
                let buffered = std::mem::take(&mut state.values);
                self.shared.publish(&mut state);
                let mut senders = WakeList::new();
                drain_waiters(&mut state.send_waiters, &mut senders);
                (Some(senders), buffered)
            }
        };
        if let Some(senders) = senders {
            self.shared.record_without_location(EventKind::ChannelClose);
            senders.wake();
        }
        if let Some(key) = self.registration.take() {
            self.shared.cancel_receive(key);
        }
        drop(buffered);
    }
}

impl<T> fmt::Debug for Receiver<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Receiver")
            .field("len", &self.len())
            .field("capacity", &self.capacity())
            .field("closed", &self.is_closed())
            .finish_non_exhaustive()
    }
}

#[cfg(any(test, feature = "futures-sink"))]
impl<T> Sender<T> {
    /// Returns an unused `Sink` reservation and removes the sink's registration.
    fn release_sink(&mut self) {
        let registration = self.sink.registration.take();
        let reserved = std::mem::take(&mut self.sink.reserved);
        if registration.is_some() || reserved {
            self.shared.release_send(registration, reserved);
        }
    }
}

#[cfg(any(test, feature = "futures-sink"))]
impl<T> futures_sink::Sink<T> for Sender<T> {
    type Error = Error;

    /// Reserves capacity for one value, waiting while a bounded queue is full.
    ///
    /// Returns an error once receivers no longer accept values.
    #[track_caller]
    fn poll_ready(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Result<(), Error>> {
        let this = self.get_mut();
        if this.sink.disconnected {
            return Poll::Ready(Err(Error::without_value(ERROR_CLOSED)));
        }
        if this.sink.reserved {
            // A reservation does not keep the channel open, so report a later closure.
            return Poll::Ready(if this.shared.status() & STATUS_SEND_CLOSED == 0 {
                Ok(())
            } else {
                Err(Error::without_value(ERROR_CLOSED))
            });
        }
        let waiting = this.sink.registration.is_some();
        let shared = &*this.shared;
        let reservation = shared.poll_send_ready(&mut this.sink.registration, cx.waker(), |state| {
            let open = !state.send_is_closed();
            // #[gamma::skip(cond.always_true, tag = "equivalent", reason = "Closure is permanent, and every capacity check reads closure first, so a reservation on a closed queue changes nothing.")]
            if open {
                state.reserved += 1;
                // The reservation can fill the queue.
                shared.publish(state);
            }
            open
        });
        match reservation {
            Poll::Ready(reserved) => {
                this.sink.reserved = reserved;
                Poll::Ready(if reserved {
                    Ok(())
                } else {
                    Err(Error::without_value(ERROR_CLOSED))
                })
            }
            Poll::Pending => {
                if !waiting {
                    shared.record(EventKind::ChannelSendContention);
                }
                Poll::Pending
            }
        }
    }

    /// Sends `item` into the capacity that `poll_ready` reserved.
    ///
    /// Without a reservation, a full bounded queue rejects the item, as
    /// [`try_send`](Sender::try_send) does. A rejected item is dropped.
    #[track_caller]
    fn start_send(self: Pin<&mut Self>, item: T) -> Result<(), Error> {
        let location = Location::caller();
        let this = self.get_mut();
        if this.sink.disconnected {
            return Err(Error::without_value(ERROR_CLOSED));
        }
        let reserved = std::mem::take(&mut this.sink.reserved);
        let shared = &*this.shared;
        let mut state = shared.state();
        if reserved {
            state.reserved -= 1;
        }
        let rejected = if state.send_is_closed() {
            Some(ERROR_CLOSED)
        } else {
            (!shared.has_capacity(state.occupied())).then_some(ERROR_FULL)
        };
        if let Some(kind) = rejected {
            drop(state);
            if kind == ERROR_FULL {
                shared.record_at(EventKind::ChannelSendContention, location);
            }
            drop(item);
            return Err(Error::without_value(kind));
        }
        let (receiver, high_watermark) = shared.push(&mut state, item);
        drop(state);
        shared.sent(receiver, high_watermark, location);
        Ok(())
    }

    /// Completes at once: `start_send` buffers each item before it returns.
    fn poll_flush(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<Result<(), Error>> {
        Poll::Ready(Ok(()))
    }

    /// Releases an unused reservation and disconnects this sender.
    ///
    /// Other senders stay connected. If this was the last connected sender,
    /// receivers get the buffered values and then see the channel close.
    fn poll_close(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<Result<(), Error>> {
        let this = self.get_mut();
        this.release_sink();
        if !std::mem::replace(&mut this.sink.disconnected, true) {
            this.shared.release_sender();
        }
        Poll::Ready(Ok(()))
    }
}

#[cfg(any(test, feature = "futures-stream"))]
impl<T> futures_core::Stream for Receiver<T> {
    type Item = T;

    #[track_caller]
    fn poll_next(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<T>> {
        self.get_mut().poll_recv(cx).map(Result::ok)
    }
}

/// Sends one value, waiting while a bounded queue is full.
///
/// The future owns its registration key. A completed poll removes any
/// registration it still holds, so dropping a finished future takes no lock.
struct SendFuture<'a, T> {
    shared: &'a QueueShared<T>,
    value: Option<T>,
    registration: Option<Key>,
    contention: ContentionRecording,
    location: &'static Location<'static>,
    // Set when `Sink::poll_close` disconnected the sender, so the send fails.
    #[cfg(any(test, feature = "futures-sink"))]
    disconnected: bool,
}

impl<'a, T> SendFuture<'a, T> {
    const fn new(shared: &'a QueueShared<T>, value: T, contention: ContentionRecording, location: &'static Location<'static>) -> Self {
        Self {
            shared,
            value: Some(value),
            registration: None,
            contention,
            location,
            #[cfg(any(test, feature = "futures-sink"))]
            disconnected: false,
        }
    }

    #[cfg(any(test, feature = "futures-sink"))]
    const fn disconnected(mut self, disconnected: bool) -> Self {
        self.disconnected = disconnected;
        self
    }
}

// The value is moved, never pinned, so the future can move between polls.
impl<T> Unpin for SendFuture<'_, T> {}

impl<T> Future for SendFuture<'_, T> {
    type Output = Result<(), Error<T>>;

    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        let this = self.get_mut();
        #[cfg(any(test, feature = "futures-sink"))]
        if this.disconnected {
            let value = this.value.take().expect("a send future completes once and then holds no value");
            return Poll::Ready(Err(Error::with_value(ERROR_CLOSED, value)));
        }
        let result = this
            .shared
            .poll_send(&mut this.value, &mut this.registration, cx.waker(), this.location);
        if result.is_pending() && matches!(this.contention, ContentionRecording::Pending) {
            this.shared.record_at(EventKind::ChannelSendContention, this.location);
            this.contention = ContentionRecording::Recorded;
        }
        result
    }
}

impl<T> Drop for SendFuture<'_, T> {
    fn drop(&mut self) {
        if let Some(key) = self.registration.take() {
            self.shared.cancel_send(key);
        }
    }
}

/// Receives one value, waiting while the queue is empty.
///
/// The future takes the value itself on its completing poll and owns its
/// registration key, so dropping a finished future takes no lock.
struct RecvFuture<'a, T> {
    shared: &'a QueueShared<T>,
    registration: Option<Key>,
    contention: ContentionRecording,
    location: &'static Location<'static>,
}

impl<'a, T> RecvFuture<'a, T> {
    const fn new(shared: &'a QueueShared<T>, contention: ContentionRecording, location: &'static Location<'static>) -> Self {
        Self {
            shared,
            registration: None,
            contention,
            location,
        }
    }
}

impl<T> Future for RecvFuture<'_, T> {
    type Output = Result<T, Error>;

    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        let this = self.get_mut();
        // A future is usually polled once before its wake, so it keeps no confirmed wait.
        let result = this
            .shared
            .poll_receive(&mut this.registration, cx.waker(), this.location, &mut None);
        if result.is_pending() && matches!(this.contention, ContentionRecording::Pending) {
            this.shared.record_at(EventKind::ChannelReceiveContention, this.location);
            this.contention = ContentionRecording::Recorded;
        }
        result
    }
}

impl<T> Drop for RecvFuture<'_, T> {
    fn drop(&mut self) {
        if let Some(key) = self.registration.take() {
            self.shared.cancel_receive(key);
        }
    }
}

/// Creates a channel that transfers at most one value.
///
/// Both endpoints share one allocation. Sending and receiving each use one
/// atomic state transition, and the receiver keeps at most one waker.
pub fn oneshot<T>() -> (OneshotSender<T>, OneshotReceiver<T>) {
    let shared = Arc::new(OneshotShared {
        state: AtomicU8::new(0),
        value: UnsafeCell::new(None),
        waker: UnsafeCell::new(None),
    });
    (
        OneshotSender {
            shared: Arc::clone(&shared),
            active: true,
        },
        OneshotReceiver {
            shared,
            registered: WakerIdentity::NONE,
            active: true,
            contention_recorded: false,
            poll_location: None,
        },
    )
}

// Oneshot state bits. Every transition is one atomic read-modify-write, so the
// sender's completion, the receiver's waker publication and the receiver's
// closure are totally ordered. Slot ownership follows from those transitions:
//
// - The sender alone writes the value slot before ONESHOT_COMPLETE. After it,
//   only the receiver accesses the slot, unless the completion observed
//   ONESHOT_CLOSED. Then the sender takes its value back.
// - The receiver alone accesses the waker slot while ONESHOT_WAKER is clear,
//   and while the sender has not completed. An open receiver keeps a waker in
//   the slot while ONESHOT_WAKER is set. A completion that observes
//   ONESHOT_WAKER without ONESHOT_CLOSED hands the slot to the sender, which
//   takes the waker to wake it; the receiver then never touches the slot again.
// - A completion that observes ONESHOT_CLOSED leaves the waker slot alone.
const ONESHOT_WAKER: u8 = 1;
const ONESHOT_COMPLETE: u8 = 2;
const ONESHOT_CLOSED: u8 = 4;

struct OneshotShared<T> {
    state: AtomicU8,
    value: UnsafeCell<Option<T>>,
    waker: UnsafeCell<Option<Waker>>,
}

// SAFETY: the state protocol above gives one endpoint at a time access to each
// slot, with acquire-release transitions ordering the handoffs. Endpoints on
// different threads therefore only move `T` and the waker between threads and
// never share a `&T`, so `T: Send` suffices.
unsafe impl<T: Send> std::marker::Sync for OneshotShared<T> {}

// Each state change is one atomic read-modify-write, and no change leaves a
// slot half-written, so a caught panic cannot expose a broken channel. The
// endpoints keep the unwind safety that the earlier mutex-based channel had.
impl<T> std::panic::RefUnwindSafe for OneshotShared<T> {}

impl<T> OneshotShared<T> {
    fn identity(&self) -> *const () {
        std::ptr::from_ref(self).cast::<()>()
    }

    /// Takes the registered waker after a completion that observed it.
    ///
    /// # Safety
    ///
    /// The caller's completing transition must have observed `ONESHOT_WAKER`
    /// without `ONESHOT_CLOSED`, which transfers the waker slot to the sender.
    unsafe fn take_registered_waker(&self) -> Waker {
        // SAFETY: the caller owns the waker slot by the protocol above.
        unsafe { (*self.waker.get()).take() }.expect("an open receiver keeps a waker in the slot while ONESHOT_WAKER is set")
    }
}

/// The address pair that `Waker::will_wake` compares.
///
/// The receiver remembers the waker it published, so a later poll from the same
/// task needs no access to the shared slot. `NONE`, which is also the default,
/// cannot match a real waker, whose vtable address is never zero.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
struct WakerIdentity([usize; 2]);

impl WakerIdentity {
    const NONE: Self = Self([0, 0]);

    fn of(waker: &Waker) -> Self {
        // #[gamma::skip(collection.reverse_array, tag = "equivalent", reason = "Every identity comes from this function, so a different field order compares the same way.")]
        Self([waker.data().addr(), std::ptr::from_ref(waker.vtable()).addr()])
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
    #[expect(clippy::missing_panics_doc, reason = "only unreachable panics")]
    #[track_caller]
    pub fn send(mut self, value: T) -> Result<(), Error<T>> {
        self.active = false;
        let shared = &*self.shared;
        // SAFETY: before ONESHOT_COMPLETE only the sender accesses the value
        // slot, and `send` consumes the only sender.
        unsafe { *shared.value.get() = Some(value) };
        // #[gamma::skip(expr.increment, tag = "equivalent", reason = "A completion that also sets ONESHOT_WAKER changes nothing: later readers check ONESHOT_COMPLETE first, and the sender reads only the previous state.")]
        let previous = shared.state.fetch_or(ONESHOT_COMPLETE, Ordering::AcqRel);
        if previous & ONESHOT_CLOSED != 0 {
            // SAFETY: the receiver closed before this completion, so it never
            // reads the value slot; the sender still owns it.
            let value = unsafe { (*shared.value.get()).take() }.expect("the sender stored its value before completing");
            return Err(Error::with_value(ERROR_CLOSED, value));
        }
        telemetry::record(EventKind::ChannelSend, shared.identity());
        if previous & ONESHOT_WAKER != 0 {
            // SAFETY: this completion observed a published waker and no closure.
            unsafe { shared.take_registered_waker() }.wake();
        }
        Ok(())
    }

    /// Returns whether the receiver has been dropped.
    #[must_use]
    pub fn is_closed(&self) -> bool {
        self.shared.state.load(Ordering::Acquire) & ONESHOT_CLOSED != 0
    }
}

impl<T> Drop for OneshotSender<T> {
    fn drop(&mut self) {
        if !self.active {
            return;
        }
        let shared = &*self.shared;
        // #[gamma::skip(expr.increment, tag = "equivalent", reason = "A completion that also sets ONESHOT_WAKER changes nothing: later readers check ONESHOT_COMPLETE first, and the sender reads only the previous state.")]
        let previous = shared.state.fetch_or(ONESHOT_COMPLETE, Ordering::AcqRel);
        telemetry::record_without_location(EventKind::ChannelClose, shared.identity());
        if previous & (ONESHOT_WAKER | ONESHOT_CLOSED) == ONESHOT_WAKER {
            // SAFETY: this completion observed a published waker and no closure.
            unsafe { shared.take_registered_waker() }.wake();
        }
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
    registered: WakerIdentity,
    active: bool,
    contention_recorded: bool,
    // The caller of the first `Future::poll`, which the events of the await use.
    poll_location: Option<&'static Location<'static>>,
}

impl<T> OneshotReceiver<T> {
    /// Blocks the current thread until the value arrives or the sender is dropped.
    ///
    /// # Errors
    ///
    /// Returns [`Error`] if the sender is dropped without sending.
    #[track_caller]
    pub fn recv(mut self) -> Result<T, Error> {
        let location = Location::caller();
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
        let location = Location::caller();
        let deadline = Timeout::new(timeout);
        if let Some(result) = self.take_result(location) {
            return result;
        }
        let receiving = OneshotWait {
            receiver: &mut self,
            location,
        };
        match block_on_until(receiving, deadline) {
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
        let location = Location::caller();
        if let Some(result) = self.take_result(location) {
            return result;
        }
        self.record_contention(location);
        Err(Error::without_value(ERROR_EMPTY))
    }

    /// Returns whether the sender was dropped without sending.
    #[must_use]
    pub fn is_closed(&self) -> bool {
        self.shared.state.load(Ordering::Acquire) & ONESHOT_COMPLETE != 0
            // SAFETY: after completion only the receiver accesses the value
            // slot, and `&self` excludes the receiver's mutating methods.
            && unsafe { (*self.shared.value.get()).is_none() }
    }

    fn take_result(&mut self, location: &'static Location<'static>) -> Option<Result<T, Error>> {
        (self.shared.state.load(Ordering::Acquire) & ONESHOT_COMPLETE != 0).then(|| self.finish(location))
    }

    /// Completes the receive. The caller has observed `ONESHOT_COMPLETE`.
    fn finish(&mut self, location: &'static Location<'static>) -> Result<T, Error> {
        // SAFETY: after completion only the receiver accesses the value slot,
        // and `&mut self` excludes every other receiver access.
        let value = unsafe { (*self.shared.value.get()).take() };
        self.registered = WakerIdentity::NONE;
        self.active = false;
        match value {
            Some(value) => {
                telemetry::record_at(EventKind::ChannelReceive, self.shared.identity(), location);
                telemetry::record_at(EventKind::ChannelClose, self.shared.identity(), location);
                Ok(value)
            }
            None => Err(Error::without_value(ERROR_CLOSED)),
        }
    }

    fn record_contention(&mut self, location: &'static Location<'static>) {
        if !self.contention_recorded {
            telemetry::record_at(EventKind::ChannelReceiveContention, self.shared.identity(), location);
            self.contention_recorded = true;
        }
    }

    fn poll_at(&mut self, waker: &Waker, location: &'static Location<'static>) -> Poll<Result<T, Error>> {
        let this = self;
        let shared = &*this.shared;
        let state = shared.state.load(Ordering::Acquire);
        if state & ONESHOT_COMPLETE != 0 {
            return Poll::Ready(this.finish(location));
        }
        // The receiver records an identity only while its published waker
        // keeps ONESHOT_WAKER set, and it recorded contention when it published.
        if this.registered == WakerIdentity::of(waker) {
            return Poll::Pending;
        }
        // Clone before any transition: a panicking clone leaves the registration intact.
        let replacement = waker.clone();
        // The published clone keeps its addresses alive, so no other waker can
        // reuse them. Another task can reuse the addresses of `waker` after it drops.
        let identity = WakerIdentity::of(&replacement);
        // #[gamma::skip(cond.always_false, cond.always_true, cond.negate, relational.ne_to_eq, bitwise.and_to_or, bitwise.and_to_xor, literal.int_increment, reason = "Only a send that completes on another thread between these steps observes the order; the Loom model oneshot_waker_replacement_racing_a_send_wakes_a_current_waker checks it.")]
        if state & ONESHOT_WAKER != 0 {
            // Take the slot back before replacing the waker in it.
            // #[gamma::skip(unary.remove_not, reason = "Only a send that completes on another thread between these steps observes the order; the Loom model oneshot_waker_replacement_racing_a_send_wakes_a_current_waker checks it.")]
            let previous = shared.state.fetch_and(!ONESHOT_WAKER, Ordering::AcqRel);
            // #[gamma::skip(cond.always_false, reason = "Only a send that completes on another thread between these steps observes the order; the Loom model oneshot_waker_replacement_racing_a_send_wakes_a_current_waker checks it.")]
            if previous & ONESHOT_COMPLETE != 0 {
                // The sender owns the slot and wakes the previous waker.
                drop(replacement);
                return Poll::Ready(this.finish(location));
            }
        }
        // SAFETY: ONESHOT_WAKER is clear, so the receiver owns the waker slot. A
        // completion that already happened did not observe the flag and left it alone.
        let previous_waker = unsafe { (*shared.waker.get()).replace(replacement) };
        let previous = shared.state.fetch_or(ONESHOT_WAKER, Ordering::AcqRel);
        if previous & ONESHOT_COMPLETE != 0 {
            // SAFETY: the completion preceded this publication, so it did not
            // take the waker and the receiver still owns the slot.
            let published = unsafe { (*shared.waker.get()).take() };
            drop((previous_waker, published));
            return Poll::Ready(this.finish(location));
        }
        this.registered = identity;
        // The registration is published before caller code in this drop runs.
        drop(previous_waker);
        this.record_contention(location);
        Poll::Pending
    }
}

/// A blocking receive, whose events use the location of the blocking call.
struct OneshotWait<'a, T> {
    receiver: &'a mut OneshotReceiver<T>,
    location: &'static Location<'static>,
}

impl<T> Future for OneshotWait<'_, T> {
    type Output = Result<T, Error>;

    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        let this = self.get_mut();
        this.receiver.poll_at(cx.waker(), this.location)
    }
}

impl<T> Future for OneshotReceiver<T> {
    type Output = Result<T, Error>;

    #[track_caller]
    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        let location = *self.poll_location.get_or_insert(Location::caller());
        self.poll_at(cx.waker(), location)
    }
}

impl<T> Drop for OneshotReceiver<T> {
    fn drop(&mut self) {
        if !self.active {
            return;
        }
        let shared = &*self.shared;
        // #[gamma::skip(expr.increment, tag = "equivalent", reason = "A closure that also sets ONESHOT_WAKER changes nothing: the sender checks ONESHOT_CLOSED before it reads ONESHOT_WAKER.")]
        let previous = shared.state.fetch_or(ONESHOT_CLOSED, Ordering::AcqRel);
        telemetry::record_without_location(EventKind::ChannelClose, shared.identity());
        // #[gamma::skip(cond.always_true, reason = "After a completion the sender is gone or runs only its wake, so either slot release drops the value with the last reference; only a send on another thread observes which slot the receiver takes, and the Loom model oneshot_receiver_drop_racing_a_send_accounts_for_the_value_once checks it.")]
        if previous & ONESHOT_COMPLETE == 0 {
            // SAFETY: the sender has not completed and checks ONESHOT_CLOSED
            // before touching the waker slot, so the receiver still owns it.
            drop(unsafe { (*shared.waker.get()).take() });
        } else {
            // SAFETY: after completion only the receiver accesses the value
            // slot. The waker slot belongs to the sender if it was published.
            drop(unsafe { (*shared.value.get()).take() });
        }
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
        let mut waiting = std::pin::pin!(super::SendFuture::new(
            &sender.shared,
            7,
            super::ContentionRecording::Pending,
            std::panic::Location::caller()
        ));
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
    fn an_empty_receive_woken_by_a_send_takes_three_state_locks() {
        let (sender, receiver) = super::unbounded::<u32>();
        let mut receiving = Box::pin(receiver.recv_async());
        let mut context = Context::from_waker(Waker::noop());
        crate::sync::effects::take();
        assert!(receiving.as_mut().poll(&mut context).is_pending());
        sender.try_send(7).unwrap();
        assert_eq!(receiving.as_mut().poll(&mut context), Poll::Ready(Ok(7)));
        drop(receiving);
        assert_eq!(crate::sync::effects::take().locks, 3);
    }

    #[test]
    fn empty_and_closed_queue_checks_take_no_lock() {
        let (sender, receiver) = super::unbounded::<u32>();
        crate::sync::effects::take();
        assert!(receiver.try_recv().unwrap_err().is_empty());
        assert_eq!((receiver.is_empty(), receiver.is_closed()), (true, false));
        assert_eq!(crate::sync::effects::take().locks, 0);
        drop(sender);
        crate::sync::effects::take();
        assert!(receiver.try_recv().unwrap_err().is_closed());
        assert!(receiver.is_closed());
        // The first poll of a wait answers from the status word as well.
        let mut context = Context::from_waker(Waker::noop());
        let receiving = Box::pin(receiver.recv_async()).as_mut().poll(&mut context);
        assert!(matches!(receiving, Poll::Ready(Err(error)) if error.is_closed()));
        assert_eq!(crate::sync::effects::take().locks, 0);

        let (sender, receiver) = super::bounded::<u32>(1);
        sender.try_send(1).unwrap();
        crate::sync::effects::take();
        assert!(sender.try_send(2).unwrap_err().is_full());
        assert_eq!(crate::sync::effects::take().locks, 0);
        drop(receiver);
        crate::sync::effects::take();
        assert!(sender.try_send(3).unwrap_err().is_closed());
        assert!(sender.is_closed());
        let sending = Box::pin(sender.send_async(4)).as_mut().poll(&mut context);
        assert!(matches!(sending, Poll::Ready(Err(error)) if error.is_closed()));
        assert_eq!(crate::sync::effects::take().locks, 0);
    }

    #[test]
    fn drained_queue_reuses_its_first_slot() {
        let (sender, receiver) = super::bounded::<u32>(4);
        let front = || std::ptr::from_ref(sender.shared.state().values.front().unwrap()).addr();
        sender.try_send(1).unwrap();
        let first = front();
        assert_eq!(receiver.try_recv(), Ok(1));
        sender.try_send(2).unwrap();
        assert_eq!(front(), first);
    }

    #[test]
    fn a_released_idle_buffer_frees_its_storage() {
        let (sender, receiver) = super::bounded::<u32>(8);
        assert!(sender.shared.state().values.capacity() >= 8);
        assert!(receiver.release_idle_buffer());
        assert_eq!(sender.shared.state().values.capacity(), 0);
    }

    #[test]
    fn closure_makes_a_full_queue_ready_for_sends() {
        let (sender, _receiver) = super::bounded::<u32>(1);
        sender.try_send(1).unwrap();
        assert!(!sender.shared.send_ready_hint());
        assert!(sender.close());
        assert!(sender.shared.send_ready_hint());
    }

    #[test]
    fn a_sink_reservation_that_fills_the_queue_rejects_sends_without_the_lock() {
        use futures_sink::Sink as _;

        let (mut sink, _receiver) = super::bounded::<u32>(1);
        let other = sink.clone();
        assert!(Pin::new(&mut sink).poll_ready(&mut Context::from_waker(Waker::noop())).is_ready());
        crate::sync::effects::take();
        assert!(other.try_send(1).unwrap_err().is_full());
        assert_eq!(crate::sync::effects::take().locks, 0);
    }

    #[test]
    #[cfg(any(test, feature = "seismograph"))]
    fn a_blocking_send_that_finds_the_queue_full_records_contention_once() {
        use seismograph::recorder::event::EventKind as RecordedKind;

        crate::telemetry_test_util::enable_recording();
        let events = crate::telemetry_test_util::recorded_test_events;
        let (sender, receiver) = super::bounded::<u32>(1);
        // A stale full flag sends the blocking send into its wait, which then finds space.
        sender.shared.status.store(STATUS_FULL, Ordering::Release);
        let before = events(RecordedKind::ChannelSendContention);
        assert_eq!(sender.send(7), Ok(()));
        assert_eq!(events(RecordedKind::ChannelSendContention), before + 1);
        assert_eq!(receiver.try_recv(), Ok(7));
    }

    #[test]
    fn repolling_a_registered_wait_with_its_waker_takes_one_lock_and_no_clone() {
        let (_sender, receiver) = super::unbounded::<u32>();
        let counts = Arc::new(WakerCounts::default());
        let waker = counting_waker(&counts);
        let mut context = Context::from_waker(&waker);
        let mut receiving = Box::pin(receiver.recv_async());
        assert!(receiving.as_mut().poll(&mut context).is_pending());
        crate::sync::effects::take();
        for _ in 0..3 {
            assert!(receiving.as_mut().poll(&mut context).is_pending());
        }
        assert_eq!((crate::sync::effects::take().locks, counts.clones()), (3, 1));
        drop(receiving);
        // Cancellation takes one lock and releases the registered clone.
        assert_eq!((crate::sync::effects::take().locks, Arc::strong_count(&counts)), (1, 2));
    }

    #[test]
    fn a_current_receive_wait_is_confirmed_without_the_lock() {
        let (sender, mut receiver) = super::unbounded::<u32>();
        let counts = Arc::new(WakerCounts::default());
        let waker = counting_waker(&counts);
        let mut context = Context::from_waker(&waker);
        assert!(receiver.poll_recv(&mut context).is_pending());
        crate::sync::effects::take();
        assert!(receiver.poll_recv(&mut context).is_pending());
        assert_eq!(crate::sync::effects::take().locks, 0);
        sender.try_send(7).unwrap();
        assert_eq!(counts.wakes(), 1);
        assert_eq!(receiver.poll_recv(&mut context), Poll::Ready(Ok(7)));
    }

    #[test]
    fn a_receive_wait_that_another_task_polls_with_the_same_waker_addresses_wakes_that_task() {
        // An executor can poll each task with a waker at one address, and only
        // the clones point at a task. A registered clone keeps its own
        // addresses alive, but not those of the polling waker.
        let (sender, mut receiver) = super::unbounded::<u32>();
        let first = Arc::new(WakerCounts::default());
        let second = Arc::new(WakerCounts::default());
        let current = std::sync::Mutex::new(Arc::clone(&first));
        let waker = shared_polling_waker(&current);
        let mut context = Context::from_waker(&waker);
        assert!(receiver.poll_recv(&mut context).is_pending());
        *current.lock().unwrap() = Arc::clone(&second);
        assert!(receiver.poll_recv(&mut context).is_pending());
        sender.try_send(1).unwrap();
        // Only the waker of the most recent poll gets the wake-up.
        assert_eq!((first.wakes(), second.wakes()), (0, 1));
    }

    #[test]
    fn a_saturated_receive_wake_count_stays_and_confirms_no_wait() {
        let (sender, mut receiver) = super::unbounded::<u32>();
        let counts = Arc::new(WakerCounts::default());
        let waker = counting_waker(&counts);
        let mut context = Context::from_waker(&waker);
        // The next send that takes a waiter saturates the count.
        {
            let mut state = sender.shared.state();
            state.published = RECEIVE_WAKES_SATURATED - STATUS_RECEIVE_WAKE;
            sender.shared.status.store(state.published, Ordering::Release);
        }
        assert!(receiver.poll_recv(&mut context).is_pending());
        sender.try_send(1).unwrap();
        assert_eq!(receiver.shared.status() & !STATUS_FLAGS, RECEIVE_WAKES_SATURATED);
        assert_eq!(receiver.poll_recv(&mut context), Poll::Ready(Ok(1)));
        // A wait at the saturated count takes the lock on every poll.
        assert!(receiver.poll_recv(&mut context).is_pending());
        crate::sync::effects::take();
        assert!(receiver.poll_recv(&mut context).is_pending());
        assert!(crate::sync::effects::take().locks > 0);
        sender.try_send(2).unwrap();
        assert_eq!(receiver.shared.status() & !STATUS_FLAGS, RECEIVE_WAKES_SATURATED);
        assert_eq!(counts.wakes(), 2);
        assert_eq!(receiver.poll_recv(&mut context), Poll::Ready(Ok(2)));
    }

    #[test]
    fn a_receive_wait_that_a_send_consumed_registers_again() {
        let (sender, mut receiver) = super::unbounded::<u32>();
        let other = receiver.clone();
        let counts = Arc::new(WakerCounts::default());
        let waker = counting_waker(&counts);
        let mut context = Context::from_waker(&waker);
        assert!(receiver.poll_recv(&mut context).is_pending());
        // The send takes the entry out of the wait list, and another receiver takes the value.
        sender.try_send(1).unwrap();
        assert_eq!(other.try_recv(), Ok(1));
        crate::sync::effects::take();
        assert!(receiver.poll_recv(&mut context).is_pending());
        assert!(crate::sync::effects::take().locks > 0);
        assert!(receiver.poll_recv(&mut context).is_pending());
        assert_eq!(crate::sync::effects::take().locks, 0);
        sender.try_send(2).unwrap();
        assert_eq!(counts.wakes(), 2);
        assert_eq!(receiver.poll_recv(&mut context), Poll::Ready(Ok(2)));
    }

    #[test]
    fn a_receive_wait_from_another_task_takes_the_lock_once() {
        let (sender, mut receiver) = super::unbounded::<u32>();
        let other = receiver.clone();
        let first = Arc::new(WakerCounts::default());
        let second = Arc::new(WakerCounts::default());
        let first_waker = counting_waker(&first);
        let second_waker = counting_waker(&second);
        assert!(receiver.poll_recv(&mut Context::from_waker(&first_waker)).is_pending());
        // A send changes the receive wake count before the wait moves to another task.
        sender.try_send(0).unwrap();
        assert_eq!(other.try_recv(), Ok(0));
        assert!(receiver.poll_recv(&mut Context::from_waker(&first_waker)).is_pending());
        crate::sync::effects::take();
        assert!(receiver.poll_recv(&mut Context::from_waker(&second_waker)).is_pending());
        assert!(crate::sync::effects::take().locks > 0);
        assert!(receiver.poll_recv(&mut Context::from_waker(&second_waker)).is_pending());
        assert_eq!(crate::sync::effects::take().locks, 0);
        sender.try_send(3).unwrap();
        assert_eq!((first.wakes(), second.wakes()), (1, 1));
    }

    #[test]
    fn a_replaced_receive_wait_whose_entry_a_send_took_registers_again() {
        let (sender, mut receiver) = super::unbounded::<u32>();
        let hook_sender = sender.clone();
        let other = receiver.clone();
        // The replaced waker's destructor runs between the replacement and the
        // next lock. Its send takes the new entry, and another receiver takes the value.
        let replaced = drop_hook_waker(move || {
            hook_sender.try_send(5).unwrap();
            assert_eq!(other.try_recv(), Ok(5));
        });
        assert!(receiver.poll_recv(&mut Context::from_waker(&replaced)).is_pending());
        let counts = Arc::new(WakerCounts::default());
        let waker = counting_waker(&counts);
        let mut context = Context::from_waker(&waker);
        assert!(receiver.poll_recv(&mut context).is_pending());
        assert_eq!(counts.wakes(), 1);
        assert!(receiver.poll_recv(&mut context).is_pending());
        sender.try_send(6).unwrap();
        assert_eq!(counts.wakes(), 2);
        assert_eq!(receiver.poll_recv(&mut context), Poll::Ready(Ok(6)));
    }

    #[test]
    fn a_published_status_keeps_the_receive_wake_count() {
        use futures_sink::Sink as _;

        let (mut sink, mut receiver) = super::bounded::<u32>(2);
        let sender = sink.clone();
        let other = receiver.clone();
        let counts = Arc::new(WakerCounts::default());
        let waker = counting_waker(&counts);
        let mut context = Context::from_waker(&waker);
        assert!(receiver.poll_recv(&mut context).is_pending());
        sender.try_send(1).unwrap();
        assert_eq!(other.try_recv(), Ok(1));
        let count = receiver.shared.status() & !STATUS_FLAGS;
        // Dropping a sink with an unused reservation publishes recomputed flags.
        assert!(Pin::new(&mut sink).poll_ready(&mut Context::from_waker(Waker::noop())).is_ready());
        drop(sink);
        assert_eq!(receiver.shared.status() & !STATUS_FLAGS, count);
        assert!(receiver.poll_recv(&mut context).is_pending());
        sender.try_send(2).unwrap();
        assert_eq!(counts.wakes(), 2);
    }

    #[test]
    fn a_confirmed_receive_wait_ends_when_the_last_sender_leaves() {
        let (sender, mut receiver) = super::unbounded::<u32>();
        let counts = Arc::new(WakerCounts::default());
        let waker = counting_waker(&counts);
        let mut context = Context::from_waker(&waker);
        assert!(receiver.poll_recv(&mut context).is_pending());
        drop(sender);
        assert_eq!(counts.wakes(), 1);
        assert!(matches!(receiver.poll_recv(&mut context), Poll::Ready(Err(error)) if error.is_closed()));
    }

    #[test]
    fn a_send_into_a_backlog_without_waiters_leaves_the_status_unchanged() {
        let (sender, _receiver) = super::unbounded::<u32>();
        sender.try_send(1).unwrap();
        let status = sender.shared.status();
        sender.try_send(2).unwrap();
        assert_eq!(sender.shared.status(), status);
    }

    #[test]
    fn lock_checked_queue_operations_detect_state_newer_than_the_status() {
        let (sender, receiver) = super::bounded::<u32>(2);
        sender.shared.state().closed = true;
        assert_eq!(sender.shared.try_send(1, std::panic::Location::caller()), Err((ERROR_CLOSED, 1)));
        sender.shared.state().closed = false;
        sender.shared.state().values.extend([5, 6]);
        assert_eq!(sender.shared.try_send(7, std::panic::Location::caller()), Err((ERROR_FULL, 7)));
        sender.shared.state().values.clear();

        sender.shared.status.store(STATUS_NONEMPTY, Ordering::Release);
        assert!(receiver.shared.try_receive(std::panic::Location::caller()).unwrap_err().is_empty());
        sender.shared.state().closed = true;
        assert!(receiver.shared.try_receive(std::panic::Location::caller()).unwrap_err().is_closed());
    }

    #[test]
    fn a_stale_full_status_still_lets_a_send_complete_without_registering() {
        let (sender, _receiver) = super::bounded::<()>(1);
        sender.shared.status.store(STATUS_FULL, Ordering::Release);
        let counter = Arc::new(WakeCounter::default());
        let waker = Waker::from(Arc::clone(&counter));
        let mut waiting = Box::pin(super::SendFuture::new(
            &sender.shared,
            (),
            super::ContentionRecording::Pending,
            std::panic::Location::caller(),
        ));
        assert!(waiting.as_mut().poll(&mut Context::from_waker(&waker)).is_ready());
        assert!(waiting.registration.is_none());
        assert_eq!(Arc::strong_count(&counter), 2);
        assert_eq!(sender.len(), 1);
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
            let before = crate::telemetry_test_util::recorded_test_events(RecordedKind::ChannelSendContention);
            let mut future = Box::pin(sender.send_async(11));
            assert!(future.as_mut().poll(&mut Context::from_waker(Waker::noop())).is_pending());
            // The receive wakes the waiting send, but another sender takes the freed space first.
            assert_eq!(receiver.try_recv().unwrap(), 7);
            filler.try_send(99).unwrap();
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
            let before = crate::telemetry_test_util::recorded_test_events(RecordedKind::ChannelReceiveContention);
            let mut future = Box::pin(receiver.recv_async());
            assert!(future.as_mut().poll(&mut Context::from_waker(Waker::noop())).is_pending());
            // The send wakes the waiting receive, but another receiver takes the value first.
            sender.try_send(17).unwrap();
            assert_eq!(stealer.try_recv().unwrap(), 17);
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
        let mut first = Box::pin(sender.send_async(1));
        let mut second = Box::pin(sender.send_async(2));
        assert!(first.as_mut().poll(&mut Context::from_waker(Waker::noop())).is_pending());
        assert!(second.as_mut().poll(&mut Context::from_waker(&waker)).is_pending());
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
        assert_eq!(sender.shared.status(), STATUS_RECEIVE_CLOSED | STATUS_SEND_CLOSED);
        let state = sender.shared.state();
        assert_eq!(state.receivers, 0);
        assert!(state.closed);
        assert!(state.send_is_closed());
    }

    #[test]
    fn ready_queue_wait_does_not_materialize_waiter_storage() {
        let (sender, _receiver) = super::bounded::<u32>(1);
        let before = format!("{:?}", sender.shared.state().send_waiters);
        let mut wait = std::pin::pin!(super::SendFuture::new(
            &sender.shared,
            7,
            super::ContentionRecording::Pending,
            std::panic::Location::caller()
        ));
        assert!(
            wait.as_mut()
                .poll(&mut std::task::Context::from_waker(std::task::Waker::noop()))
                .is_ready()
        );
        assert_eq!(format!("{:?}", sender.shared.state().send_waiters), before);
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
    fn oneshot_completion_takes_the_published_waker() {
        for sent in [false, true] {
            let (sender, mut receiver) = super::oneshot::<u32>();
            let counter = Arc::new(WakeCounter::default());
            let waker = Waker::from(Arc::clone(&counter));
            assert!(Pin::new(&mut receiver).poll(&mut Context::from_waker(&waker)).is_pending());
            // The identity belongs to the published clone. Miri does not merge equal
            // vtables, so it can differ from the identity of `waker`.
            assert_ne!(receiver.registered, super::WakerIdentity::NONE);
            assert_eq!(Arc::strong_count(&counter), 3);
            if sent {
                sender.send(23).unwrap();
            } else {
                drop(sender);
            }
            assert_eq!((counter.0.load(Ordering::Relaxed), Arc::strong_count(&counter)), (1, 2));
            let result = receiver.take_result(std::panic::Location::caller()).unwrap();
            if sent {
                assert_eq!(result, Ok(23));
            } else {
                assert!(result.unwrap_err().is_closed());
            }
            assert_eq!(receiver.registered, super::WakerIdentity::NONE);
            assert!(!receiver.active);
        }
    }

    #[test]
    fn repolling_a_oneshot_with_its_waker_neither_clones_nor_transitions() {
        let (sender, mut receiver) = super::oneshot::<u32>();
        let counts = Arc::new(WakerCounts::default());
        let waker = counting_waker(&counts);
        let mut context = Context::from_waker(&waker);
        assert!(Pin::new(&mut receiver).poll(&mut context).is_pending());
        let state = receiver.shared.state.load(Ordering::Acquire);
        for _ in 0..3 {
            assert!(Pin::new(&mut receiver).poll(&mut context).is_pending());
        }
        assert_eq!((receiver.shared.state.load(Ordering::Acquire), counts.clones()), (state, 1));
        sender.send(5).unwrap();
        assert_eq!(Pin::new(&mut receiver).poll(&mut context), Poll::Ready(Ok(5)));
        // The send woke and released the only clone.
        assert_eq!((counts.wakes(), Arc::strong_count(&counts)), (1, 2));
    }
    #[test]
    fn ready_queue_poll_releases_its_registration_before_the_wait_drops() {
        for receiving in [false, true] {
            let (sender, receiver) = super::bounded::<u32>(1);
            let counter = Arc::new(WakeCounter::default());
            let waker = Waker::from(Arc::clone(&counter));
            let mut context = Context::from_waker(&waker);
            if receiving {
                let mut wait = Box::pin(super::RecvFuture::new(
                    &receiver.shared,
                    super::ContentionRecording::Recorded,
                    std::panic::Location::caller(),
                ));
                assert!(wait.as_mut().poll(&mut context).is_pending());
                assert_eq!(Arc::strong_count(&counter), 3);
                {
                    // Buffer a value without selecting the registered waiter.
                    let mut state = receiver.shared.state();
                    state.values.push_back(7);
                    receiver.shared.publish(&mut state);
                }
                assert_eq!(wait.as_mut().poll(&mut context), Poll::Ready(Ok(7)));
                assert!(wait.registration.is_none());
            } else {
                sender.try_send(5).unwrap();
                let mut wait = Box::pin(super::SendFuture::new(
                    &sender.shared,
                    7,
                    super::ContentionRecording::Recorded,
                    std::panic::Location::caller(),
                ));
                assert!(wait.as_mut().poll(&mut context).is_pending());
                assert_eq!(Arc::strong_count(&counter), 3);
                {
                    // Free capacity without selecting the registered waiter.
                    let mut state = sender.shared.state();
                    assert_eq!(state.values.pop_front(), Some(5));
                    sender.shared.publish(&mut state);
                }
                assert!(matches!(wait.as_mut().poll(&mut context), Poll::Ready(Ok(()))));
                assert!(wait.registration.is_none());
            }
            assert_eq!(Arc::strong_count(&counter), 2);
        }
    }

    #[test]
    fn oneshot_terminal_receive_marks_the_receiver_finished_before_future_drop() {
        use std::future::Future;
        use std::pin::Pin;
        use std::task::{Context, Waker};

        for sent in [false, true] {
            let (sender, mut receiver) = super::oneshot::<u32>();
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
            assert!(!receiver.active);
            assert_eq!(receiver.shared.state.load(Ordering::Acquire) & super::ONESHOT_CLOSED, 0);
        }
    }
    use std::collections::VecDeque;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::task::{Context, Poll, Wake, Waker};
    use std::time::{Duration, Instant};

    use super::{
        ERROR_CLOSED, ERROR_EMPTY, ERROR_FULL, ERROR_TIMEOUT, Error, QueueState, RECEIVE_WAKES_SATURATED, STATUS_FLAGS, STATUS_FULL,
        STATUS_NONEMPTY, STATUS_RECEIVE_CLOSED, STATUS_RECEIVE_WAKE, STATUS_SEND_CLOSED, SlotList, WatchChange, WatchChanged, bounded,
        oneshot, watch,
    };
    use crate::sync::test_waker::{WakerCounts, counting_waker, distinct_waker, drop_hook_waker, shared_polling_waker};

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
        wait_for_waiter(|| !shared.state().send_waiters.is_empty(), &worker);
        assert_eq!(receiver.try_recv(), Ok(7));
        assert_eq!(worker.join().unwrap(), Ok(()));
        assert_eq!(receiver.try_recv(), Ok(11));
    }

    #[test]
    fn blocking_queue_receive_waits_for_a_value() {
        let (sender, receiver) = bounded(1);
        let worker = std::thread::spawn(move || receiver.recv());
        wait_for_waiter(|| !sender.shared.state().receive_waiters.is_empty(), &worker);
        sender.try_send(17).unwrap();

        assert_eq!(worker.join().unwrap(), Ok(17));
    }

    #[test]
    fn timed_queue_receive_waits_for_value_and_close() {
        for close in [false, true] {
            let (sender, receiver) = bounded(1);
            let shared = Arc::clone(&sender.shared);
            let worker = std::thread::spawn(move || receiver.recv_timeout(Duration::from_mins(2)));
            wait_for_waiter(|| !shared.state().receive_waiters.is_empty(), &worker);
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
        wait_for_waiter(|| !sender.shared.state().receive_waiters.is_empty(), &worker);
        sender.try_send(17).unwrap();

        assert_eq!(worker.join().unwrap(), Ok(17));
    }

    #[test]
    fn blocking_oneshot_receive_waits_for_a_value() {
        let (sender, receiver) = oneshot();
        let worker = std::thread::spawn(move || receiver.recv());
        wait_for_waiter(|| sender.shared.state.load(Ordering::Acquire) & super::ONESHOT_WAKER != 0, &worker);
        sender.send(17).unwrap();

        assert_eq!(worker.join().unwrap(), Ok(17));
    }

    #[test]
    fn timed_oneshot_receive_waits_for_value_and_close() {
        for close in [false, true] {
            let (sender, receiver) = oneshot();
            let shared = Arc::clone(&sender.shared);
            let worker = std::thread::spawn(move || receiver.recv_timeout(Duration::from_mins(2)));
            wait_for_waiter(|| shared.state.load(Ordering::Acquire) & super::ONESHOT_WAKER != 0, &worker);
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
    fn dropping_unpolled_queue_waits_has_no_registration_to_cancel() {
        let (sender, receiver) = bounded::<()>(1);
        crate::sync::effects::take();
        drop(super::SendFuture::new(
            &sender.shared,
            (),
            super::ContentionRecording::Pending,
            std::panic::Location::caller(),
        ));
        drop(super::RecvFuture::new(
            &receiver.shared,
            super::ContentionRecording::Pending,
            std::panic::Location::caller(),
        ));
        assert_eq!(crate::sync::effects::take().locks, 0);
    }

    #[test]
    fn unavailable_capacity_during_waiter_registration_stays_pending() {
        let (sender, _receiver) = bounded::<()>(1);
        sender.try_send(()).unwrap();
        let mut wait = Box::pin(super::SendFuture::new(
            &sender.shared,
            (),
            super::ContentionRecording::Pending,
            std::panic::Location::caller(),
        ));

        assert!(wait.as_mut().poll(&mut Context::from_waker(Waker::noop())).is_pending());
        assert!(wait.registration.is_some());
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

    fn queue_state(senders: usize, receivers: usize, closed: bool) -> QueueState<()> {
        QueueState {
            values: VecDeque::new(),
            senders,
            receivers,
            closed,
            high_watermark: 0,
            receive_waiters: SlotList::new(),
            send_waiters: SlotList::new(),
            reserved: 0,
            published: 0,
            sent_since_idle_check: false,
        }
    }

    #[test]
    fn queue_closure_accounts_for_explicit_close_and_endpoint_lifetimes() {
        let explicitly_closed = queue_state(1, 1, true);
        let no_senders = queue_state(0, 1, false);
        let no_receivers = queue_state(1, 0, false);
        let mut open = queue_state(1, 1, false);

        assert!(explicitly_closed.receive_is_closed());
        assert!(no_senders.receive_is_closed());
        assert_eq!(explicitly_closed.status(None), STATUS_RECEIVE_CLOSED | STATUS_SEND_CLOSED);
        assert_eq!(no_senders.status(None), STATUS_RECEIVE_CLOSED);
        assert_eq!(no_receivers.status(None), STATUS_SEND_CLOSED);
        open.values.extend([(), ()]);
        assert_eq!(open.status(None), STATUS_NONEMPTY);
        assert_eq!(open.status(std::num::NonZeroUsize::new(2)), STATUS_NONEMPTY | STATUS_FULL);
    }

    #[test]
    fn lazy_queue_doubles_its_buffer_up_to_its_capacity() {
        let (sender, _receiver) = super::bounded_lazy(5);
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
    fn eager_and_unbounded_queues_keep_their_growth() {
        let (eager, _eager_receiver) = super::bounded::<u8>(5);
        let (unbounded_sender, _unbounded_receiver) = super::unbounded::<u8>();
        assert_eq!(eager.shared.state().values.capacity(), 5);

        for value in 0..5 {
            eager.shared.try_send(value, std::panic::Location::caller()).unwrap();
            unbounded_sender.shared.try_send(value, std::panic::Location::caller()).unwrap();
        }

        assert_eq!(eager.shared.state().values.capacity(), 5);
        // An unbounded queue grows as `VecDeque` decides, and it is not limited.
        assert!(unbounded_sender.shared.state().values.capacity() >= 5);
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

    #[test]
    fn queue_try_send_stores_values_and_rejects_full_capacity() {
        let (sender, _receiver) = bounded(1);

        assert_eq!(sender.shared.try_send(7, std::panic::Location::caller()), Ok(()));
        assert_eq!(sender.shared.state().values.front(), Some(&7));
        assert_eq!(sender.shared.try_send(9, std::panic::Location::caller()), Err((ERROR_FULL, 9)));
    }

    #[test]
    fn queue_readiness_hints_track_capacity_values_and_closure() {
        let (sender, receiver) = bounded(1);
        let shared = Arc::clone(&sender.shared);
        assert!(shared.send_ready_hint());
        assert!(!shared.receive_ready_hint());

        sender.try_send(1).unwrap();
        assert!(!shared.send_ready_hint());
        assert!(shared.receive_ready_hint());
        assert_eq!(receiver.try_recv(), Ok(1));
        assert!(!shared.receive_ready_hint());
        drop(receiver);
        assert!(shared.send_ready_hint());
        drop(sender);
        assert!(shared.receive_ready_hint());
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

        let selected = sender.shared.state().send_waiters.pop_front().unwrap();
        selected.wake();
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

        let selected = receiver.shared.state().receive_waiters.pop_front().unwrap();
        selected.wake();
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
        let mut first = Box::pin(sender.send_async(2));
        let mut second = Box::pin(sender.send_async(3));
        assert!(first.as_mut().poll(&mut first_context).is_pending());
        assert!(second.as_mut().poll(&mut second_context).is_pending());

        assert_eq!(receiver.try_recv(), Ok(1));
        assert_eq!(
            (
                first_counter.0.load(Ordering::Relaxed),
                second_counter.0.load(Ordering::Relaxed),
                sender.shared.send_ready_hint(),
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
        let mut first = Box::pin(sender.send_async(2));
        let mut second = Box::pin(sender.send_async(3));
        assert!(first.as_mut().poll(&mut first_context).is_pending());
        assert!(second.as_mut().poll(&mut second_context).is_pending());
        {
            // Free capacity without selecting a waiter.
            let mut state = sender.shared.state();
            assert_eq!(state.values.pop_front(), Some(1));
            sender.shared.publish(&mut state);
        }

        drop(first);

        assert_eq!(
            (first_counter.0.load(Ordering::Relaxed), second_counter.0.load(Ordering::Relaxed),),
            (0, 0)
        );
    }

    #[test]
    fn oneshot_shared_state_fits_one_small_allocation() {
        assert!(size_of::<super::OneshotShared<u64>>() <= 48);
        // The receiver also keeps the location of its first poll.
        assert_eq!(size_of::<super::OneshotReceiver<u64>>(), 40);
        assert_eq!(size_of::<super::OneshotSender<u64>>(), 16);
    }

    #[test]
    fn waker_identity_matches_will_wake() {
        let counts = Arc::new(WakerCounts::default());
        let first = counting_waker(&counts);
        let second = counting_waker(&Arc::new(WakerCounts::default()));
        assert_eq!(super::WakerIdentity::of(&first), super::WakerIdentity::of(&first.clone()));
        assert_ne!(super::WakerIdentity::of(&first), super::WakerIdentity::of(&second));
        assert_ne!(super::WakerIdentity::of(Waker::noop()), super::WakerIdentity::NONE);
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

    #[test]
    fn queue_waits_that_finish_at_once_clone_no_waker() {
        let counts = Arc::new(WakerCounts::default());
        let waker = counting_waker(&counts);
        let mut context = Context::from_waker(&waker);
        // A partly filled bounded queue accepts a send at once.
        let (sender, receiver) = bounded::<u32>(2);
        sender.try_send(1).unwrap();
        assert!(matches!(
            Box::pin(sender.send_async(2)).as_mut().poll(&mut context),
            Poll::Ready(Ok(()))
        ));
        // A buffered value completes a receive at once.
        assert_eq!(Box::pin(receiver.recv_async()).as_mut().poll(&mut context), Poll::Ready(Ok(1)));
        // A closed, full queue rejects a send at once.
        let (sender, _receiver) = bounded::<u32>(1);
        sender.try_send(1).unwrap();
        assert!(sender.close());
        assert!(matches!(
            Box::pin(sender.send_async(2)).as_mut().poll(&mut context),
            Poll::Ready(Err(_))
        ));
        assert_eq!(counts.clones(), 0);
    }

    #[test]
    fn first_queue_waits_clone_once_before_locking_and_repolls_clone_nothing() {
        let counts = Arc::new(WakerCounts::default());
        let waker = counting_waker(&counts);
        let mut context = Context::from_waker(&waker);
        let (sender, _receiver) = bounded::<u32>(1);
        sender.try_send(1).unwrap();
        let mut sending = Box::pin(sender.send_async(2));
        crate::sync::effects::take();
        assert!(sending.as_mut().poll(&mut context).is_pending());
        assert_eq!((counts.clones(), crate::sync::effects::take().locks), (1, 1));
        for _ in 0..3 {
            assert!(sending.as_mut().poll(&mut context).is_pending());
        }
        assert_eq!(counts.clones(), 1);

        let (_sender, receiver) = super::unbounded::<u32>();
        let mut receiving = Box::pin(receiver.recv_async());
        crate::sync::effects::take();
        assert!(receiving.as_mut().poll(&mut context).is_pending());
        assert_eq!((counts.clones(), crate::sync::effects::take().locks), (2, 1));
        for _ in 0..3 {
            assert!(receiving.as_mut().poll(&mut context).is_pending());
        }
        assert_eq!(counts.clones(), 2);
    }

    #[test]
    fn repolling_with_a_waker_whose_clones_never_match_replaces_it_once_per_poll() {
        let counts = Arc::new(WakerCounts::default());
        let waker = distinct_waker(&counts);
        let mut context = Context::from_waker(&waker);
        let (sender, receiver) = bounded::<u32>(1);
        let mut receiving = Box::pin(receiver.recv_async());
        for _ in 0..3 {
            assert!(receiving.as_mut().poll(&mut context).is_pending());
        }
        // The first poll registers a clone, and each later poll replaces it once.
        assert_eq!(counts.clones(), 3);
        drop(receiving);
        sender.try_send(1).unwrap();
        let mut sending = Box::pin(sender.send_async(2));
        for _ in 0..3 {
            assert!(sending.as_mut().poll(&mut context).is_pending());
        }
        assert_eq!(counts.clones(), 6);
    }

    #[test]
    fn completing_async_queue_operations_wake_the_waiting_counterpart() {
        let mut context = Context::from_waker(Waker::noop());
        // A send wakes a waiting receive.
        let counts = Arc::new(WakerCounts::default());
        let (sender, receiver) = bounded::<u32>(1);
        let mut receiving = Box::pin(receiver.recv_async());
        assert!(
            receiving
                .as_mut()
                .poll(&mut Context::from_waker(&counting_waker(&counts)))
                .is_pending()
        );
        assert!(matches!(
            Box::pin(sender.send_async(1)).as_mut().poll(&mut context),
            Poll::Ready(Ok(()))
        ));
        assert_eq!(counts.wakes(), 1);
        drop(receiving);
        // A receive wakes a send that waits for the freed slot.
        let counts = Arc::new(WakerCounts::default());
        let mut sending = Box::pin(sender.send_async(2));
        assert!(
            sending
                .as_mut()
                .poll(&mut Context::from_waker(&counting_waker(&counts)))
                .is_pending()
        );
        assert_eq!(Box::pin(receiver.recv_async()).as_mut().poll(&mut context), Poll::Ready(Ok(1)));
        assert_eq!(counts.wakes(), 1);
    }

    #[test]
    fn a_cancelled_receive_passes_on_only_a_wake_that_it_received_for_a_remaining_value() {
        let (sender, receiver) = super::unbounded::<u32>();
        let counts: [Arc<WakerCounts>; 3] = Default::default();
        let mut first = Box::pin(receiver.recv_async());
        let mut second = Box::pin(receiver.recv_async());
        let mut third = Box::pin(receiver.recv_async());
        assert!(
            first
                .as_mut()
                .poll(&mut Context::from_waker(&counting_waker(&counts[0])))
                .is_pending()
        );
        assert!(
            second
                .as_mut()
                .poll(&mut Context::from_waker(&counting_waker(&counts[1])))
                .is_pending()
        );
        assert!(
            third
                .as_mut()
                .poll(&mut Context::from_waker(&counting_waker(&counts[2])))
                .is_pending()
        );
        sender.try_send(1).unwrap();
        // The second receive was not woken, so its cancellation wakes nobody.
        drop(second);
        assert_eq!(counts.each_ref().map(|counts| counts.wakes()), [1, 0, 0]);
        // The first receive was woken, but no value remains for the third.
        assert_eq!(receiver.try_recv(), Ok(1));
        drop(first);
        assert_eq!(counts.each_ref().map(|counts| counts.wakes()), [1, 0, 0]);
        drop(third);
    }

    #[test]
    fn a_sink_send_wakes_a_waiting_receive() {
        use futures_sink::Sink as _;

        let counts = Arc::new(WakerCounts::default());
        let mut context = Context::from_waker(Waker::noop());
        let (mut sender, receiver) = bounded::<u32>(1);
        let mut receiving = Box::pin(receiver.recv_async());
        assert!(
            receiving
                .as_mut()
                .poll(&mut Context::from_waker(&counting_waker(&counts)))
                .is_pending()
        );
        assert!(matches!(Pin::new(&mut sender).poll_ready(&mut context), Poll::Ready(Ok(()))));
        Pin::new(&mut sender).start_send(7).unwrap();
        assert_eq!(counts.wakes(), 1);
        assert_eq!(receiving.as_mut().poll(&mut context), Poll::Ready(Ok(7)));
    }

    #[test]
    fn a_sink_reservation_on_a_queue_with_room_clones_no_waker() {
        use futures_sink::Sink as _;

        let counts = Arc::new(WakerCounts::default());
        let waker = counting_waker(&counts);
        let (mut sender, _receiver) = bounded::<u32>(1);
        assert!(matches!(
            Pin::new(&mut sender).poll_ready(&mut Context::from_waker(&waker)),
            Poll::Ready(Ok(()))
        ));
        assert_eq!(counts.clones(), 0);
    }

    #[test]
    fn a_receive_wait_that_finds_a_value_clones_no_waker() {
        let counts = Arc::new(WakerCounts::default());
        let waker = counting_waker(&counts);
        let (sender, receiver) = bounded::<u32>(1);
        // A value can arrive after the first receive attempt found the queue empty.
        sender.try_send(7).unwrap();
        let mut registration = None;
        let result = receiver
            .shared
            .poll_receive_wait(&mut registration, &waker, std::panic::Location::caller(), &mut None);
        assert_eq!((result, counts.clones()), (Poll::Ready(Ok(7)), 0));
        assert!(registration.is_none());
    }

    #[test]
    #[cfg(any(test, feature = "seismograph"))]
    fn a_receive_poll_that_finds_a_value_records_no_contention() {
        use seismograph::recorder::event::EventKind as RecordedKind;

        crate::telemetry_test_util::enable_recording();
        let contention = || crate::telemetry_test_util::recorded_test_events(RecordedKind::ChannelReceiveContention);
        let (sender, mut receiver) = bounded::<u32>(1);
        sender.try_send(7).unwrap();
        let before = contention();
        let mut context = Context::from_waker(Waker::noop());
        assert_eq!(receiver.poll_recv(&mut context), Poll::Ready(Ok(7)));
        assert_eq!(contention(), before);
    }

    #[test]
    fn dropping_an_idle_sender_clone_takes_one_lock() {
        let (sender, _receiver) = super::unbounded::<u32>();
        let clone = sender.clone();
        crate::sync::effects::take();
        drop(clone);
        assert_eq!(crate::sync::effects::take().locks, 1);
        assert!(!sender.is_closed());
    }

    #[test]
    #[cfg(any(test, feature = "seismograph"))]
    fn async_queue_operations_record_contention_once_when_they_first_wait() {
        use futures_core::Stream as _;
        use futures_sink::Sink as _;
        use seismograph::recorder::event::EventKind as RecordedKind;

        crate::telemetry_test_util::enable_recording();
        let events = crate::telemetry_test_util::recorded_test_events;
        let mut context = Context::from_waker(Waker::noop());
        let (mut sender, mut receiver) = bounded::<u32>(1);
        let send_contention = events(RecordedKind::ChannelSendContention);
        let receive_contention = events(RecordedKind::ChannelReceiveContention);
        // Waits that finish at once record no contention.
        assert!(Box::pin(sender.send_async(1)).as_mut().poll(&mut context).is_ready());
        assert!(Box::pin(receiver.recv_async()).as_mut().poll(&mut context).is_ready());
        assert_eq!(
            (
                events(RecordedKind::ChannelSendContention),
                events(RecordedKind::ChannelReceiveContention)
            ),
            (send_contention, receive_contention)
        );
        // A stream on an empty queue records contention on its first pending poll only.
        assert!(Pin::new(&mut receiver).poll_next(&mut context).is_pending());
        assert_eq!(events(RecordedKind::ChannelReceiveContention), receive_contention + 1);
        assert!(Pin::new(&mut receiver).poll_next(&mut context).is_pending());
        assert_eq!(events(RecordedKind::ChannelReceiveContention), receive_contention + 1);
        // A sink on a full queue does the same.
        sender.try_send(2).unwrap();
        assert!(Pin::new(&mut sender).poll_ready(&mut context).is_pending());
        assert_eq!(events(RecordedKind::ChannelSendContention), send_contention + 1);
        assert!(Pin::new(&mut sender).poll_ready(&mut context).is_pending());
        assert_eq!(events(RecordedKind::ChannelSendContention), send_contention + 1);
        // A sink send without a reservation into a full queue records contention, as `try_send` does.
        let mut unreserved = sender.clone();
        assert!(Pin::new(&mut unreserved).start_send(3).unwrap_err().is_full());
        assert_eq!(events(RecordedKind::ChannelSendContention), send_contention + 2);
        // A rejection after a close records no contention.
        assert!(receiver.close());
        assert!(Pin::new(&mut unreserved).start_send(4).unwrap_err().is_closed());
        assert_eq!(events(RecordedKind::ChannelSendContention), send_contention + 2);
    }

    #[test]
    #[cfg(any(test, feature = "seismograph"))]
    fn oneshot_events_name_their_channel() {
        use seismograph::recorder::event::{EventKind as RecordedKind, ObjectId};

        crate::telemetry_test_util::enable_recording();
        let (sender, receiver) = oneshot::<u32>();
        let channel = ObjectId::from_ptr(Arc::as_ptr(&receiver.shared).cast::<()>());
        sender.send(5).unwrap();
        let send = seismograph::recorder::current_thread_events()
            .unwrap()
            .into_iter()
            .rfind(|event| event.kind == RecordedKind::ChannelSend)
            .unwrap();
        assert_eq!(send.object_id(), Some(channel));
        assert_eq!(receiver.recv(), Ok(5));
    }
}
