// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Adapts a native Mio waker to [`std::task::Wake`] and supports shutdown
//! deactivation.

use std::io;
use std::sync::{Arc, Mutex};
use std::task::Wake;

use mio::{Registry, Waker};

use crate::worker::DRIVER_WAKE_TOKEN;

/// Explains why the poll-waker mutex cannot be poisoned by its own operations.
const LOCK_INVARIANT: &str = "every lock path reads or takes the stored native waker without user callbacks, so these operations cannot poison the mutex or invalidate its slot";

/// Adapts a native [`Waker`](https://docs.rs/mio/latest/mio/struct.Waker.html) to the task [`Wake`] contract.
///
/// The adapter can interrupt a blocked poll. Shutdown deactivates it so later
/// wake attempts become no-ops.
pub(super) struct PollWake {
    /// Stores the active native waker.
    inner: Mutex<Option<Arc<Waker>>>,
}

impl PollWake {
    /// Creates an adapter and an independent shutdown wake handle for the same
    /// poll.
    ///
    /// Mio permits one active waker for each poll. The returned handle remains
    /// usable to interrupt the poll for shutdown after [`Self::deactivate`].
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

    /// Creates a native waker for the driver's internal token.
    #[cfg_attr(coverage_nightly, coverage(off))]
    fn new_native_waker(registry: &Registry) -> io::Result<Waker> {
        Waker::new(registry, DRIVER_WAKE_TOKEN)
    }

    /// Interrupts the native poll while the adapter remains active.
    pub(super) fn wake_poll(&self) {
        if let Some(waker) = self.inner.lock().expect(LOCK_INVARIANT).as_ref() {
            _ = waker.wake();
        }
    }

    /// Permanently turns later wake requests into no-ops.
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
