// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Safe concurrency primitives used by `coseva::parallel`.
//!
//! All `unsafe` memory management lives here behind safe, panic-safe APIs so
//! the `coseva` crate can keep `#![forbid(unsafe_code)]`.

use alloc::boxed::Box;
use alloc::sync::Arc;
use alloc::vec::Vec;
use core::cell::{Cell, UnsafeCell};
use core::marker::PhantomData;
use core::mem::{ManuallyDrop, MaybeUninit};
use core::sync::atomic::Ordering;
#[cfg(not(test))]
use core::sync::atomic::{AtomicU8, AtomicUsize, fence};
use core::{fmt, ptr};
use std::sync::{Condvar, Mutex, PoisonError};

#[cfg(test)]
#[path = "sync_model_atomics.rs"]
#[cfg_attr(coverage_nightly, coverage(off))]
mod model_atomics;
#[cfg(test)]
use model_atomics::{AtomicU8, AtomicUsize, fence};

const SENDER_CLOSED: u8 = 1 << 0;
const RECEIVER_CLOSED: u8 = 1 << 1;

const SEND_WAITING: u8 = 1 << 0;
const RECV_WAITING: u8 = 1 << 1;

/// Cache-line padded wrapper to prevent false sharing between producer and
/// consumer indices.
#[repr(align(64))]
struct CachePadded<T>(T);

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

struct SpscState<T> {
    buf: Box<[UnsafeCell<MaybeUninit<T>>]>,
    mask: usize,
    limit: usize,
    tail: CachePadded<AtomicUsize>,
    head: CachePadded<AtomicUsize>,
    closed: AtomicU8,
    waiters: AtomicU8,
    wait_lock: Mutex<()>,
    wait_cv: Condvar,
    #[cfg(test)]
    wake_locks: AtomicUsize,
    #[cfg(test)]
    waits: AtomicUsize,
    #[cfg(test)]
    wait_observer: std::sync::OnceLock<std::sync::mpsc::Sender<u8>>,
    #[cfg(test)]
    initialized: Box<[core::sync::atomic::AtomicBool]>,
}

// SAFETY: Access to each ring slot is strictly partitioned between the single
// producer (`tail`) and single consumer (`head`) via Acquire/Release handoffs.
unsafe impl<T: Send> Sync for SpscState<T> {}

impl<T> SpscState<T> {
    unsafe fn take_slot(&self, index: usize) -> T {
        #[cfg(test)]
        assert!(
            self.initialized[index].swap(false, Ordering::Relaxed),
            "a receiver must only read an initialized slot"
        );
        // SAFETY: The caller owns this initialized slot exclusively.
        unsafe { (*self.buf[index].get()).assume_init_read() }
    }

    fn register_waiter(&self, flag: u8) {
        self.waiters.fetch_or(flag, Ordering::Relaxed);
        // Pair with the publisher's fence before rechecking data or closure.
        fence(Ordering::SeqCst);
        #[cfg(test)]
        if let Some(observer) = self.wait_observer.get() {
            observer.send(flag).unwrap();
        }
    }

    // #[gamma::skip(fn_value.unit, reason = "interrupted campaign: timeout or out of memory")]
    fn wake(&self) {
        let _guard = self.wait_lock.lock().unwrap_or_else(PoisonError::into_inner);
        #[cfg(test)]
        self.wake_locks.fetch_add(1, Ordering::Relaxed);
        // #[gamma::skip(stmt.delete_call, reason = "interrupted campaign: timeout or out of memory")]
        self.wait_cv.notify_all();
    }
}

impl<T> Drop for SpscState<T> {
    fn drop(&mut self) {
        #[cfg(test)]
        if std::thread::panicking() {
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
    state: Arc<SpscState<T>>,
    not_sync: PhantomData<Cell<()>>,
}

// SAFETY: `SpscSender` may be moved across threads (single producer at a time).
unsafe impl<T: Send> Send for SpscSender<T> {}

/// Single-consumer half of a bounded SPSC channel.
pub struct SpscReceiver<T> {
    state: Arc<SpscState<T>>,
    not_sync: PhantomData<Cell<()>>,
}

// SAFETY: `SpscReceiver` may be moved across threads (single consumer at a time).
unsafe impl<T: Send> Send for SpscReceiver<T> {}

/// Creates a bounded single-producer single-consumer channel holding up to
/// `capacity` items (at least 1).
// #[gamma::skip(parameter.default_shadow, reason = "interrupted campaign: timeout or out of memory")]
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
        wait_observer: std::sync::OnceLock::new(),
        #[cfg(test)]
        initialized: (0..ring).map(|_| core::sync::atomic::AtomicBool::new(false)).collect(),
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
                                .wait_timeout(guard, std::time::Duration::from_secs(10))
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
    fn try_recv_after_empty(&self, after_empty: impl FnOnce()) -> Result<T, SpscTryRecvError> {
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
                                .wait_timeout(guard, std::time::Duration::from_secs(10))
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

const CHUNK_EMPTY: u8 = 0;
const CHUNK_WRITING: u8 = 1;
const CHUNK_WRITTEN: u8 = 2;

/// Parallel `Vec<T>` assembler that lets multiple worker threads move disjoint
/// chunks directly into one pre-allocated output buffer without main-thread
/// copying.
///
/// If dropped without calling [`Self::into_vec`] (for example after a worker
/// panic), every chunk that finished writing is cleanly dropped and the buffer
/// is freed without leaking or double-dropping elements.
pub struct DisjointVecBuilder<T> {
    buf: ManuallyDrop<Vec<T>>,
    total_len: usize,
    offsets: Box<[usize]>,
    lens: Box<[usize]>,
    state: Box<[AtomicU8]>,
    #[cfg(test)]
    initialized: Box<[AtomicUsize]>,
}

// SAFETY: `write_chunk` partitions `buf` into non-overlapping `[offset..offset+len]`
// ranges validated at construction and guards each chunk with an atomic
// `CHUNK_EMPTY -> CHUNK_WRITING` transition.
unsafe impl<T: Send> Sync for DisjointVecBuilder<T> {}
// SAFETY: `DisjointVecBuilder<T>` owns `Vec<T>` and moves `T` across threads.
unsafe impl<T: Send> Send for DisjointVecBuilder<T> {}

impl<T> DisjointVecBuilder<T> {
    /// Creates an assembler for contiguous chunks of the given lengths.
    ///
    /// Computes prefix-sum offsets and allocates a single `Vec<T>` with exact
    /// capacity for the sum of `lens`.
    pub fn from_chunk_lens(lens: &[usize]) -> Self {
        let mut offsets = Vec::with_capacity(lens.len());
        let mut state = Vec::with_capacity(lens.len());
        let mut total_len = 0usize;
        for &len in lens {
            offsets.push(total_len);
            total_len = total_len.checked_add(len).expect("disjoint vec total length overflowed usize");
            state.push(AtomicU8::new(CHUNK_EMPTY));
        }
        Self {
            buf: ManuallyDrop::new(Vec::with_capacity(total_len)),
            total_len,
            offsets: offsets.into_boxed_slice(),
            lens: lens.to_vec().into_boxed_slice(),
            state: state.into_boxed_slice(),
            #[cfg(test)]
            initialized: lens.iter().map(|_| AtomicUsize::new(0)).collect(),
        }
    }

    /// Moves every element of `items` into the disjoint slice reserved for
    /// `chunk_index`.
    ///
    /// # Panics
    ///
    /// Panics if `chunk_index` is out of bounds, `items.len()` does not match
    /// the declared chunk length, or `chunk_index` was already written.
    pub fn write_chunk(&self, chunk_index: usize, mut items: Vec<T>) {
        assert_eq!(items.len(), self.lens[chunk_index], "disjoint chunk length mismatch");
        assert!(
            self.state[chunk_index]
                .compare_exchange(CHUNK_EMPTY, CHUNK_WRITING, Ordering::Acquire, Ordering::Relaxed,)
                .is_ok(),
            "disjoint chunk written more than once"
        );
        let len = items.len();
        // #[gamma::skip(cond.always_true, tag = "equivalent", reason = "For an empty chunk, the aligned Vec pointers remain valid for a zero-element copy and set_len(0) preserves ownership and allocation.")]
        if len != 0 {
            let offset = self.offsets[chunk_index];
            // SAFETY: `buf` was allocated with `total_len` capacity,
            // `offset + len <= total_len`, no other thread can access this
            // disjoint range (`compare_exchange` succeeded), and setting
            // `items`'s length to 0 transfers ownership of every `T` without
            // running their destructors when `items` is dropped.
            unsafe {
                let dst = self.buf.as_ptr().cast_mut().add(offset);
                ptr::copy_nonoverlapping(items.as_ptr(), dst, len);
                items.set_len(0);
            }
            #[cfg(test)]
            assert_eq!(items.len(), 0, "copied items must transfer ownership before their Vec drops");
            #[cfg(test)]
            self.initialized[chunk_index].store(len, Ordering::Release);
        }
        self.state[chunk_index].store(CHUNK_WRITTEN, Ordering::Release);
    }

    /// Finalizes and returns the assembled `Vec<T>`.
    ///
    /// # Panics
    ///
    /// Panics if any chunk was not written before calling `into_vec`.
    pub fn into_vec(self) -> Vec<T> {
        #[cfg(test)]
        for (initialized, &len) in self.initialized.iter().zip(&self.lens) {
            assert_eq!(
                initialized.load(Ordering::Acquire),
                len,
                "every returned element must have been initialized"
            );
        }
        for slot in &self.state {
            assert_eq!(
                slot.load(Ordering::Acquire),
                CHUNK_WRITTEN,
                "disjoint chunk was not written before finalizing"
            );
        }
        let mut this = ManuallyDrop::new(self);
        let this = &mut *this;
        // SAFETY: Every disjoint chunk has reached `CHUNK_WRITTEN` with
        // Release/Acquire synchronization. Suppressing Drop before taking
        // fields avoids another owning move that invalidates their
        // transferred pointers. Each metadata box is taken and dropped once.
        unsafe {
            let mut vec = ManuallyDrop::take(&mut this.buf);
            vec.set_len(this.total_len);
            let offsets = ptr::read(&raw const this.offsets);
            let lens = ptr::read(&raw const this.lens);
            let state = ptr::read(&raw const this.state);
            #[cfg(test)]
            let initialized = ptr::read(&raw const this.initialized);
            drop(offsets);
            drop(lens);
            drop(state);
            #[cfg(test)]
            drop(initialized);
            vec
        }
    }
}

impl<T> Drop for DisjointVecBuilder<T> {
    fn drop(&mut self) {
        let base = self.buf.as_mut_ptr();
        #[cfg(test)]
        if std::thread::panicking() {
            for (i, initialized) in self.initialized.iter().enumerate() {
                let len = initialized.load(Ordering::Acquire);
                if len != 0 {
                    // SAFETY: Only completed ownership transfers are counted;
                    // the last owner has exclusive access to each stored range.
                    unsafe {
                        ptr::drop_in_place(ptr::slice_from_raw_parts_mut(base.add(self.offsets[i]), len));
                    }
                }
            }
            // SAFETY: The zero-length Vec owns only the backing allocation.
            unsafe { ManuallyDrop::drop(&mut self.buf) };
            return;
        }
        for i in 0..self.state.len() {
            if self.state[i].load(Ordering::Relaxed) == CHUNK_WRITTEN {
                let len = self.lens[i];
                #[cfg(test)]
                assert_eq!(
                    self.initialized[i].load(Ordering::Acquire),
                    len,
                    "every dropped element must have been initialized"
                );
                // #[gamma::skip(cond.always_true, tag = "equivalent", reason = "Dropping an initialized zero-length slice invokes no element destructors and does not change the backing allocation.")]
                if len != 0 {
                    // SAFETY: Chunk `i` was initialized and we have exclusive
                    // access in `Drop`.
                    unsafe {
                        ptr::drop_in_place(ptr::slice_from_raw_parts_mut(base.add(self.offsets[i]), len));
                    }
                }
            }
        }
        // SAFETY: `self.buf` has len 0 so dropping it frees only its backing
        // allocation without double-dropping any elements.
        unsafe {
            ManuallyDrop::drop(&mut self.buf);
        }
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

impl<T> fmt::Debug for DisjointVecBuilder<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DisjointVecBuilder")
            .field("total_len", &self.total_len)
            .finish_non_exhaustive()
    }
}

#[cfg(test)]
#[path = "sync_tests.rs"]
mod focused_tests;

#[cfg(test)]
mod tests {
    use alloc::string::String;
    use alloc::vec;
    use core::sync::atomic::AtomicUsize;
    use std::thread;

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

    #[test]
    fn disjoint_vec_builder_assembles_parallel_chunks_and_drops_cleanly_on_abort() {
        static PARTIAL_DROPS: AtomicUsize = AtomicUsize::new(0);
        struct Tracked;
        impl Drop for Tracked {
            fn drop(&mut self) {
                PARTIAL_DROPS.fetch_add(1, Ordering::Relaxed);
            }
        }

        let builder = Arc::new(DisjointVecBuilder::<String>::from_chunk_lens(&[3, 0, 2]));
        let b1 = Arc::clone(&builder);
        let b2 = Arc::clone(&builder);
        let t1 = thread::spawn(move || {
            b1.write_chunk(0, vec!["a".into(), "b".into(), "c".into()]);
        });
        let t2 = thread::spawn(move || {
            b2.write_chunk(1, Vec::new());
            b2.write_chunk(2, vec!["d".into(), "e".into()]);
        });
        t1.join().unwrap();
        t2.join().unwrap();
        let out = Arc::try_unwrap(builder).ok().unwrap().into_vec();
        assert_eq!(out, vec!["a", "b", "c", "d", "e"]);

        // Partial write + drop must drop only written chunks without UB.
        PARTIAL_DROPS.store(0, Ordering::Relaxed);
        let partial = DisjointVecBuilder::<Tracked>::from_chunk_lens(&[2, 3]);
        partial.write_chunk(0, vec![Tracked, Tracked]);
        drop(partial);
        assert_eq!(PARTIAL_DROPS.load(Ordering::Relaxed), 2);
    }
}
