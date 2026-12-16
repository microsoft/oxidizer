// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

// Rustdoc joins this text to the summary on `pub mod semaphore`. The empty first
// line starts a new paragraph. Links use full paths because rustdoc resolves
// them from the parent module when the outer summary comes first.

//!
//! A [`Semaphore`] holds a count of permits. A permit is the right to use one
//! unit of a limited resource, for example one open connection. Code takes a
//! permit before it uses the resource. Dropping the permit gives it back. An
//! acquisition is a call or a future that takes a permit. If no permit is free,
//! an acquisition waits until a holder gives a permit back.
//!
//! [`SemaphorePermit`] borrows its semaphore. [`OwnedSemaphorePermit`] holds an
//! [`Arc`] to its semaphore, so a struct can store it and it can move to another
//! thread or task. Call the owned variants as associated functions, for example
//! `Semaphore::acquire_owned(&semaphore)`. [`forget`] drops a permit without
//! giving it back, so the semaphore has one permit fewer.
//! [`Semaphore::add_permits`] adds permits.
//!
//! # Modes
//!
//! The mode parameter selects the waits that a semaphore supports, as for the
//! other types in this module. The default [`Sync`] mode, `Semaphore` or
//! `Semaphore<Sync>`, has blocking calls only. A blocked thread waits with a
//! native operating-system wait.
//!
//! The [`Async`] mode, `Semaphore<Async>`, has the same blocking calls. It
//! also has [`Semaphore::acquire_async`] and [`Semaphore::acquire_owned_async`],
//! which return futures that work with any executor. Blocking calls and
//! futures wait in the same queue.
//!
//! Rust cannot select the mode from the arguments of `Semaphore::new`. Name
//! the type, for example `let limit: Semaphore = Semaphore::new(4);` or
//! `Semaphore::<Async>::new(4)`.
//!
//! # Fairness
//!
//! The waiting acquisitions of a `Semaphore<Async>` form a first-in, first-out
//! (FIFO) queue. An acquisition joins the queue when its first attempt finds no
//! free permit. If a permit comes back while the queue is not empty, the
//! semaphore gives it directly to the first acquisition in the queue. Only that
//! acquisition wakes, and no other code can take the permit first. While the
//! queue is not empty, `try_acquire` returns `None` and new acquisitions join
//! the end of the queue.
//!
//! A `Semaphore<Sync>` keeps no order. A released permit wakes a waiting
//! thread, but another thread can take the permit first. The woken thread
//! then waits again.
//!
//! # Blocking waits
//!
//! [`Semaphore::acquire`] and [`Semaphore::acquire_owned`] block the current
//! thread. Do not block an executor thread that must run for a permit holder to
//! finish. Use a `Semaphore<Async>` and await its futures there instead.
//!
//! # Cancellation
//!
//! Dropping a waiting future of a `Semaphore<Async>` removes it from the queue
//! and drops its waker at once. A release can give a permit to a future after
//! the last poll of the future. If you drop that future, the semaphore gives
//! the permit to the next acquisition in the queue. If the queue is empty, the
//! permit becomes free.
//!
//! # Cost
//!
//! If no acquisition waits, taking or giving back a permit is an atomic update
//! of one word in both modes. It does not lock or allocate. A blocked thread of
//! a `Semaphore<Sync>` waits without an allocation. A waiting acquisition of a
//! `Semaphore<Async>` stores a clone of its waker in the queue. Polling it
//! again with a waker that wakes the same task does not clone the waker again.
//! The queue keeps its largest capacity until the semaphore is dropped.
//!
//! # Telemetry
//!
//! With the `seismograph` feature, a semaphore records these events with its
//! address as the object identity:
//!
//! - `SemaphoreAccess`: an acquisition took a permit.
//! - `SemaphoreContention`: an acquisition found no free permit. A failed
//!   `try_acquire` records it, and a waiting acquisition records it once.
//! - `SemaphoreRelease`: permits went back to the semaphore. Its measurement is
//!   the number of permits: one for a dropped permit, or the number that
//!   [`Semaphore::add_permits`] added.
//!
//! Each event records the location of the code that called the semaphore. The
//! events of an async acquisition name the call that created its future. A
//! release from a dropped permit has no location, because the drop cannot know
//! which code released the permit.
//!
//! [`forget`] records no event, because the permit does not go back. If you
//! drop a future that already received a permit, the semaphore passes that
//! permit on and records no event. The [`Arc`] in owned permits and owned
//! futures records its usual ownership events.
//!
//! [`Arc`]: crate::arc::Arc
//! [`Async`]: crate::sync::Async
//! [`Sync`]: crate::sync::Sync
//! [`forget`]: crate::sync::semaphore::SemaphorePermit::forget
//! [`OwnedSemaphorePermit`]: crate::sync::semaphore::OwnedSemaphorePermit
//! [`Semaphore`]: crate::sync::semaphore::Semaphore
//! [`Semaphore::acquire`]: crate::sync::semaphore::Semaphore::acquire
//! [`Semaphore::acquire_async`]: crate::sync::semaphore::Semaphore::acquire_async
//! [`Semaphore::acquire_owned`]: crate::sync::semaphore::Semaphore::acquire_owned
//! [`Semaphore::acquire_owned_async`]: crate::sync::semaphore::Semaphore::acquire_owned_async
//! [`Semaphore::add_permits`]: crate::sync::semaphore::Semaphore::add_permits
//! [`SemaphorePermit`]: crate::sync::semaphore::SemaphorePermit

use std::ops::Deref;
use std::panic::Location;
use std::pin::Pin;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::task::{Context, Poll, Waker};
use std::{fmt, mem};

use super::mutex::hal;
use super::{Async, Mode, Sync};
use crate::arc::Arc;
use crate::sync::raw_mutex::RawMutex;
use crate::sync::slot_list::{Key, SlotList};
use crate::sync::wait_queue::block_on;
use crate::telemetry::{self, EventKind};

// The state word holds `free permits << 1 | WAITERS`. Only holders of the
// wait lock of the mode set or clear WAITERS.
//
// Async: if WAITERS is set, the free count is zero. A release while
// acquisitions wait hands its permit to the queue head instead of counting it.
// Under the queue lock, the flag is set exactly when the queue is not empty.
// Lock-free operations never change a flagged state, so lock holders see it as
// stable.
//
// Sync: WAITERS is set while a thread waits for a permit, and the free count
// can be nonzero. A release that finds the flag wakes a waiting thread under
// the wait lock.
const WAITERS: usize = 1;
const PERMIT: usize = 1 << 1;
// The flag uses one bit, so the free count can use the other bits.
const MAX_FREE: usize = usize::MAX >> 1;

// The number of grants that one queue lock acquisition commits before their
// tasks wake. The fixed batch keeps releases allocation-free. A larger batch
// holds the lock and more stack for longer. A smaller batch relocks more often
// when `add_permits` serves many waiting acquisitions.
const GRANT_BATCH: usize = 8;

/// A counting semaphore with a compile-time wait strategy.
///
/// The default [`Sync`] mode blocks with native waits. Select [`Async`] to
/// also wait with futures, in a first-in, first-out queue. See the
/// [module documentation](crate::sync::semaphore) for modes, fairness,
/// cancellation, and cost.
///
/// # Examples
///
/// An async semaphore limits tasks:
///
/// ```
/// use performables::arc::Arc;
/// use performables::sync::Async;
/// use performables::sync::semaphore::{OwnedSemaphorePermit, Semaphore};
///
/// // Each open connection holds one of two permits.
/// struct Connection {
///     _permit: OwnedSemaphorePermit<Async>,
/// }
///
/// async fn connect(limit: &Arc<Semaphore<Async>>) -> Connection {
///     // Waits in the queue while two connections are open.
///     let permit = Semaphore::acquire_owned_async(limit).await;
///     Connection { _permit: permit }
/// }
///
/// let limit = Arc::new(Semaphore::<Async>::new(2));
///
/// // A borrowed permit goes back to the semaphore when it is dropped.
/// let permit = limit.try_acquire().expect("two permits are free");
/// assert_eq!(limit.available_permits(), 1);
/// drop(permit);
///
/// // The blocking call returns at once because a permit is free.
/// let connection = Connection {
///     _permit: Semaphore::acquire_owned(&limit),
/// };
/// assert_eq!(limit.available_permits(), 1);
/// drop(connection);
/// assert_eq!(limit.available_permits(), 2);
/// ```
///
/// A blocking semaphore limits threads:
///
/// ```
/// use performables::sync::semaphore::Semaphore;
///
/// static WORKERS: Semaphore = Semaphore::new(2);
///
/// std::thread::scope(|scope| {
///     for _ in 0..4 {
///         scope.spawn(|| {
///             // At most two threads hold a permit at the same time.
///             let _permit = WORKERS.acquire();
///         });
///     }
/// });
/// assert_eq!(WORKERS.available_permits(), 2);
/// ```
pub struct Semaphore<M: Mode = Sync> {
    // Both modes keep the free count here, so taking a free permit is the same
    // lock-free update in both.
    state: AtomicUsize,
    waiters: M::SemaphoreWaiters,
}

/// Internal wait storage of a [`Sync`] semaphore.
#[doc(hidden)]
#[derive(Debug)]
pub struct WaitersSync {
    lock: hal::Mutex,
    changed: hal::Condvar,
    // Threads that wait for a permit. Changed only while `lock` is held.
    sleepers: AtomicUsize,
}

impl WaitersSync {
    pub(super) const fn new() -> Self {
        Self {
            lock: hal::Mutex::new(),
            changed: hal::Condvar::new(),
            sleepers: AtomicUsize::new(0),
        }
    }
}

/// Internal wait queue of an [`Async`] semaphore.
#[doc(hidden)]
#[derive(Debug)]
pub struct WaitersAsync {
    // Wakers of waiting acquisitions in FIFO order. A waiting acquisition keeps
    // the key of its slot. A release pops the head slot to grant it a permit,
    // so a key that is no longer in the list owns a permit. A VecDeque cannot
    // remove a cancelled waiter without a scan, while keyed slots unlink it at once.
    queue: RawMutex<SlotList<Waker>>,
}

impl WaitersAsync {
    pub(super) const fn new() -> Self {
        Self {
            queue: RawMutex::new(SlotList::new()),
        }
    }
}

impl<M: Mode> Semaphore<M> {
    /// The largest number of free permits that a semaphore can hold.
    ///
    /// The semaphore stores its free count and a flag for waiting acquisitions
    /// in one `usize`. The flag uses one bit, so the count can use the other bits.
    pub const MAX_PERMITS: usize = MAX_FREE;

    /// Creates a semaphore with `permits` free permits.
    ///
    /// # Panics
    ///
    /// Panics if `permits` is greater than [`MAX_PERMITS`](Self::MAX_PERMITS).
    #[must_use]
    pub const fn new(permits: usize) -> Self {
        assert!(permits <= MAX_FREE, "semaphore permits exceed Semaphore::MAX_PERMITS");
        Self {
            state: AtomicUsize::new(permits << 1),
            waiters: M::SEMAPHORE_WAITERS_INIT,
        }
    }

    /// Returns the number of free permits.
    ///
    /// The value can change as soon as this method returns. While acquisitions
    /// wait in the queue of a `Semaphore<Async>`, the value is zero.
    #[inline]
    #[must_use]
    pub fn available_permits(&self) -> usize {
        self.state.load(Ordering::Acquire) >> 1
    }

    /// Adds `permits` permits to the semaphore.
    ///
    /// A `Semaphore<Async>` gives the new permits to waiting acquisitions
    /// first, one each, in queue order, and wakes each of them. A
    /// `Semaphore<Sync>` wakes waiting threads, which then take the permits.
    /// The remaining permits become free.
    ///
    /// # Panics
    ///
    /// Panics if the number of free permits would exceed
    /// [`MAX_PERMITS`](Self::MAX_PERMITS). Dropping a permit also panics if
    /// the number of free permits is already at that maximum.
    #[track_caller]
    pub fn add_permits(&self, permits: usize) {
        // Waiters keep the free count at zero, so this bounds every queued grant.
        assert!(
            permits <= MAX_FREE,
            "cannot add {permits} permits, more than Semaphore::MAX_PERMITS ({MAX_FREE})",
        );
        self.give_back(permits, Some(Location::caller()));
    }

    /// Takes a free permit without waiting.
    ///
    /// Returns `None` if no permit is free. While acquisitions wait in the
    /// queue of a `Semaphore<Async>`, no permit is free.
    #[inline]
    #[must_use]
    #[track_caller]
    pub fn try_acquire(&self) -> Option<SemaphorePermit<'_, M>> {
        self.try_take().then(|| SemaphorePermit { semaphore: self })
    }

    /// Blocks the current thread until it gets a permit.
    ///
    /// In a `Semaphore<Async>`, the thread waits in the same queue as async
    /// acquisitions. Do not call this method on an executor thread that must
    /// run for a permit holder to finish. Await
    /// [`acquire_async`](Semaphore::acquire_async) there instead.
    #[inline]
    #[track_caller]
    pub fn acquire(&self) -> SemaphorePermit<'_, M> {
        // #[gamma::skip(cond.negate, unary.remove_not, tag = "timeout", reason = "With the inverted check, a caller that took the free permit also waits for a second one, which never comes. Gamma reports the hang as a timeout.")]
        if !self.try_take() {
            // The failed attempt recorded the contention for the whole wait.
            // #[gamma::skip(stmt.delete_call, tag = "timeout", reason = "Without the wait, a blocked caller returns at once, so tests that wait until the caller queues or sleeps never finish. Gamma reports the hang as a timeout.")]
            M::semaphore_wait(self);
        }
        SemaphorePermit { semaphore: self }
    }

    /// Takes a free permit that holds a clone of `this`, without waiting.
    ///
    /// Returns `None` if no permit is free. While acquisitions wait in the
    /// queue of a `Semaphore<Async>`, no permit is free.
    #[inline]
    #[must_use]
    #[track_caller]
    pub fn try_acquire_owned(this: &Arc<Self>) -> Option<OwnedSemaphorePermit<M>> {
        this.try_take().then(|| OwnedSemaphorePermit::new(Arc::clone(this)))
    }

    /// Blocks the current thread until it gets a permit that holds a clone of `this`.
    ///
    /// In a `Semaphore<Async>`, the thread waits in the same queue as async
    /// acquisitions. Do not call this function on an executor thread that must
    /// run for a permit holder to finish. Await
    /// [`acquire_owned_async`](Semaphore::acquire_owned_async) there instead.
    #[inline]
    #[track_caller]
    pub fn acquire_owned(this: &Arc<Self>) -> OwnedSemaphorePermit<M> {
        if !this.try_take() {
            // The failed attempt recorded the contention for the whole wait.
            M::semaphore_wait(this);
        }
        OwnedSemaphorePermit::new(Arc::clone(this))
    }

    // Takes a free permit. In an async semaphore, a set waiter flag implies a
    // zero count, so a nonzero count also proves that no acquisition waits
    // ahead of this one.
    #[inline]
    fn take_free(&self) -> bool {
        self.state
            .try_update(Ordering::Acquire, Ordering::Relaxed, |state| state.checked_sub(PERMIT))
            .is_ok()
    }

    // Takes a free permit and records whether the attempt succeeded.
    #[inline]
    #[track_caller]
    fn try_take(&self) -> bool {
        let taken = self.take_free();
        self.record(if taken {
            EventKind::SemaphoreAccess
        } else {
            EventKind::SemaphoreContention
        });
        taken
    }

    #[track_caller]
    fn record(&self, kind: EventKind) {
        telemetry::record(kind, std::ptr::from_ref(self).cast::<()>());
    }

    fn record_at(&self, kind: EventKind, location: &'static Location<'static>) {
        telemetry::record_at(kind, std::ptr::from_ref(self).cast::<()>(), location);
    }

    // Returns permits that a caller held or added. The release is recorded
    // before any grant wakes an acquisition, so the acquisition records its
    // access after this release even when its waker polls it at once. A
    // dropped permit has no caller location.
    #[inline]
    fn give_back(&self, permits: usize, location: Option<&'static Location<'static>>) {
        telemetry::record_semaphore_release(std::ptr::from_ref(self).cast::<()>(), permits, location);
        M::semaphore_release(self, permits);
    }
}

impl Semaphore<Sync> {
    // Blocks until this thread takes a permit, and records the access.
    #[cold]
    #[track_caller]
    pub(super) fn wait_native(&self) {
        let waiters = &self.waiters;
        #[cfg(test)]
        crate::sync::effects::record_lock();
        let mut guard = waiters.lock.lock();
        // #[gamma::skip(stmt.delete_call, literal.int_decrement, literal.int_increment, tag = "timeout", reason = "With a wrong count of waiting threads, the tests that wait for a count never see it. Gamma reports the hang as a timeout.")]
        waiters.sleepers.fetch_add(1, Ordering::Relaxed);
        loop {
            // Set the flag before the check. A release that adds a permit after
            // this update sees the flag, so it wakes this thread under the lock.
            // #[gamma::skip(expr.decrement, tag = "timeout", reason = "Without the flag, a release does not wake the waiting thread, so it sleeps forever. Gamma reports the hang as a timeout.")]
            let previous = self.state.fetch_or(WAITERS, Ordering::Acquire);
            // #[gamma::skip(cond.always_false, cond.always_true, cond.negate, relational.lt_to_gt, relational.lt_to_le, tag = "timeout", reason = "A wrong check either waits while a permit is free, with no release left to wake the thread, or loops while it holds the lock, so other threads cannot start to wait. Gamma reports the hang as a timeout.")]
            if previous < PERMIT {
                // #[gamma::skip(stmt.delete_assign, tag = "timeout", reason = "Without the wait, the thread loops while it holds the lock, so other threads cannot start to wait and the tests that wait for them never finish. Gamma reports the hang as a timeout.")]
                guard = waiters.changed.wait(&waiters.lock, guard, None).0;
            // #[gamma::skip(cond.always_false, tag = "timeout", reason = "Without the take, the thread finds the free permit again and again and never leaves the loop. Gamma reports the hang as a timeout.")]
            } else if self.take_free() {
                // #[gamma::skip(loop.break_to_continue, loop.delete_break, tag = "timeout", reason = "Without the break, the thread takes every free permit and then waits forever. Gamma reports the hang as a timeout.")]
                break;
            }
            // Otherwise another thread took the free permit first, so check again.
        }
        if waiters.sleepers.fetch_sub(1, Ordering::Relaxed) == 1 {
            // No thread waits now, so releases need not wake anyone.
            self.state.fetch_and(!WAITERS, Ordering::Relaxed);
        }
        // #[gamma::skip(stmt.delete_call, tag = "timeout", reason = "Without the unlock, the next thread or release that takes the wait lock blocks forever. Gamma reports the hang as a timeout.")]
        waiters.lock.unlock(guard);
        self.record(EventKind::SemaphoreAccess);
    }

    // #[gamma::skip(fn_value.unit, parameter.default_shadow, tag = "timeout", reason = "Without the release, the permits never come back, so a thread that waits for them never wakes. Gamma reports the hang as a timeout.")]
    #[inline]
    pub(super) fn release_native(&self, permits: usize) {
        // #[gamma::skip(call.replace_with_default, call_result.default, expr.decrement, tag = "timeout", reason = "Without the added permits, a thread that waits for them never wakes. Gamma reports the hang as a timeout when it runs a waiting test before a test that checks the count.")]
        let add = |state| with_free_permits(state, permits);
        let previous = self.state.update(Ordering::Release, Ordering::Relaxed, add);
        // #[gamma::skip(bitwise.and_to_xor, tag = "timeout", reason = "With XOR, the check passes only when the previous state is zero, so a release while a thread waits wakes no thread, and that thread sleeps forever. Gamma reports the hang as a timeout when it runs a waiting test before the test that counts lock acquisitions.")]
        if previous & WAITERS == WAITERS {
            // #[gamma::skip(expr.decrement, tag = "timeout", reason = "With one permit fewer, a release of two permits wakes only one thread, and the other waiting thread sleeps forever. Gamma reports the hang as a timeout.")]
            // #[gamma::skip(expr.increment, tag = "equivalent", reason = "With one permit more, a release of one permit wakes every waiting thread instead of one. The threads that find no free permit wait again, so only the number of wakes changes.")]
            self.wake_native(permits);
        }
    }

    // Wakes waiting threads for `permits` new permits.
    // #[gamma::skip(fn_value.unit, tag = "timeout", reason = "Without the wake, a waiting thread sleeps forever. Gamma reports the hang as a timeout.")]
    // #[gamma::skip(parameter.default_shadow, tag = "equivalent", reason = "With no permits, the release wakes every waiting thread instead of one. The threads that find no free permit wait again, so only the number of wakes changes.")]
    #[cold]
    fn wake_native(&self, permits: usize) {
        let waiters = &self.waiters;
        // A waiting thread holds the lock from its flag update until its wait
        // starts, so a wake under the lock cannot fall between the two.
        #[cfg(test)]
        crate::sync::effects::record_lock();
        let guard = waiters.lock.lock();
        // #[gamma::skip(cond.always_true, cond.negate, relational.eq_to_ne, literal.int_increment, tag = "timeout", reason = "Waking one thread for several permits leaves the other waiting threads asleep forever. Gamma reports the hang as a timeout.")]
        // #[gamma::skip(cond.always_false, literal.int_decrement, tag = "equivalent", reason = "Waking every waiting thread for one permit only adds wakes. The threads that find no free permit wait again.")]
        if permits == 1 {
            // #[gamma::skip(stmt.delete_call, tag = "timeout", reason = "Without the wake, the thread that waits for the permit sleeps forever. Gamma reports the hang as a timeout.")]
            waiters.changed.notify_one();
        } else {
            // #[gamma::skip(stmt.delete_call, tag = "timeout", reason = "Without the wake, the threads that wait for the permits sleep forever. Gamma reports the hang as a timeout.")]
            waiters.changed.notify_all();
        }
        // #[gamma::skip(stmt.delete_call, tag = "timeout", reason = "Without the unlock, the next thread or release that takes the wait lock blocks forever. Gamma reports the hang as a timeout.")]
        waiters.lock.unlock(guard);
    }
}

impl Semaphore<Async> {
    /// Returns a future that waits for a permit.
    ///
    /// The future joins the queue when its first poll finds no free permit, not
    /// when it is created. Dropping the future before it completes removes it
    /// from the queue. If a release already gave it a permit, the semaphore
    /// passes that permit on.
    #[inline]
    #[track_caller]
    pub fn acquire_async(&self) -> SemaphoreAcquire<'_> {
        SemaphoreAcquire {
            acquisition: Acquisition::new(self, Location::caller()),
        }
    }

    /// Returns a future that waits for a permit that holds a clone of `this`.
    ///
    /// The future holds its own clone of `this`, so it does not borrow `this`.
    /// Otherwise it works like [`acquire_async`](Self::acquire_async).
    #[inline]
    #[track_caller]
    pub fn acquire_owned_async(this: &Arc<Self>) -> SemaphoreAcquireOwned {
        SemaphoreAcquireOwned {
            acquisition: Acquisition::new(Arc::clone(this), Location::caller()),
        }
    }

    // Blocks in the queue until this thread takes a permit. The acquisition
    // records the access.
    #[track_caller]
    pub(super) fn wait_in_queue(&self) {
        // The failed attempt of the caller recorded the contention for the whole wait.
        let mut acquisition = Acquisition::contended(self, Location::caller());
        block_on(std::future::poll_fn(|cx| acquisition.poll(cx.waker())));
    }

    #[inline]
    pub(super) fn release_async(&self, permits: usize) {
        if !self.add_free(permits) {
            self.release_queued(permits);
        }
    }

    // Adds free permits unless acquisitions wait for them.
    #[inline]
    fn add_free(&self, permits: usize) -> bool {
        self.state
            .try_update(Ordering::Release, Ordering::Relaxed, |state| {
                (state & WAITERS == 0).then(|| with_free_permits(state, permits))
            })
            .is_ok()
    }

    // Hands permits to waiting acquisitions in queue order and frees the rest.
    #[cold]
    fn release_queued(&self, mut permits: usize) {
        loop {
            // Declared before the lock so that an unwind releases the lock
            // before it drops these wakers.
            let mut grants = Grants::new();
            {
                let mut waiters = self.waiters.queue.lock();
                // Only lock holders set the flag, so a clear flag stays clear
                // while this lock is held.
                if self.add_free(permits) {
                    return;
                }
                // #[gamma::skip(unary.remove_not, tag = "timeout", reason = "A new batch is never full, so the loop grants no permit. Then release_queued locks the queue again forever while acquisitions wait. Gamma reports the hang as a timeout.")]
                while !grants.is_full()
                    // #[gamma::skip(relational.gt_to_lt, literal.int_increment, tag = "timeout", reason = "If the loop cannot grant the last permit, release_queued locks the queue again forever while acquisitions wait. Gamma reports the hang as a timeout.")]
                    && permits > 0
                    && let Some(waker) = waiters.pop_front()
                {
                    grants.push(waker);
                    permits -= 1;
                }
                // #[gamma::skip(cond.always_false, tag = "timeout", reason = "Without this branch, the waiter flag stays set after the queue empties, and the permits that are left never become free. Then release_queued locks the empty queue again forever. Gamma reports the hang as a timeout.")]
                if waiters.is_empty() {
                    // The flag implied a zero count, so the remaining permits
                    // are the whole free count.
                    self.state.store(permits << 1, Ordering::Release);
                    // #[gamma::skip(assign_value.default, tag = "equivalent", reason = "The default usize is zero, so the assigned value does not change.")]
                    permits = 0;
                }
            }
            grants.wake();
            // #[gamma::skip(cond.always_false, cond.negate, relational.eq_to_ne, literal.int_increment, tag = "timeout", reason = "If the loop does not return after it grants the last permit, it locks the queue again forever while other acquisitions wait. Gamma reports the hang as a timeout.")]
            if permits == 0 {
                return;
            }
        }
    }

    // Takes a free permit or queues `waker` behind the waiting acquisitions.
    // Returns the key of the queued slot, or `None` if a permit was taken.
    #[cold]
    fn register(&self, waker: &Waker) -> Option<Key> {
        // Waker code can re-enter the semaphore or panic, so clone outside the lock.
        let waker = waker.clone();
        let mut waiters = self.waiters.queue.lock();
        let previous = self.state.try_update(Ordering::Acquire, Ordering::Relaxed, |state| match state {
            // Earlier acquisitions wait, so join the queue behind them.
            WAITERS => None,
            // No permit is free, so flag the queue before joining it.
            0 => Some(WAITERS),
            // A permit came back after the lock-free attempt, so take it.
            _ => Some(state - PERMIT),
        });
        if matches!(previous, Ok(state) if state >= PERMIT) {
            drop(waiters);
            drop(waker);
            return None;
        }
        Some(waiters.push_back(waker))
    }

    // Completes a queued acquisition after a release removed its slot.
    // Otherwise replaces the stored waker if it does not wake the current task.
    #[cold]
    fn poll_registered(&self, key: Key, waker: &Waker) -> Poll<()> {
        {
            let mut waiters = self.waiters.queue.lock();
            match waiters.get_mut(key) {
                None => return Poll::Ready(()),
                Some(registered) if registered.will_wake(waker) => return Poll::Pending,
                Some(_) => {}
            }
        }
        // Waker code can re-enter the semaphore or panic, so clone outside the lock.
        let replacement = waker.clone();
        let (unused, poll) = {
            let mut waiters = self.waiters.queue.lock();
            match waiters.get_mut(key) {
                Some(registered) => (mem::replace(registered, replacement), Poll::Pending),
                None => (replacement, Poll::Ready(())),
            }
        };
        drop(unused);
        poll
    }

    // Removes the registration of a future that is dropped before completion.
    #[cold]
    fn cancel(&self, key: Key) {
        let removed = {
            let mut waiters = self.waiters.queue.lock();
            let removed = waiters.remove(key);
            if removed.is_some() && waiters.is_empty() {
                // The flag implied a zero count, so clearing it frees no permit.
                self.state.store(0, Ordering::Relaxed);
            }
            removed
        };
        if removed.is_none() {
            // A release granted this registration after its last poll.
            self.release_async(1);
        }
    }
}

impl<M: Mode> fmt::Debug for Semaphore<M> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Semaphore")
            .field("available_permits", &self.available_permits())
            .finish_non_exhaustive()
    }
}

// Returns `state` with `permits` more free permits.
#[inline]
fn with_free_permits(state: usize, permits: usize) -> usize {
    let free = state >> 1;
    assert!(
        permits <= MAX_FREE - free,
        "free semaphore permits would exceed Semaphore::MAX_PERMITS: {free} free, {permits} added",
    );
    state + (permits << 1)
}

// Wakers of granted acquisitions. The queue lock collects them, and they wake
// after it is released, because waker code can re-enter the semaphore.
struct Grants {
    wakers: [Option<Waker>; GRANT_BATCH],
    len: usize,
}

impl Grants {
    const fn new() -> Self {
        Self {
            wakers: [const { None }; GRANT_BATCH],
            len: 0,
        }
    }

    const fn is_full(&self) -> bool {
        self.len == GRANT_BATCH
    }

    fn push(&mut self, waker: Waker) {
        self.wakers[self.len] = Some(waker);
        self.len += 1;
    }

    fn wake(self) {
        for waker in self.wakers.into_iter().flatten() {
            waker.wake();
        }
    }
}

// Registration state that the borrowed and owned futures share.
struct Acquisition<S: Deref<Target = Semaphore<Async>>> {
    // `None` after completion, when the permit owns the reference.
    semaphore: Option<S>,
    // The queue key from the first waiting poll until completion.
    key: Option<Key>,
    // Set when a blocking caller already recorded that it found no free permit.
    contention_recorded: bool,
    location: &'static Location<'static>,
}

impl<S: Deref<Target = Semaphore<Async>>> Acquisition<S> {
    const fn new(semaphore: S, location: &'static Location<'static>) -> Self {
        Self {
            semaphore: Some(semaphore),
            key: None,
            contention_recorded: false,
            location,
        }
    }

    const fn contended(semaphore: S, location: &'static Location<'static>) -> Self {
        Self {
            semaphore: Some(semaphore),
            key: None,
            contention_recorded: true,
            location,
        }
    }

    fn poll(&mut self, waker: &Waker) -> Poll<S> {
        let semaphore = self
            .semaphore
            .as_deref()
            .expect("a semaphore acquisition must not be polled after it completed");
        if let Some(key) = self.key {
            if semaphore.poll_registered(key, waker).is_pending() {
                return Poll::Pending;
            }
            self.key = None;
        } else if !semaphore.take_free() {
            // Only the first poll gets here: a pending poll leaves a key, and a
            // ready poll ends the acquisition. So contention is recorded once.
            if !self.contention_recorded {
                semaphore.record_at(EventKind::SemaphoreContention, self.location);
            }
            self.key = semaphore.register(waker);
            if self.key.is_some() {
                return Poll::Pending;
            }
        }
        semaphore.record_at(EventKind::SemaphoreAccess, self.location);
        Poll::Ready(self.semaphore.take().expect("this poll started with the semaphore reference"))
    }

    fn debug(&self, name: &str, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct(name).field("waiting", &self.key.is_some()).finish_non_exhaustive()
    }
}

impl<S: Deref<Target = Semaphore<Async>>> Drop for Acquisition<S> {
    fn drop(&mut self) {
        if let (Some(semaphore), Some(key)) = (&self.semaphore, self.key) {
            semaphore.cancel(key);
        }
    }
}

/// A future that waits for a [`SemaphorePermit`].
///
/// [`Semaphore::acquire_async`] returns this future. Polling it again after it
/// completed panics.
#[must_use = "futures do nothing unless polled or awaited"]
pub struct SemaphoreAcquire<'a> {
    acquisition: Acquisition<&'a Semaphore<Async>>,
}

impl<'a> Future for SemaphoreAcquire<'a> {
    type Output = SemaphorePermit<'a, Async>;

    #[inline]
    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        self.acquisition.poll(cx.waker()).map(|semaphore| SemaphorePermit { semaphore })
    }
}

impl fmt::Debug for SemaphoreAcquire<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.acquisition.debug("SemaphoreAcquire", f)
    }
}

/// A future that waits for an [`OwnedSemaphorePermit`].
///
/// [`Semaphore::acquire_owned_async`] returns this future. Polling it again
/// after it completed panics.
#[must_use = "futures do nothing unless polled or awaited"]
pub struct SemaphoreAcquireOwned {
    acquisition: Acquisition<Arc<Semaphore<Async>>>,
}

impl Future for SemaphoreAcquireOwned {
    type Output = OwnedSemaphorePermit<Async>;

    #[inline]
    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        self.acquisition.poll(cx.waker()).map(OwnedSemaphorePermit::new)
    }
}

impl fmt::Debug for SemaphoreAcquireOwned {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.acquisition.debug("SemaphoreAcquireOwned", f)
    }
}

/// A permit that borrows its [`Semaphore`].
///
/// Dropping the permit gives it back to the semaphore. If acquisitions wait in
/// the queue of a `Semaphore<Async>`, the first one gets it.
#[must_use = "dropping a permit gives it back to the semaphore at once"]
pub struct SemaphorePermit<'a, M: Mode = Sync> {
    semaphore: &'a Semaphore<M>,
}

impl<M: Mode> SemaphorePermit<'_, M> {
    /// Drops the permit without giving it back to the semaphore.
    ///
    /// The semaphore has one permit fewer from now on. Use
    /// [`Semaphore::add_permits`] to add permits again.
    #[inline]
    pub fn forget(self) {
        mem::forget(self);
    }
}

impl<M: Mode> Drop for SemaphorePermit<'_, M> {
    #[inline]
    fn drop(&mut self) {
        self.semaphore.give_back(1, None);
    }
}

impl<M: Mode> fmt::Debug for SemaphorePermit<'_, M> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SemaphorePermit").field("semaphore", self.semaphore).finish()
    }
}

/// A permit that holds an [`Arc`] to its [`Semaphore`].
///
/// The permit keeps the semaphore alive. A struct can store it, and it can
/// move to another thread or task. Dropping the permit gives it back to the
/// semaphore.
#[must_use = "dropping a permit gives it back to the semaphore at once"]
pub struct OwnedSemaphorePermit<M: Mode = Sync> {
    semaphore: Arc<Semaphore<M>>,
    // Set by `forget`, so that the destructor keeps the permit.
    forgotten: bool,
}

impl<M: Mode> OwnedSemaphorePermit<M> {
    const fn new(semaphore: Arc<Semaphore<M>>) -> Self {
        Self {
            semaphore,
            forgotten: false,
        }
    }

    /// Drops the permit without giving it back to the semaphore.
    ///
    /// The semaphore has one permit fewer from now on. Use
    /// [`Semaphore::add_permits`] to add permits again. The permit still drops
    /// its [`Arc`] to the semaphore.
    #[inline]
    pub fn forget(mut self) {
        self.forgotten = true;
    }

    /// Returns the semaphore that this permit belongs to.
    #[inline]
    #[must_use]
    pub const fn semaphore(&self) -> &Arc<Semaphore<M>> {
        &self.semaphore
    }
}

impl<M: Mode> Drop for OwnedSemaphorePermit<M> {
    #[inline]
    fn drop(&mut self) {
        if !self.forgotten {
            self.semaphore.give_back(1, None);
        }
    }
}

impl<M: Mode> fmt::Debug for OwnedSemaphorePermit<M> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("OwnedSemaphorePermit")
            .field("semaphore", &self.semaphore)
            .finish_non_exhaustive()
    }
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use super::*;
    use crate::sync::effects;

    #[test]
    fn a_contended_release_frees_its_permits_if_the_waiters_left_before_it_locked() {
        // The lock-free release saw waiters, but they left before it took the lock.
        let semaphore = Semaphore::<Async> {
            state: AtomicUsize::new(PERMIT),
            waiters: WaitersAsync::new(),
        };
        semaphore.release_queued(2);
        assert_eq!(semaphore.available_permits(), 3);
        assert!(semaphore.waiters.queue.lock().is_empty());
    }

    #[test]
    fn releases_take_no_queue_lock_while_no_acquisition_waits() {
        let semaphore = Semaphore::<Async>::new(1);
        let permit = semaphore.try_acquire().unwrap();
        effects::take();
        drop(permit);
        assert_eq!(effects::take().locks, 0);

        // Cancelling the last waiting acquisition makes the next release lock-free.
        let permit = semaphore.try_acquire().unwrap();
        let mut waiting = semaphore.acquire_async();
        assert!(Pin::new(&mut waiting).poll(&mut Context::from_waker(Waker::noop())).is_pending());
        drop(waiting);
        effects::take();
        drop(permit);
        assert_eq!(effects::take().locks, 0);
    }

    #[test]
    fn add_permits_grants_a_full_batch_under_each_queue_lock() {
        let semaphore = Semaphore::<Async>::new(0);
        let mut context = Context::from_waker(Waker::noop());
        let mut waiting: Vec<_> = (0..2 * GRANT_BATCH).map(|_| semaphore.acquire_async()).collect();
        for acquisition in &mut waiting {
            assert!(Pin::new(acquisition).poll(&mut context).is_pending());
        }
        effects::take();
        semaphore.add_permits(2 * GRANT_BATCH);
        assert_eq!(effects::take().locks, 2);
    }

    #[test]
    #[cfg(any(test, feature = "seismograph"))]
    fn a_blocking_acquisition_records_contention_once_for_its_whole_wait() {
        use seismograph::recorder::event::EventKind as RecordedKind;

        let _recording = crate::telemetry_test_util::enable_recording();
        let count = crate::telemetry_test_util::recorded_test_events;
        let semaphore = Arc::new(Semaphore::<Async>::new(1));
        let mut held = Semaphore::try_acquire_owned(&semaphore);
        let before = (count(RecordedKind::SemaphoreContention), count(RecordedKind::SemaphoreAccess));
        // The injected park returns the held permit, so the blocked thread gets it.
        effects::with_park(move || drop(held.take()), || Semaphore::acquire_owned(&semaphore).forget());
        assert_eq!(
            (
                count(RecordedKind::SemaphoreContention) - before.0,
                count(RecordedKind::SemaphoreAccess) - before.1,
            ),
            (1, 1)
        );
        assert_blocked_acquisition_names_its_caller();
    }

    // The access after a blocking wait names the same call as the failed attempt before it.
    #[cfg(any(test, feature = "seismograph"))]
    fn assert_blocked_acquisition_names_its_caller() {
        use seismograph::recorder::event::EventKind as RecordedKind;

        let events = seismograph::recorder::current_thread_events().unwrap();
        let location = |kind| events.iter().rfind(|event| event.kind == kind).unwrap().location.clone();
        let contention = location(RecordedKind::SemaphoreContention).unwrap();
        assert_eq!(contention.file(), file!());
        assert_eq!(location(RecordedKind::SemaphoreAccess), Some(contention));
    }

    // Waits until `sleepers` threads wait for a permit of `semaphore`.
    fn wait_for_sleepers(semaphore: &Semaphore<Sync>, sleepers: usize) {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while semaphore.waiters.sleepers.load(Ordering::Acquire) != sleepers {
            assert!(
                testing::is_mutation_testing() || std::time::Instant::now() < deadline,
                "{sleepers} threads must start to wait for a permit"
            );
            std::thread::yield_now();
        }
    }

    #[test]
    #[cfg(any(test, feature = "seismograph"))]
    fn a_native_blocking_acquisition_records_contention_once_and_access_when_it_wakes() {
        use seismograph::recorder::event::EventKind as RecordedKind;

        let _recording = crate::telemetry_test_util::enable_recording();
        let count = crate::telemetry_test_util::recorded_test_events;
        let semaphore = Arc::new(Semaphore::<Sync>::new(1));
        let held = Semaphore::try_acquire_owned(&semaphore).unwrap();
        let before = (count(RecordedKind::SemaphoreContention), count(RecordedKind::SemaphoreAccess));
        // The other thread returns the permit only after this thread waits for it.
        let releaser = std::thread::spawn({
            let semaphore = Arc::clone(&semaphore);
            move || {
                wait_for_sleepers(&semaphore, 1);
                drop(held);
            }
        });
        Semaphore::acquire_owned(&semaphore).forget();
        releaser.join().unwrap();
        assert_eq!(
            (
                count(RecordedKind::SemaphoreContention) - before.0,
                count(RecordedKind::SemaphoreAccess) - before.1,
            ),
            (1, 1)
        );
        assert_blocked_acquisition_names_its_caller();
    }

    #[test]
    fn a_native_wait_takes_a_permit_that_came_back_before_it_slept() {
        // A release can add a permit after the failed attempt of the caller.
        let semaphore = Semaphore::<Sync> {
            state: AtomicUsize::new(PERMIT),
            waiters: WaitersSync::new(),
        };
        semaphore.wait_native();
        // The wait took the permit, and the last waiting thread cleared the flag.
        assert_eq!(semaphore.state.load(Ordering::Relaxed), 0);

        // While another thread waits, the flag stays set, so a release wakes it.
        semaphore.waiters.sleepers.store(1, Ordering::Relaxed);
        semaphore.add_permits(1);
        semaphore.wait_native();
        assert_eq!(semaphore.state.load(Ordering::Relaxed), WAITERS);
    }

    #[test]
    fn native_release_dispatches_a_wake_only_for_registered_waiters() {
        for (state, expected_locks) in [(0, 0), (WAITERS, 1)] {
            let semaphore = Semaphore::<Sync> {
                state: AtomicUsize::new(state),
                waiters: WaitersSync::new(),
            };
            effects::take();

            semaphore.add_permits(1);

            assert_eq!(effects::take().locks, expected_locks);
            semaphore.try_acquire().unwrap().forget();
        }
    }

    #[test]
    fn native_releases_lock_only_while_a_thread_waits() {
        let semaphore = Arc::new(Semaphore::<Sync>::new(1));
        effects::take();
        // A free permit needs no lock to take or to give back.
        drop(semaphore.acquire());
        assert_eq!(effects::take().locks, 0);

        let permit = Semaphore::try_acquire_owned(&semaphore).unwrap();
        let waiting = std::thread::spawn({
            let semaphore = Arc::clone(&semaphore);
            move || Semaphore::acquire_owned(&semaphore).forget()
        });
        wait_for_sleepers(&semaphore, 1);
        effects::take();
        drop(permit);
        // The release found the waiting thread and woke it under the wait lock.
        assert_eq!(effects::take().locks, 1);
        waiting.join().unwrap();

        // The thread took the permit and cleared the flag, so releases are lock-free again.
        assert_eq!(semaphore.state.load(Ordering::Relaxed), 0);
        semaphore.add_permits(1);
        assert_eq!(effects::take().locks, 0);
    }

    #[test]
    fn adding_permits_wakes_every_waiting_thread_that_they_serve() {
        let semaphore = Semaphore::<Sync>::new(0);
        let both_hold = std::sync::Barrier::new(3);
        std::thread::scope(|scope| {
            for _ in 0..2 {
                scope.spawn(|| {
                    let _permit = semaphore.acquire();
                    // Each thread keeps its permit until both threads hold one.
                    both_hold.wait();
                });
            }
            wait_for_sleepers(&semaphore, 2);
            semaphore.add_permits(2);
            both_hold.wait();
        });
        assert_eq!(semaphore.state.load(Ordering::Relaxed), 2 * PERMIT);
    }
}
