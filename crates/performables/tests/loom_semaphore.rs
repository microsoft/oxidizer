// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Loom models for the protocols of `performables::sync::semaphore::Semaphore`:
//! the first-in, first-out queue of `Semaphore<Async>` and the native waits of
//! `Semaphore<Sync>`.
//!
//! These model the production algorithms rather than the production type,
//! because Loom cannot instrument its `std` atomics, its internal mutex, and
//! its native waits.

#![cfg(loom)]
#![allow(clippy::unwrap_used, reason = "poisoning requires a prior model failure")]

use std::collections::VecDeque;

use loom::cell::UnsafeCell;
use loom::sync::atomic::{AtomicUsize, Ordering};
use loom::sync::{Arc, Condvar, Mutex};
use loom::thread;

// Same state word as the semaphore: `free permits << 1 | WAITERS`. Queue keys
// stand in for slot keys, and a missing key means that a release granted it.
const WAITERS: usize = 1;
const PERMIT: usize = 1 << 1;

struct Semaphore {
    state: AtomicUsize,
    queue: Mutex<VecDeque<usize>>,
}

impl Semaphore {
    fn new(permits: usize) -> Self {
        Self {
            state: AtomicUsize::new(permits << 1),
            queue: Mutex::new(VecDeque::new()),
        }
    }

    fn take_free(&self) -> bool {
        let mut state = self.state.load(Ordering::Relaxed);
        while let Some(next) = state.checked_sub(PERMIT) {
            match self.state.compare_exchange_weak(state, next, Ordering::Acquire, Ordering::Relaxed) {
                Ok(_) => return true,
                Err(current) => state = current,
            }
        }
        false
    }

    fn add_free(&self, permits: usize) -> bool {
        let mut state = self.state.load(Ordering::Relaxed);
        while state & WAITERS == 0 {
            match self
                .state
                .compare_exchange_weak(state, state + (permits << 1), Ordering::Release, Ordering::Relaxed)
            {
                Ok(_) => return true,
                Err(current) => state = current,
            }
        }
        false
    }

    fn release(&self, permits: usize) {
        if !self.add_free(permits) {
            self.release_queued(permits);
        }
    }

    // Grants one waiter per lock acquisition, which also explores the relock
    // between the production grant batches.
    fn release_queued(&self, mut permits: usize) {
        loop {
            {
                let mut queue = self.queue.lock().unwrap();
                if self.add_free(permits) {
                    return;
                }
                if permits > 0 && queue.pop_front().is_some() {
                    permits -= 1;
                }
                if queue.is_empty() {
                    self.state.store(permits << 1, Ordering::Release);
                    permits = 0;
                }
            }
            if permits == 0 {
                return;
            }
        }
    }

    // Returns whether the registration took a free permit instead of queueing.
    fn register(&self, key: usize) -> bool {
        let mut queue = self.queue.lock().unwrap();
        let mut state = self.state.load(Ordering::Relaxed);
        loop {
            let next = match state {
                WAITERS => break,
                0 => WAITERS,
                _ => state - PERMIT,
            };
            match self.state.compare_exchange_weak(state, next, Ordering::Acquire, Ordering::Relaxed) {
                Ok(previous) if previous >= PERMIT => return true,
                Ok(_) => break,
                Err(current) => state = current,
            }
        }
        queue.push_back(key);
        false
    }

    fn granted(&self, key: usize) -> bool {
        !self.queue.lock().unwrap().contains(&key)
    }

    fn cancel(&self, key: usize) {
        let removed = {
            let mut queue = self.queue.lock().unwrap();
            let removed = queue.iter().position(|queued| *queued == key).map(|index| queue.remove(index));
            if removed.is_some() && queue.is_empty() {
                self.state.store(0, Ordering::Relaxed);
            }
            removed.is_some()
        };
        if !removed {
            self.release(1);
        }
    }

    fn acquire(&self, key: usize) {
        if self.take_free() || self.register(key) {
            return;
        }
        while !self.granted(key) {
            thread::yield_now();
        }
    }
}

#[test]
fn semaphore_handoff_publishes_the_previous_holders_writes() {
    loom::model(|| {
        let semaphore = Arc::new(Semaphore::new(1));
        let data = Arc::new(UnsafeCell::new(0_usize));
        let holders = (1..=2)
            .map(|key| {
                let semaphore = Arc::clone(&semaphore);
                let data = Arc::clone(&data);
                thread::spawn(move || {
                    semaphore.acquire(key);
                    // SAFETY: the single permit excludes the other holder.
                    data.with_mut(|value| unsafe { *value += 1 });
                    semaphore.release(1);
                })
            })
            .collect::<Vec<_>>();

        for holder in holders {
            holder.join().unwrap();
        }
        // SAFETY: both holders joined.
        assert_eq!(data.with(|value| unsafe { *value }), 2);
        assert_eq!(semaphore.state.load(Ordering::Acquire), PERMIT);
        assert!(semaphore.queue.lock().unwrap().is_empty());
    });
}

#[test]
fn semaphore_release_racing_registration_cannot_strand_a_waiter() {
    loom::model(|| {
        let semaphore = Arc::new(Semaphore::new(0));
        let waiter = {
            let semaphore = Arc::clone(&semaphore);
            thread::spawn(move || {
                semaphore.acquire(1);
                semaphore.release(1);
            })
        };

        semaphore.release(1);
        waiter.join().unwrap();
        assert_eq!(semaphore.state.load(Ordering::Acquire), PERMIT);
        assert!(semaphore.queue.lock().unwrap().is_empty());
    });
}

#[test]
fn semaphore_two_releases_serve_two_racing_registrations() {
    loom::model(|| {
        let semaphore = Arc::new(Semaphore::new(0));
        let registrations = [1, 2].map(|key| {
            let semaphore = Arc::clone(&semaphore);
            thread::spawn(move || semaphore.take_free() || semaphore.register(key))
        });

        semaphore.release(1);
        let direct = registrations.map(|registration| registration.join().unwrap());
        semaphore.release(1);
        for (key, direct) in [1, 2].into_iter().zip(direct) {
            assert!(direct || semaphore.granted(key));
        }
        assert_eq!(semaphore.state.load(Ordering::Acquire), 0);
        assert!(semaphore.queue.lock().unwrap().is_empty());
    });
}

#[test]
fn semaphore_cancellation_racing_a_grant_keeps_the_permit() {
    loom::model(|| {
        let semaphore = Arc::new(Semaphore::new(0));
        assert!(!semaphore.register(1));
        let releaser = {
            let semaphore = Arc::clone(&semaphore);
            thread::spawn(move || semaphore.release(1))
        };
        let canceller = {
            let semaphore = Arc::clone(&semaphore);
            thread::spawn(move || semaphore.cancel(1))
        };

        releaser.join().unwrap();
        canceller.join().unwrap();
        assert_eq!(semaphore.state.load(Ordering::Acquire), PERMIT);
        assert!(semaphore.queue.lock().unwrap().is_empty());
    });
}

#[test]
fn semaphore_multi_permit_release_racing_head_cancellation_serves_the_next_waiter() {
    loom::model(|| {
        let semaphore = Arc::new(Semaphore::new(0));
        assert!(!semaphore.register(1));
        assert!(!semaphore.register(2));
        let releaser = {
            let semaphore = Arc::clone(&semaphore);
            thread::spawn(move || semaphore.release(2))
        };
        let canceller = {
            let semaphore = Arc::clone(&semaphore);
            thread::spawn(move || semaphore.cancel(1))
        };

        releaser.join().unwrap();
        canceller.join().unwrap();
        assert!(semaphore.granted(2));
        assert_eq!(semaphore.state.load(Ordering::Acquire), PERMIT);
    });
}

// Same state word and wait protocol as `Semaphore<Sync>`. A waiting thread sets
// WAITERS under the wait lock before it checks for a free permit. A release
// that finds WAITERS wakes waiting threads under that lock. The lock protects
// the number of waiting threads, and the last one clears WAITERS.
struct NativeSemaphore {
    state: AtomicUsize,
    sleepers: Mutex<usize>,
    changed: Condvar,
}

impl NativeSemaphore {
    fn new(permits: usize) -> Self {
        Self {
            state: AtomicUsize::new(permits << 1),
            sleepers: Mutex::new(0),
            changed: Condvar::new(),
        }
    }

    fn take_free(&self) -> bool {
        let mut state = self.state.load(Ordering::Relaxed);
        while let Some(next) = state.checked_sub(PERMIT) {
            match self.state.compare_exchange_weak(state, next, Ordering::Acquire, Ordering::Relaxed) {
                Ok(_) => return true,
                Err(current) => state = current,
            }
        }
        false
    }

    fn acquire(&self) {
        if self.take_free() {
            return;
        }
        let mut sleepers = self.sleepers.lock().unwrap();
        *sleepers += 1;
        loop {
            let previous = self.state.fetch_or(WAITERS, Ordering::Acquire);
            if previous < PERMIT {
                sleepers = self.changed.wait(sleepers).unwrap();
            } else if self.take_free() {
                break;
            }
        }
        *sleepers -= 1;
        if *sleepers == 0 {
            self.state.fetch_and(!WAITERS, Ordering::Relaxed);
        }
    }

    fn release(&self, permits: usize) {
        if self.state.fetch_add(permits << 1, Ordering::Release) & WAITERS == WAITERS {
            let _sleepers = self.sleepers.lock().unwrap();
            if permits == 1 {
                self.changed.notify_one();
            } else {
                self.changed.notify_all();
            }
        }
    }
}

#[test]
fn native_release_racing_a_wait_cannot_strand_the_waiting_thread() {
    loom::model(|| {
        let semaphore = Arc::new(NativeSemaphore::new(0));
        let waiter = {
            let semaphore = Arc::clone(&semaphore);
            thread::spawn(move || {
                semaphore.acquire();
                semaphore.release(1);
            })
        };

        semaphore.release(1);
        waiter.join().unwrap();
        // The last waiting thread cleared the flag.
        assert_eq!(semaphore.state.load(Ordering::Acquire), PERMIT);
    });
}

#[test]
fn native_multi_permit_release_wakes_every_waiting_thread() {
    // Three threads bound the preemptions; the two-thread race above stays exhaustive.
    let mut model = loom::model::Builder::new();
    model.preemption_bound = Some(2);
    model.check(|| {
        let semaphore = Arc::new(NativeSemaphore::new(0));
        let waiters = [(); 2].map(|()| {
            let semaphore = Arc::clone(&semaphore);
            // Each thread keeps its permit, so only the release can serve both.
            thread::spawn(move || semaphore.acquire())
        });

        semaphore.release(2);
        for waiter in waiters {
            waiter.join().unwrap();
        }
        assert_eq!(semaphore.state.load(Ordering::Acquire), 0);
    });
}

#[test]
fn native_barging_acquisition_cannot_strand_a_waiting_thread() {
    let mut model = loom::model::Builder::new();
    model.preemption_bound = Some(2);
    model.check(|| {
        let semaphore = Arc::new(NativeSemaphore::new(0));
        let waiter = {
            let semaphore = Arc::clone(&semaphore);
            thread::spawn(move || semaphore.acquire())
        };
        let releaser = {
            let semaphore = Arc::clone(&semaphore);
            thread::spawn(move || semaphore.release(1))
        };

        // A barging thread can take the permit before the woken thread, and
        // its release must then wake the waiting thread again.
        if semaphore.take_free() {
            semaphore.release(1);
        }
        releaser.join().unwrap();
        waiter.join().unwrap();
        assert_eq!(semaphore.state.load(Ordering::Acquire), 0);
    });
}
