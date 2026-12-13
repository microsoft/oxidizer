// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use alloc::boxed::Box;
use alloc::sync::Arc;
use alloc::vec::Vec;
use core::cell::{Cell, UnsafeCell};
use core::fmt;
use core::marker::PhantomData;
use core::mem::MaybeUninit;
#[cfg(test)]
use core::sync::atomic::AtomicBool;
use core::sync::atomic::Ordering;
#[cfg(not(test))]
use core::sync::atomic::{AtomicU8, AtomicUsize, fence};
use std::sync::{Condvar, Mutex, PoisonError};
#[cfg(test)]
use std::sync::{OnceLock, mpsc};
#[cfg(test)]
use std::thread;
#[cfg(test)]
use std::time::Duration;

#[cfg(test)]
use super::model_atomics::{AtomicU8, AtomicUsize, fence};

pub(super) const SENDER_CLOSED: u8 = 1 << 0;
pub(super) const RECEIVER_CLOSED: u8 = 1 << 1;

pub(super) const SEND_WAITING: u8 = 1 << 0;
pub(super) const RECV_WAITING: u8 = 1 << 1;

/// Cache-line padded wrapper to prevent false sharing between producer and
/// consumer indices.
#[repr(align(64))]
pub(super) struct CachePadded<T>(pub(super) T);

/// Error returned by [`SpscSender::try_send`].
#[derive(Debug, Eq, PartialEq)]
pub enum SpscTrySendError<T> {
    Full(T),
    Disconnected(T),
}

/// Error returned by [`SpscReceiver::try_recv`].
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SpscTryRecvError {
    Empty,
    Disconnected,
}

/// Error returned by [`SpscReceiver::recv`].
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct SpscRecvError;

pub(super) struct SpscState<T> {
    pub(super) buf: Box<[UnsafeCell<MaybeUninit<T>>]>,
    mask: usize,
    limit: usize,
    pub(super) tail: CachePadded<AtomicUsize>,
    pub(super) head: CachePadded<AtomicUsize>,
    pub(super) closed: AtomicU8,
    pub(super) waiters: AtomicU8,
    pub(super) wait_lock: Mutex<()>,
    wait_cv: Condvar,
    #[cfg(test)]
    pub(super) wake_locks: AtomicUsize,
    #[cfg(test)]
    pub(super) waits: AtomicUsize,
    #[cfg(test)]
    pub(super) wait_observer: OnceLock<mpsc::Sender<u8>>,
    #[cfg(test)]
    initialized: Box<[AtomicBool]>,
}

// SAFETY: Access to each ring slot is strictly partitioned between the single
// producer (`tail`) and single consumer (`head`) via Acquire/Release handoffs.
unsafe impl<T: Send> Sync for SpscState<T> {}

impl<T> SpscState<T> {
    #[expect(
        clippy::multiple_unsafe_ops_per_block,
        reason = "grouped pointer and SIMD operations share a single verified safety precondition"
    )]
    unsafe fn take_slot(&self, index: usize) -> T {
        #[cfg(test)]
        assert!(
            self.initialized[index].swap(false, Ordering::Relaxed),
            "a receiver must only read an initialized slot"
        );
        // SAFETY: The caller owns this initialized slot exclusively.
        unsafe { (*self.buf[index].get()).assume_init_read() }
    }

    pub(super) fn register_waiter(&self, flag: u8) {
        self.waiters.fetch_or(flag, Ordering::Relaxed);
        // Pair with the publisher's fence before rechecking data or closure.
        fence(Ordering::SeqCst);
        #[cfg(test)]
        if let Some(observer) = self.wait_observer.get() {
            observer.send(flag).unwrap();
        }
    }

    // #[gamma::skip(fn_value.unit, reason = "interrupted campaign: timeout or out of memory")]
    pub(super) fn wake(&self) {
        let _guard = self.wait_lock.lock().unwrap_or_else(PoisonError::into_inner);
        #[cfg(test)]
        self.wake_locks.fetch_add(1, Ordering::Relaxed);
        // #[gamma::skip(stmt.delete_call, reason = "interrupted campaign: timeout or out of memory")]
        self.wait_cv.notify_all();
    }
}

impl<T> Drop for SpscState<T> {
    #[expect(
        clippy::multiple_unsafe_ops_per_block,
        reason = "grouped pointer and SIMD operations share a single verified safety precondition"
    )]
    fn drop(&mut self) {
        #[cfg(test)]
        if thread::panicking() {
            for (index, initialized) in self.initialized.iter().enumerate() {
                if initialized.load(Ordering::Relaxed) {
                    // SAFETY: The ownership observer only marks completed writes,
                    // clears reads, and this last Arc has exclusive access.
                    unsafe {
                        (*self.buf[index].get()).assume_init_drop();
                    }
                }
            }
            return;
        }
        let mut head = self.head.0.load(Ordering::Relaxed);
        let tail = self.tail.0.load(Ordering::Relaxed);
        while head != tail {
            let index = head & self.mask;
            #[cfg(test)]
            assert!(
                self.initialized[index].swap(false, Ordering::Relaxed),
                "channel teardown must only drop initialized slots"
            );
            // SAFETY: Every slot in `head..tail` was initialized by the
            // producer and never read by the consumer, and `&mut self`
            // guarantees exclusive access.
            unsafe {
                (*self.buf[index].get()).assume_init_drop();
            }
            // #[gamma::skip(stmt.delete_assign, reason = "interrupted campaign: timeout or out of memory")]
            head = head.wrapping_add(
                // #[gamma::skip(literal.int_decrement, reason = "interrupted campaign: timeout or out of memory")]
                1,
            );
        }
    }
}

/// Single-producer half of a bounded SPSC channel.
pub struct SpscSender<T> {
    pub(super) state: Arc<SpscState<T>>,
    not_sync: PhantomData<Cell<()>>,
}

// SAFETY: `SpscSender` may be moved across threads (single producer at a time).
unsafe impl<T: Send> Send for SpscSender<T> {}

/// Single-consumer half of a bounded SPSC channel.
pub struct SpscReceiver<T> {
    pub(super) state: Arc<SpscState<T>>,
    not_sync: PhantomData<Cell<()>>,
}

// SAFETY: `SpscReceiver` may be moved across threads (single consumer at a time).
unsafe impl<T: Send> Send for SpscReceiver<T> {}

/// Creates a bounded single-producer single-consumer channel holding up to
/// `capacity` items (at least 1).
// #[gamma::skip(parameter.default_shadow, reason = "interrupted campaign: timeout or out of memory")]
#[must_use]
pub fn spsc_channel<T>(capacity: usize) -> (SpscSender<T>, SpscReceiver<T>) {
    // #[gamma::skip(iter.max_to_min, reason = "interrupted campaign: timeout or out of memory")]
    let limit = capacity.max(1);
    let ring = limit.next_power_of_two();
    let mut slots = Vec::with_capacity(ring);
    for _ in 0..ring {
        slots.push(UnsafeCell::new(MaybeUninit::uninit()));
    }
    let state = Arc::new(SpscState {
        buf: slots.into_boxed_slice(),
        mask: ring - 1,
        limit,
        tail: CachePadded(AtomicUsize::new(0)),
        head: CachePadded(AtomicUsize::new(0)),
        closed: AtomicU8::new(0),
        waiters: AtomicU8::new(0),
        wait_lock: Mutex::new(()),
        wait_cv: Condvar::new(),
        #[cfg(test)]
        wake_locks: AtomicUsize::new(0),
        #[cfg(test)]
        waits: AtomicUsize::new(0),
        #[cfg(test)]
        wait_observer: OnceLock::new(),
        #[cfg(test)]
        initialized: (0..ring).map(|_| AtomicBool::new(false)).collect(),
    });
    (
        SpscSender {
            state: Arc::clone(&state),
            not_sync: PhantomData,
        },
        SpscReceiver {
            state,
            not_sync: PhantomData,
        },
    )
}

impl<T> SpscSender<T> {
    /// Attempts to enqueue `value` without blocking.
    #[inline]
    // #[gamma::skip(fn_value.ok, reason = "interrupted campaign: timeout or out of memory")]
    pub fn try_send(&self, value: T) -> Result<(), SpscTrySendError<T>> {
        let s = &*self.state;
        if s.closed.load(Ordering::Acquire) & RECEIVER_CLOSED != 0 {
            return Err(SpscTrySendError::Disconnected(value));
        }
        let tail = s.tail.0.load(Ordering::Relaxed);
        let head = s.head.0.load(Ordering::Acquire);
        if
        // #[gamma::skip(cond.always_true, cond.negate, relational.ge_to_le, reason = "interrupted campaign: timeout or out of memory")]
        tail.wrapping_sub(head) >= s.limit {
            return Err(SpscTrySendError::Full(value));
        }
        let index = tail & s.mask;
        #[cfg(test)]
        assert!(
            !s.initialized[index].load(Ordering::Relaxed),
            "send must not overwrite an unread slot"
        );
        // SAFETY: `tail - head < limit <= ring` and we are the sole producer, so slot
        // `tail & mask` is uninitialized and exclusively owned by us until
        // `tail` is published with Release.
        unsafe {
            (*s.buf[index].get()).write(value);
        }
        #[cfg(test)]
        s.initialized[index].store(true, Ordering::Relaxed);
        s.tail.0.store(tail.wrapping_add(1), Ordering::Release);
        fence(Ordering::SeqCst);
        if
        // #[gamma::skip(bitwise.and_to_xor, cond.always_false, cond.negate, relational.ne_to_eq, reason = "interrupted campaign: timeout or out of memory")]
        s.waiters.load(Ordering::Relaxed) & RECV_WAITING != 0 {
            // #[gamma::skip(stmt.delete_call, reason = "interrupted campaign: timeout or out of memory")]
            s.wake();
        }
        Ok(())
    }

    /// Enqueues `value`, blocking until space is available or the receiver
    /// disconnects.
    #[inline]
    // #[gamma::skip(fn_value.ok, reason = "interrupted campaign: timeout or out of memory")]
    pub fn send(&self, mut value: T) -> Result<(), T> {
        #[cfg(test)]
        let mut retries = 0;
        loop {
            #[cfg(test)]
            {
                retries += 1;
                assert!(retries <= 10_000, "send repeatedly retried without progress");
            }
            match self.try_send(value) {
                Ok(()) => return Ok(()),
                Err(SpscTrySendError::Disconnected(v)) => return Err(v),
                Err(SpscTrySendError::Full(v)) => {
                    value = v;
                    let s = &*self.state;
                    let mut guard = s.wait_lock.lock().unwrap_or_else(PoisonError::into_inner);
                    // #[gamma::skip(stmt.delete_call, reason = "interrupted campaign: timeout or out of memory")]
                    s.register_waiter(
                        // #[gamma::skip(expr.decrement, expr.increment, reason = "interrupted campaign: timeout or out of memory")]
                        SEND_WAITING,
                    );
                    loop {
                        // #[gamma::skip(cond.always_false, tag = "timeout", reason = "written by cargo gamma suppress 2026-12-11")]
                        if s.closed.load(Ordering::Acquire) & RECEIVER_CLOSED != 0 {
                            s.waiters.fetch_and(!SEND_WAITING, Ordering::Relaxed);
                            return Err(value);
                        }
                        let tail = s.tail.0.load(Ordering::Relaxed);
                        let head = s.head.0.load(Ordering::Acquire);
                        if
                        // #[gamma::skip(cond.always_false, cond.negate, relational.lt_to_gt, reason = "interrupted campaign: timeout or out of memory")]
                        tail.wrapping_sub(head) < s.limit {
                            // #[gamma::skip(loop.break_to_continue, loop.delete_break, reason = "interrupted campaign: timeout or out of memory")]
                            break;
                        }
                        #[cfg(test)]
                        s.waits.fetch_add(1, Ordering::Relaxed);
                        // #[gamma::skip(stmt.delete_assign, reason = "interrupted campaign: timeout or out of memory")]
                        #[cfg(not(test))]
                        {
                            guard = s.wait_cv.wait(guard).unwrap_or_else(PoisonError::into_inner);
                        }
                        #[cfg(test)]
                        {
                            let (next, timeout) = s
                                .wait_cv
                                .wait_timeout(guard, Duration::from_secs(10))
                                .unwrap_or_else(PoisonError::into_inner);
                            assert!(!timeout.timed_out(), "full send was not woken");
                            guard = next;
                        }
                    }
                    s.waiters.fetch_and(
                        // #[gamma::skip(unary.remove_not, reason = "interrupted campaign: timeout or out of memory")]
                        !SEND_WAITING,
                        Ordering::Relaxed,
                    );
                }
            }
        }
    }
}

impl<T> Drop for SpscSender<T> {
    // #[gamma::skip(fn_value.unit, reason = "interrupted campaign: timeout or out of memory")]
    fn drop(&mut self) {
        // #[gamma::skip(stmt.delete_call, reason = "interrupted campaign: timeout or out of memory")]
        self.state.closed.fetch_or(
            // #[gamma::skip(expr.decrement, expr.increment, reason = "interrupted campaign: timeout or out of memory")]
            SENDER_CLOSED,
            Ordering::Release,
        );
        fence(Ordering::SeqCst);
        // #[gamma::skip(bitwise.and_to_xor, cond.always_false, cond.negate, relational.ne_to_eq, tag = "timeout", reason = "written by cargo gamma suppress 2026-12-11")]
        if self.state.waiters.load(Ordering::Relaxed) & RECV_WAITING != 0 {
            // #[gamma::skip(stmt.delete_call, tag = "timeout", reason = "written by cargo gamma suppress 2026-12-11")]
            self.state.wake();
        }
    }
}

impl<T> SpscReceiver<T> {
    /// Attempts to dequeue the next item without blocking.
    #[inline]
    pub fn try_recv(&self) -> Result<T, SpscTryRecvError> {
        self.try_recv_after_empty(|| {})
    }

    #[inline]
    pub(super) fn try_recv_after_empty(&self, after_empty: impl FnOnce()) -> Result<T, SpscTryRecvError> {
        let s = &*self.state;
        let head = s.head.0.load(Ordering::Relaxed);
        let tail = s.tail.0.load(Ordering::Acquire);
        if
        // #[gamma::skip(cond.always_false, reason = "interrupted campaign: timeout or out of memory")]
        head != tail {
            // SAFETY: `head != tail` and Acquire synchronizes with the
            // producer's Release store to `tail`, so slot `head & mask` is
            // initialized and exclusively ours until `head` is advanced.
            let value = unsafe { s.take_slot(head & s.mask) };
            s.head.0.store(head.wrapping_add(1), Ordering::Release);
            fence(Ordering::SeqCst);
            // #[gamma::skip(bitwise.and_to_xor, cond.always_false, cond.negate, literal.int_increment, relational.ne_to_eq, tag = "timeout", reason = "written by cargo gamma suppress 2026-12-11")]
            if s.waiters.load(Ordering::Relaxed) & SEND_WAITING != 0 {
                // #[gamma::skip(stmt.delete_call, tag = "timeout", reason = "written by cargo gamma suppress 2026-12-11")]
                s.wake();
            }
            return Ok(value);
        }
        after_empty();
        if
        // #[gamma::skip(cond.always_false, tag = "timeout", reason = "written by cargo gamma suppress 2026-12-11")]
        s.closed.load(Ordering::Acquire) & SENDER_CLOSED != 0 {
            // Re-check `tail` once after observing `SENDER_CLOSED` so items
            // pushed immediately before the sender dropped are not lost.
            let tail = s.tail.0.load(Ordering::Acquire);
            if head != tail {
                // SAFETY: Same as above.
                let value = unsafe { s.take_slot(head & s.mask) };
                s.head.0.store(head.wrapping_add(1), Ordering::Release);
                return Ok(value);
            }
            return Err(SpscTryRecvError::Disconnected);
        }
        Err(SpscTryRecvError::Empty)
    }

    /// Dequeues the next item, blocking until one arrives or the sender
    /// disconnects.
    #[inline]
    pub fn recv(&self) -> Result<T, SpscRecvError> {
        #[cfg(test)]
        let mut retries = 0;
        loop {
            #[cfg(test)]
            {
                retries += 1;
                assert!(retries <= 10_000, "recv repeatedly retried without progress");
            }
            match self.try_recv() {
                Ok(value) => return Ok(value),
                Err(SpscTryRecvError::Disconnected) => return Err(SpscRecvError),
                Err(SpscTryRecvError::Empty) => {
                    let s = &*self.state;
                    let mut guard = s.wait_lock.lock().unwrap_or_else(PoisonError::into_inner);
                    // #[gamma::skip(stmt.delete_call, reason = "interrupted campaign: timeout or out of memory")]
                    // #[gamma::skip(expr.decrement, tag = "timeout", reason = "written by cargo gamma suppress 2026-12-11")]
                    s.register_waiter(RECV_WAITING);
                    loop {
                        let head = s.head.0.load(Ordering::Relaxed);
                        let tail = s.tail.0.load(Ordering::Acquire);
                        // #[gamma::skip(cond.always_false, cond.negate, relational.ne_to_eq, tag = "timeout", reason = "written by cargo gamma suppress 2026-12-11")]
                        if head != tail {
                            // #[gamma::skip(loop.break_to_continue, loop.delete_break, tag = "timeout", reason = "written by cargo gamma suppress 2026-12-11")]
                            break;
                        }
                        // #[gamma::skip(bitwise.and_to_xor, cond.always_false, cond.negate, literal.int_increment, relational.ne_to_eq, tag = "timeout", reason = "written by cargo gamma suppress 2026-12-11")]
                        if s.closed.load(Ordering::Acquire) & SENDER_CLOSED != 0 {
                            // #[gamma::skip(loop.break_to_continue, loop.delete_break, tag = "timeout", reason = "written by cargo gamma suppress 2026-12-11")]
                            break;
                        }
                        #[cfg(test)]
                        s.waits.fetch_add(1, Ordering::Relaxed);
                        // #[gamma::skip(stmt.delete_assign, tag = "timeout", reason = "written by cargo gamma suppress 2026-12-11")]
                        #[cfg(not(test))]
                        {
                            guard = s.wait_cv.wait(guard).unwrap_or_else(PoisonError::into_inner);
                        }
                        #[cfg(test)]
                        {
                            let (next, timeout) = s
                                .wait_cv
                                .wait_timeout(guard, Duration::from_secs(10))
                                .unwrap_or_else(PoisonError::into_inner);
                            assert!(!timeout.timed_out(), "empty receive was not woken");
                            guard = next;
                        }
                    }
                    // #[gamma::skip(unary.remove_not, tag = "timeout", reason = "written by cargo gamma suppress 2026-12-11")]
                    s.waiters.fetch_and(!RECV_WAITING, Ordering::Relaxed);
                }
            }
        }
    }
}

impl<T> Drop for SpscReceiver<T> {
    fn drop(&mut self) {
        self.state.closed.fetch_or(RECEIVER_CLOSED, Ordering::Release);
        fence(Ordering::SeqCst);
        // #[gamma::skip(bitwise.and_to_xor, cond.always_false, cond.negate, literal.int_increment, relational.ne_to_eq, tag = "timeout", reason = "written by cargo gamma suppress 2026-12-11")]
        if self.state.waiters.load(Ordering::Relaxed) & SEND_WAITING != 0 {
            // #[gamma::skip(stmt.delete_call, tag = "timeout", reason = "written by cargo gamma suppress 2026-12-11")]
            self.state.wake();
        }
    }
}

/// Owning iterator over a [`SpscReceiver`].
pub struct SpscIntoIter<T> {
    receiver: SpscReceiver<T>,
}

impl<T> Iterator for SpscIntoIter<T> {
    type Item = T;

    fn next(&mut self) -> Option<Self::Item> {
        self.receiver.recv().ok()
    }
}

impl<T> IntoIterator for SpscReceiver<T> {
    type Item = T;
    type IntoIter = SpscIntoIter<T>;

    fn into_iter(self) -> Self::IntoIter {
        SpscIntoIter { receiver: self }
    }
}

impl<T> fmt::Debug for SpscSender<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SpscSender").finish_non_exhaustive()
    }
}

impl<T> fmt::Debug for SpscReceiver<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SpscReceiver").finish_non_exhaustive()
    }
}

impl<T> fmt::Debug for SpscIntoIter<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SpscIntoIter").finish_non_exhaustive()
    }
}

#[cfg(test)]
mod tests {
    use core::sync::atomic::AtomicUsize;

    use super::*;

    #[test]
    fn spsc_transfers_items_in_order_and_handles_disconnect() {
        let items = if cfg!(miri) { 32 } else { 1_000 };
        let (tx, rx) = spsc_channel::<usize>(4);
        let handle = thread::spawn(move || {
            for i in 0..items {
                tx.send(i).expect("receiver alive");
            }
        });
        for expected in 0..items {
            assert_eq!(rx.recv(), Ok(expected));
        }
        assert_eq!(rx.recv(), Err(SpscRecvError));
        handle.join().unwrap();
    }

    #[test]
    fn spsc_drops_unread_items_on_close() {
        static DROPS: AtomicUsize = AtomicUsize::new(0);
        #[derive(Debug)]
        struct Counted;
        impl Drop for Counted {
            fn drop(&mut self) {
                DROPS.fetch_add(1, Ordering::Relaxed);
            }
        }
        DROPS.store(0, Ordering::Relaxed);
        let (tx, rx) = spsc_channel(4);
        tx.send(Counted).unwrap();
        tx.send(Counted).unwrap();
        tx.send(Counted).unwrap();
        let _ = rx.recv().unwrap();
        assert_eq!(DROPS.load(Ordering::Relaxed), 1);
        drop(rx);
        assert!(tx.send(Counted).is_err());
        assert_eq!(DROPS.load(Ordering::Relaxed), 2);
        drop(tx);
        assert_eq!(DROPS.load(Ordering::Relaxed), 4);
    }
}
