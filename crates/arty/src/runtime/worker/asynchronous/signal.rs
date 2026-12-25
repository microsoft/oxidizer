// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Wake notification shared by an asynchronous worker and its callers.

use std::sync::{Arc as StdArc, OnceLock};
use std::task::{Wake, Waker};
use std::time::Duration;

use performables::arc::Arc;
use performables::sync::notify::Notify;

/// A coalescing notification shared by task wakers and the command dispatcher.
#[derive(Debug, Default)]
pub(crate) struct Signal {
    ready: Notify,
    driver_waker: OnceLock<Waker>,
    #[cfg(test)]
    wait_observer: Option<std::sync::mpsc::Sender<()>>,
    /// Reports the requested timeout immediately before a timed wait starts.
    ///
    /// The report does not establish that the current thread has parked.
    #[cfg(test)]
    timed_wait_observer: Option<std::sync::mpsc::Sender<Duration>>,
}

impl Signal {
    #[cfg(test)]
    pub(crate) fn with_wait_observer(wait_observer: std::sync::mpsc::Sender<()>) -> Self {
        Self {
            wait_observer: Some(wait_observer),
            ..Self::default()
        }
    }

    /// Reports the requested timeout immediately before a timed wait starts.
    ///
    /// The report does not establish that the current thread has parked.
    #[cfg(test)]
    pub(crate) fn with_timed_wait_observer(timed_wait_observer: std::sync::mpsc::Sender<Duration>) -> Self {
        Self {
            timed_wait_observer: Some(timed_wait_observer),
            ..Self::default()
        }
    }

    pub(crate) fn wait_for_notification(&self) {
        if !self.ready.try_wait() {
            #[cfg(test)]
            if let Some(wait_observer) = &self.wait_observer {
                _ = wait_observer.send(());
            }
            self.ready.wait();
        }
    }

    pub(crate) fn take_notification(&self) -> bool {
        self.ready.try_wait()
    }

    pub(crate) fn wait(&self, timeout: Duration) {
        #[cfg(test)]
        if let Some(timed_wait_observer) = &self.timed_wait_observer {
            _ = timed_wait_observer.send(timeout);
        }
        _ = self.ready.wait_timeout(timeout);
    }

    pub(crate) fn waker(signal: &Arc<Self>) -> Waker {
        // Wake requires a standard Arc; both handles share the same allocation.
        Waker::from(Arc::into_std_arc(Arc::clone(signal)))
    }

    pub(crate) fn set_driver_waker(&self, waker: Waker) {
        assert!(
            self.driver_waker.set(waker).is_ok(),
            "a worker installs its I/O driver interrupt waker once"
        );
    }

    #[cfg(test)]
    #[cfg_attr(coverage_nightly, coverage(off))]
    pub(crate) fn is_notified(&self) -> bool {
        self.ready.is_notified()
    }

    fn notify(&self) {
        self.ready.notify_one();
        if let Some(driver_waker) = self.driver_waker.get() {
            driver_waker.wake_by_ref();
        }
    }
}

impl Wake for Signal {
    fn wake(self: StdArc<Self>) {
        self.notify();
    }

    fn wake_by_ref(self: &StdArc<Self>) {
        self.notify();
    }
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))] // Test scaffolding is not runtime behavior.
// The internal notification and parking protocol has no standalone public API.
mod tests {
    use std::sync::mpsc;
    use std::thread;

    use ::testing::recv_with_watchdog;

    use super::*;

    #[test]
    fn driver_waker_is_installed_once_and_interrupted_for_every_notification() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        struct Counter(AtomicUsize);
        impl Wake for Counter {
            fn wake(self: StdArc<Self>) {
                self.0.fetch_add(1, Ordering::Relaxed);
            }
        }

        let (waited, wait_observer) = mpsc::channel();
        let signal = Signal::with_wait_observer(waited);
        let counter = StdArc::new(Counter(AtomicUsize::new(0)));
        signal.set_driver_waker(Waker::from(StdArc::clone(&counter)));
        assert!(std::panic::catch_unwind(|| signal.set_driver_waker(Waker::noop().clone())).is_err());
        signal.notify();
        signal.notify();
        assert_eq!(counter.0.load(Ordering::Relaxed), 2);
        assert!(signal.is_notified());
        signal.wait_for_notification();
        assert!(wait_observer.try_recv().is_err());
        assert!(!signal.take_notification());
        signal.notify();
        assert!(signal.take_notification());
        assert!(!signal.take_notification());
        assert_eq!(counter.0.load(Ordering::Relaxed), 3);
    }

    #[test]
    fn notification_before_wait_is_retained_and_consumed() {
        let signal = Arc::new(Signal::default());
        let waker = Signal::waker(&signal);
        waker.wake_by_ref();
        assert!(signal.is_notified());
        signal.wait(Duration::ZERO);
        assert!(!signal.is_notified());
        waker.wake();
        assert!(signal.is_notified());
        signal.wait(Duration::ZERO);
        assert!(!signal.is_notified());
    }

    #[test]
    fn remote_wake_releases_an_indefinite_waiter() {
        let (wait_entered, wait_entry) = mpsc::channel();
        let signal = Arc::new(Signal::with_wait_observer(wait_entered));
        let (done_tx, done_rx) = mpsc::channel();
        let waiter = Arc::clone(&signal);
        let worker = thread::spawn(move || {
            waiter.wait_for_notification();
            done_tx.send(()).unwrap();
        });
        recv_with_watchdog(&wait_entry).unwrap();
        assert!(matches!(done_rx.try_recv(), Err(mpsc::TryRecvError::Empty)));
        Signal::waker(&signal).wake_by_ref();
        recv_with_watchdog(&done_rx).unwrap();
        worker.join().unwrap();
        // Consuming the notification proves the worker reached the wait without relying on timing.
        assert!(!signal.is_notified());
    }

    #[test]
    fn notification_before_indefinite_wait_is_retained_and_consumed() {
        let signal = Arc::new(Signal::default());
        Signal::waker(&signal).wake_by_ref();
        assert!(signal.is_notified());

        signal.wait_for_notification();

        assert!(!signal.is_notified());
    }

    #[test]
    fn an_unnotified_wait_can_time_out() {
        let signal = Signal::default();
        signal.wait(Duration::ZERO);
        assert!(!signal.is_notified());
    }
}
