// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Adapts a native [`mio::Waker`](https://docs.rs/mio/latest/mio/struct.Waker.html) to [`std::task::Wake`].
//!
//! [`PollWake`] exposes explicit shutdown deactivation while retaining the
//! public `Wake` contract. Creation returns a separate `Arc<mio::Waker>` so a
//! `SecondaryDriver` can interrupt a blocked helper poll after Arty's
//! [`PollWake`] has been deactivated. Native wakes use
//! [`DRIVER_WAKE_TOKEN`].
//!
//! Ref: `docs/implementation.md`, "Secondary startup and shutdown
//! choreography".

use std::io;
use std::sync::{Arc, Mutex};
use std::task::Wake;

use mio::{Registry, Waker};

use crate::worker::DRIVER_WAKE_TOKEN;

/// Explains the invariant that makes locking [`PollWake::inner`] infallible.
///
/// Every critical section only reads or takes the stored native waker. It does
/// not run user callbacks, so the mutex cannot be poisoned by those operations.
const LOCK_INVARIANT: &str = "every lock path reads or takes the stored native waker without user callbacks, so these operations cannot poison the mutex or invalidate its slot";

/// Adapts a native [`Waker`](https://docs.rs/mio/latest/mio/struct.Waker.html) to the task [`Wake`] contract.
///
/// Arty's driver waker can interrupt a blocked Mio poll through
/// [`DRIVER_WAKE_TOKEN`], and shutdown can deactivate future wake attempts.
/// `inner` serializes `wake_poll` with `deactivate`, so a concurrent wake cannot
/// use a torn-down slot. No user callback runs under the mutex, and
/// `deactivate` drops the removed `Arc<Waker>` after unlocking.
///
/// Ref: `docs/implementation.md`, "Secondary startup and shutdown
/// choreography".
pub(super) struct PollWake {
    /// Holds the active native waker; `deactivate` replaces it with `None`.
    inner: Mutex<Option<Arc<Waker>>>,
}

impl PollWake {
    /// Creates an adapter that supports deactivation and an independent native
    /// waker clone.
    ///
    /// Both handles target [`DRIVER_WAKE_TOKEN`]. A secondary driver retains
    /// the independent [`Arc<Waker>`] as its private shutdown waker.
    pub(super) fn new_shared(registry: &Registry) -> io::Result<(Self, Arc<Waker>)> {
        // #[gamma::skip(try.propagate_to_unwrap, reason = "The operating system controls native waker creation and provides no deterministic fault injection.")]
        let waker = Arc::new(Self::new_native_waker(registry)?);
        Ok((
            Self {
                inner: Mutex::new(Some(Arc::clone(&waker))),
            },
            waker,
        ))
    }

    /// Creates the native wake endpoint.
    ///
    /// This `coverage(off)` wrapper isolates [`Waker::new`](https://docs.rs/mio/latest/mio/struct.Waker.html#method.new) failures that depend
    /// on the operating system and cannot be injected deterministically in unit
    /// tests. It binds the endpoint to [`DRIVER_WAKE_TOKEN`].
    #[cfg_attr(coverage_nightly, coverage(off))]
    fn new_native_waker(registry: &Registry) -> io::Result<Waker> {
        Waker::new(registry, DRIVER_WAKE_TOKEN)
    }

    /// Wakes the native poll endpoint when the adapter remains active.
    ///
    /// This becomes a no-op after [`Self::deactivate`]. Errors from
    /// [`Waker::wake`](https://docs.rs/mio/latest/mio/struct.Waker.html#method.wake) are discarded because poll wakeups are best-effort
    /// interrupts; shutdown or an already-signaled poller needs no propagated
    /// error from a `Wake` callback.
    pub(super) fn wake_poll(&self) {
        if let Some(waker) = self.inner.lock().expect(LOCK_INVARIANT).as_ref() {
            _ = waker.wake();
        }
    }

    /// Permanently suppresses later wake requests.
    ///
    /// This clears `inner` and drops the extracted `Arc<Waker>` outside the
    /// mutex, so later calls to [`Self::wake_poll`] or the [`Wake`]
    /// implementation are no-ops.
    pub(super) fn deactivate(&self) {
        let waker = self.inner.lock().expect(LOCK_INVARIANT).take();
        drop(waker);
    }
}

impl Wake for PollWake {
    // #[gamma::skip(fn_value.unit, stmt.delete_call, tag = "timeout", reason = "Without this wake, a driver blocked in Mio polling cannot observe shutdown and the mutation test stalls.")]
    fn wake(self: Arc<Self>) {
        self.wake_poll();
    }

    // #[gamma::skip(fn_value.unit, stmt.delete_call, tag = "timeout", reason = "Without this wake, a driver blocked in Mio polling cannot observe shutdown and the mutation test stalls.")]
    fn wake_by_ref(self: &Arc<Self>) {
        self.wake_poll();
    }
}
