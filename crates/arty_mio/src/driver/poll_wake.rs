// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use std::io;
use std::sync::{Arc, Mutex};
use std::task::Wake;

use mio::{Registry, Waker};

use crate::worker::DRIVER_WAKE_TOKEN;

const LOCK_INVARIANT: &str = "every lock path reads or takes the stored native waker without user callbacks, so these operations cannot poison the mutex or invalidate its slot";

/// Adapts a Mio waker to the task waker contract required by an Arty driver.
pub(super) struct PollWake {
    /// Native waker until shutdown deactivates it.
    inner: Mutex<Option<Arc<Waker>>>,
}

impl PollWake {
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
    /// Operating systems do not expose a deterministic construction failure.
    #[cfg_attr(coverage_nightly, coverage(off))]
    fn new_native_waker(registry: &Registry) -> io::Result<Waker> {
        Waker::new(registry, DRIVER_WAKE_TOKEN)
    }

    pub(super) fn wake_poll(&self) {
        if let Some(waker) = self.inner.lock().expect(LOCK_INVARIANT).as_ref() {
            _ = waker.wake();
        }
    }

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
