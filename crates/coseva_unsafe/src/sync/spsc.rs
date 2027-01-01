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
use std::sync::{Condvar, Mutex, MutexGuard, PoisonError};
#[cfg(test)]
use std::sync::{OnceLock, mpsc};
#[cfg(test)]
use std::thread;

#[cfg(test)]
use super::model_atomics::{AtomicU8, AtomicUsize, fence};
use super::short_type_name;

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

pub(super) enum SendWaitState {
    Closed,
    Ready,
    Full,
}

pub(super) struct SpscState<T> {
    pub(super) buf: Box<[UnsafeCell<MaybeUninit<T>>]>,
    mask: usize,
    limit: usize,
    pub(super) tail: CachePadded<AtomicUsize>,
    pub(super) head: CachePadded<AtomicUsize>,
    pub(super) closed: AtomicU8,
    pub(super) waiters: AtomicU8,
    // Guards only waiter registration and condition-variable notification.
    // Slot ownership and initialization remain governed solely by the `head`
    // and `tail` atomics, so recovering from mutex poisoning is safe: a stale
    // waiter bit can at worst trigger an unnecessary wake, and retaining
    // recovery ensures endpoint-drop notifications still run.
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
    fn lock_wait(&self) -> MutexGuard<'_, ()> {
        // Poison recovery is safe because `wait_lock` guards only the wait/wake
        // handshake (see field comment on `wait_lock`).
        self.wait_lock.lock().unwrap_or_else(PoisonError::into_inner)
    }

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

    /// Registers a waiting endpoint before rechecking queue progress or closure.
    ///
    /// Wait/wake protocol preventing missed notifications:
    /// 1. Waiter (holding `wait_lock`): sets its bit in `waiters` (`Relaxed`),
    ///    executes a `SeqCst` fence, and rechecks progress/closure before
    ///    calling `wait_cv.wait`.
    /// 2. Publisher (`try_send`, `try_recv_after_empty`, `SpscSender::drop`,
    ///    `SpscReceiver::drop`): publishes progress or closure (`Release`),
    ///    executes a `SeqCst` fence, then reads `waiters` (`Relaxed`) and calls
    ///    `wake` if the peer bit is set.
    ///
    /// The paired `SeqCst` fences establish a total order so both sides cannot
    /// miss each other's store: either the waiter observes the updated
    /// predicate or the publisher observes the waiter bit and calls `wake`.
    /// `waiters` needs only `Relaxed` ordering because it carries no payload
    /// ownership (`head`/`tail` Acquire/Release govern slot ownership).
    /// Acquiring `wait_lock` inside `wake` closes the window between the
    /// waiter's final predicate recheck and `wait_cv.wait` releasing the lock.
    pub(super) fn register_waiter(&self, flag: u8) {
        self.waiters.fetch_or(flag, Ordering::Relaxed);
        fence(Ordering::SeqCst);
        #[cfg(test)]
        if let Some(observer) = self.wait_observer.get() {
            observer.send(flag).unwrap();
        }
    }

    #[inline]
    pub(super) fn send_wait_state(&self) -> SendWaitState {
        // #[gamma::skip(cond.always_false, tag = "timeout", reason = "written by cargo gamma suppress 2026-12-11")]
        if self.closed.load(Ordering::Acquire) & RECEIVER_CLOSED != 0 {
            return SendWaitState::Closed;
        }
        let tail = self.tail.0.load(Ordering::Relaxed);
        let head = self.head.0.load(Ordering::Acquire);
        if
        // #[gamma::skip(cond.always_false, cond.negate, relational.lt_to_gt, reason = "interrupted campaign: timeout or out of memory")]
        tail.wrapping_sub(head) < self.limit {
            SendWaitState::Ready
        } else {
            SendWaitState::Full
        }
    }

    #[inline]
    pub(super) fn recv_wait_ready(&self) -> bool {
        let head = self.head.0.load(Ordering::Relaxed);
        let tail = self.tail.0.load(Ordering::Acquire);
        // #[gamma::skip(cond.always_false, cond.negate, relational.ne_to_eq, tag = "timeout", reason = "written by cargo gamma suppress 2026-12-11")]
        if head != tail {
            return true;
        }
        // #[gamma::skip(bitwise.and_to_xor, cond.always_false, cond.negate, literal.int_increment, relational.ne_to_eq, tag = "timeout", reason = "written by cargo gamma suppress 2026-12-11")]
        self.closed.load(Ordering::Acquire) & SENDER_CLOSED != 0
    }

    // #[gamma::skip(fn_value.unit, reason = "interrupted campaign: timeout or out of memory")]
    pub(super) fn wake(&self) {
        // Acquiring `wait_lock` closes the gap between the waiter's final
        // predicate check and `wait_cv.wait`; see `register_waiter`.
        let _guard = self.lock_wait();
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
        #[cfg(test)]
        assert!(
            self.initialized.iter().all(|slot| !slot.load(Ordering::Relaxed)),
            "channel teardown must drop every initialized slot"
        );
    }
}

#[cold]
#[inline(never)]
#[track_caller]
#[expect(clippy::panic, reason = "caller violated spsc_channel capacity precondition")]
fn panic_invalid_spsc_capacity(capacity: usize) -> ! {
    panic!(
        "spsc_channel capacity {capacity} exceeds maximum representable ring size {}",
        1_usize << (usize::BITS - 1)
    );
}

/// Single-producer half of a bounded SPSC channel.
pub struct SpscSender<T> {
    pub(super) state: Arc<SpscState<T>>,
    not_sync: PhantomData<Cell<()>>,
}

/// Single-consumer half of a bounded SPSC channel.
pub struct SpscReceiver<T> {
    pub(super) state: Arc<SpscState<T>>,
    not_sync: PhantomData<Cell<()>>,
}

/// Creates a bounded single-producer single-consumer channel holding up to
/// `capacity` items (at least 1).
///
/// # Panics
///
/// Panics if `capacity` exceeds the largest power of two representable in
/// `usize` (`1 << (usize::BITS - 1)`).
// #[gamma::skip(parameter.default_shadow, reason = "interrupted campaign: timeout or out of memory")]
#[must_use]
pub fn spsc_channel<T>(capacity: usize) -> (SpscSender<T>, SpscReceiver<T>) {
    // #[gamma::skip(iter.max_to_min, reason = "interrupted campaign: timeout or out of memory")]
    let limit = capacity.max(1);
    let Some(ring) = limit.checked_next_power_of_two() else {
        panic_invalid_spsc_capacity(capacity);
    };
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
    /// Attempts to enqueue `value` without waiting for queue space.
    ///
    /// Does not block when the ring is full, but after a successful enqueue it
    /// may wait to acquire the internal wake-up mutex if the receiver is
    /// registered as waiting.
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
        // Publish-fence-inspect half of the wait protocol (see `SpscState::register_waiter`).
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
                    let mut guard = s.lock_wait();
                    // #[gamma::skip(stmt.delete_call, reason = "interrupted campaign: timeout or out of memory")]
                    s.register_waiter(
                        // #[gamma::skip(expr.decrement, expr.increment, reason = "interrupted campaign: timeout or out of memory")]
                        SEND_WAITING,
                    );
                    loop {
                        match s.send_wait_state() {
                            SendWaitState::Closed => {
                                s.waiters.fetch_and(!SEND_WAITING, Ordering::Relaxed);
                                return Err(value);
                            }
                            SendWaitState::Ready => break,
                            SendWaitState::Full => {}
                        }
                        #[cfg(test)]
                        s.waits.fetch_add(1, Ordering::Relaxed);
                        // Poison recovery matches `lock_wait`; see `wait_lock` invariant.
                        // #[gamma::skip(stmt.delete_assign, reason = "interrupted campaign: timeout or out of memory")]
                        guard = s.wait_cv.wait(guard).unwrap_or_else(PoisonError::into_inner);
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
        // Publish-fence-inspect half of the wait protocol (see `SpscState::register_waiter`).
        fence(Ordering::SeqCst);
        // #[gamma::skip(bitwise.and_to_xor, cond.always_false, cond.negate, relational.ne_to_eq, tag = "timeout", reason = "written by cargo gamma suppress 2026-12-11")]
        if self.state.waiters.load(Ordering::Relaxed) & RECV_WAITING != 0 {
            // #[gamma::skip(stmt.delete_call, tag = "timeout", reason = "written by cargo gamma suppress 2026-12-11")]
            self.state.wake();
        }
    }
}

impl<T> SpscReceiver<T> {
    /// Attempts to dequeue the next item without waiting for data.
    ///
    /// Does not block when the ring is empty, but after a successful dequeue it
    /// may wait to acquire the internal wake-up mutex if the sender is
    /// registered as waiting.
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
            // Publish-fence-inspect half of the wait protocol (see `SpscState::register_waiter`).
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
                    let mut guard = s.lock_wait();
                    // #[gamma::skip(stmt.delete_call, reason = "interrupted campaign: timeout or out of memory")]
                    // #[gamma::skip(expr.decrement, tag = "timeout", reason = "written by cargo gamma suppress 2026-12-11")]
                    s.register_waiter(RECV_WAITING);
                    loop {
                        if s.recv_wait_ready() {
                            // #[gamma::skip(loop.break_to_continue, loop.delete_break, tag = "timeout", reason = "written by cargo gamma suppress 2026-12-11")]
                            break;
                        }
                        #[cfg(test)]
                        s.waits.fetch_add(1, Ordering::Relaxed);
                        // Poison recovery matches `lock_wait`; see `wait_lock` invariant.
                        // #[gamma::skip(stmt.delete_assign, tag = "timeout", reason = "written by cargo gamma suppress 2026-12-11")]
                        guard = s.wait_cv.wait(guard).unwrap_or_else(PoisonError::into_inner);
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
        // Publish-fence-inspect half of the wait protocol (see `SpscState::register_waiter`).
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
        f.debug_struct(short_type_name::<Self>()).finish_non_exhaustive()
    }
}

impl<T> fmt::Debug for SpscReceiver<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct(short_type_name::<Self>()).finish_non_exhaustive()
    }
}

impl<T> fmt::Debug for SpscIntoIter<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct(short_type_name::<Self>()).finish_non_exhaustive()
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
        #[derive(Debug)]
        struct Counted(Arc<AtomicUsize>);
        impl Drop for Counted {
            fn drop(&mut self) {
                self.0.fetch_add(1, Ordering::Relaxed);
            }
        }
        let drops = Arc::new(AtomicUsize::new(0));
        let (tx, rx) = spsc_channel(4);
        tx.send(Counted(Arc::clone(&drops))).unwrap();
        tx.send(Counted(Arc::clone(&drops))).unwrap();
        tx.send(Counted(Arc::clone(&drops))).unwrap();
        _ = rx.recv().unwrap();
        assert_eq!(drops.load(Ordering::Relaxed), 1);
        drop(rx);
        assert!(tx.send(Counted(Arc::clone(&drops))).is_err());
        assert_eq!(drops.load(Ordering::Relaxed), 2);
        drop(tx);
        assert_eq!(drops.load(Ordering::Relaxed), 4);
    }
}
