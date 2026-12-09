// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use std::io;
use std::sync::{Arc, Mutex};
use std::task::Wake;

use mio::Registry;

use crate::worker::DRIVER_WAKE_TOKEN;

const LOCK_INVARIANT: &str = "every lock path reads or takes the Option or wakes Mio without user callbacks, so these operations cannot poison the mutex or invalidate its slot";

/// Adapts a Mio waker to the task waker contract required by an Arty driver.
pub(super) struct PollWake {
    /// Native waker until shutdown deactivates it.
    inner: Mutex<Option<mio::Waker>>,
}

impl PollWake {
    pub(super) fn new(registry: &Registry) -> io::Result<Self> {
        mio::Waker::new(registry, DRIVER_WAKE_TOKEN).map(|inner| Self {
            inner: Mutex::new(Some(inner)),
        })
    }

    pub(super) fn wake_poll(&self) {
        if let Some(waker) = self.inner.lock().expect(LOCK_INVARIANT).as_ref() {
            let _ = waker.wake();
        }
    }

    pub(super) fn deactivate(&self) {
        let waker = self.inner.lock().expect(LOCK_INVARIANT).take();
        drop(waker);
    }
}

impl Wake for PollWake {
    fn wake(self: Arc<Self>) {
        self.wake_poll();
    }

    fn wake_by_ref(self: &Arc<Self>) {
        self.wake_poll();
    }
}
