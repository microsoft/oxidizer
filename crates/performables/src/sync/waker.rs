// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use std::fmt;
use std::sync::atomic::{AtomicBool, Ordering};
use std::task::Waker;

use crate::sync::raw_mutex::RawMutex;
use crate::telemetry::{self, EventKind};

/// A slot that holds one task's waker and can be woken from any thread.
///
/// Use it to build a future or stream that another thread completes. On each
/// pending poll, the future calls [`register`](Self::register) with its
/// current waker and then checks its condition. The other thread first makes
/// the condition true and then calls [`wake`](Self::wake). This order cannot
/// lose a wake: either `wake` finds the registered waker, or the check after
/// `register` sees the condition.
///
/// `wake` removes the waker, so register again before each wait. Registering
/// a waker that [`will_wake`](Waker::will_wake) the stored one keeps the
/// stored waker and does not clone. Waker clones, drops and wakes run while no
/// internal lock is held, so a waker may call back into the same slot.
///
/// With the `seismograph` feature, the slot records `WakerRegister` when
/// `register` stores a waker, `WakerWake` when `wake` wakes a stored
/// waker, and `WakerTake` when [`take`](Self::take) returns a stored waker.
/// A `register` call that keeps the stored waker records no event. A `wake`
/// or `take` call on an empty slot also records no event.
///
/// # Examples
///
/// ```
/// use std::sync::atomic::{AtomicBool, Ordering};
/// use std::task::{Context, Poll, Waker};
///
/// use performables::sync::waker::AtomicWaker;
///
/// struct Signal {
///     ready: AtomicBool,
///     waker: AtomicWaker,
/// }
///
/// impl Signal {
///     fn poll_ready(&self, cx: &mut Context<'_>) -> Poll<()> {
///         self.waker.register(cx.waker());
///         if self.ready.load(Ordering::Acquire) {
///             Poll::Ready(())
///         } else {
///             Poll::Pending
///         }
///     }
///
///     fn set(&self) {
///         self.ready.store(true, Ordering::Release);
///         self.waker.wake();
///     }
/// }
///
/// let signal = Signal {
///     ready: AtomicBool::new(false),
///     waker: AtomicWaker::new(),
/// };
/// let mut cx = Context::from_waker(Waker::noop());
/// assert!(signal.poll_ready(&mut cx).is_pending());
/// signal.set();
/// assert!(signal.poll_ready(&mut cx).is_ready());
/// ```
pub struct AtomicWaker {
    // Mirrors whether the slot holds a waker, so a first registration can
    // clone before it locks. A stale value only costs an extra lock or clone.
    registered: AtomicBool,
    waker: RawMutex<Option<Waker>>,
}

impl AtomicWaker {
    /// Creates an empty slot.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            registered: AtomicBool::new(false),
            waker: RawMutex::new(None),
        }
    }

    /// Stores `waker` to be woken by the next [`wake`](Self::wake).
    ///
    /// The new waker replaces a different stored waker. A `wake` that happens
    /// after this call returns wakes `waker`.
    #[track_caller]
    pub fn register(&self, waker: &Waker) {
        let mut prepared = (!self.registered.load(Ordering::Acquire)).then(|| waker.clone());
        let previous = loop {
            let mut slot = self.waker.lock();
            if slot.as_ref().is_some_and(|stored| stored.will_wake(waker)) {
                drop(slot);
                drop(prepared);
                return;
            }
            if let Some(replacement) = prepared.take() {
                let previous = slot.replace(replacement);
                self.registered.store(true, Ordering::Release);
                // #[gamma::skip(loop.break_value_default, tag = "timeout", reason = "The replaced waker then drops while the slot is locked, so a waker that registers again from its drop deadlocks; Gamma reports the hang as a timeout.")]
                break previous;
            }
            drop(slot);
            // #[gamma::skip(stmt.delete_assign, option.some_to_none, tag = "timeout", reason = "Without a prepared clone the loop never stores a waker and retries forever; Gamma reports the hang as a timeout.")]
            prepared = Some(waker.clone());
        };
        self.record(EventKind::WakerRegister);
        drop(previous);
    }

    /// Wakes and removes the registered waker, if any.
    #[track_caller]
    pub fn wake(&self) {
        if let Some(waker) = self.remove() {
            // Record first, so the events of the woken task follow this one.
            self.record(EventKind::WakerWake);
            waker.wake();
        }
    }

    /// Removes and returns the registered waker without waking it.
    #[must_use]
    #[track_caller]
    pub fn take(&self) -> Option<Waker> {
        let waker = self.remove();
        if waker.is_some() {
            self.record(EventKind::WakerTake);
        }
        waker
    }

    fn remove(&self) -> Option<Waker> {
        // Always lock: a lock-free check could miss a registration whose
        // caller has not yet observed the condition set before this call.
        let mut slot = self.waker.lock();
        self.registered.store(false, Ordering::Release);
        slot.take()
    }

    #[track_caller]
    fn record(&self, kind: EventKind) {
        telemetry::record(kind, std::ptr::from_ref(self).cast::<()>());
    }
}

impl Default for AtomicWaker {
    fn default() -> Self {
        Self::new()
    }
}

impl fmt::Debug for AtomicWaker {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AtomicWaker")
            .field("registered", &self.registered.load(Ordering::Acquire))
            .finish_non_exhaustive()
    }
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use std::sync::Arc;

    use super::AtomicWaker;
    use crate::sync::test_waker::{WakerCounts, counting_waker};

    #[test]
    fn registering_the_same_waker_again_clones_nothing() {
        let counts = Arc::new(WakerCounts::default());
        let waker = counting_waker(&counts);
        let slot = AtomicWaker::new();
        crate::sync::effects::take();
        slot.register(&waker);
        // The first registration clones before it locks, so one lock suffices.
        assert_eq!((counts.clones(), crate::sync::effects::take().locks), (1, 1));
        slot.register(&waker);
        assert_eq!(counts.clones(), 1);
    }
}
