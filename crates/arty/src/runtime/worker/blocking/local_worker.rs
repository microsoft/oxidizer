// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use std::cell::RefCell;

use performables::arc::Arc;

use crate::runtime::worker;
use crate::runtime::worker::blocking::PoolIdentity;

thread_local! {
    static CURRENT: RefCell<Option<LocalWorker>> = const { RefCell::new(None) };
}

/// Blocking pool identity attached to each pool thread.
#[derive(Debug)]
pub(crate) struct LocalWorker {
    pool: PoolIdentity,
    /// `None` if the thread started after runtime monitoring stopped.
    monitoring: Option<seismograph_runtime::blocking::Worker>,
}

impl LocalWorker {
    pub(crate) fn install(pool: PoolIdentity, monitoring: Option<seismograph_runtime::blocking::Worker>) {
        worker::WorkerMarker::attach();
        CURRENT.with_borrow_mut(|current| {
            assert!(current.is_none(), "a blocking local worker is already attached to this thread");
            *current = Some(Self { pool, monitoring });
        });
    }

    pub(crate) fn with_monitoring<R>(run: impl FnOnce(Option<&seismograph_runtime::blocking::Worker>) -> R) -> R {
        let mut run = Some(run);
        CURRENT
            .try_with(|current| {
                let current = current.borrow();
                run.take().expect("the local-worker callback is invoked exactly once")(
                    current.as_ref().and_then(|current| current.monitoring.as_ref()),
                )
            })
            .unwrap_or_else(|_| run.take().expect("the local-worker callback is invoked exactly once")(None))
    }

    fn owns_pool(&self, pool: &PoolIdentity) -> bool {
        Arc::ptr_eq(&self.pool, pool)
    }

    pub(crate) fn is_current_pool(pool: &PoolIdentity) -> bool {
        CURRENT
            .try_with(|current| current.borrow().as_ref().is_some_and(|current| current.owns_pool(pool)))
            .unwrap_or(false)
    }
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc;

    use super::*;

    struct TeardownProbe(mpsc::Sender<bool>);

    impl Drop for TeardownProbe {
        fn drop(&mut self) {
            self.0.send(LocalWorker::with_monitoring(|worker| worker.is_none())).unwrap();
        }
    }

    thread_local! {
        static PROBE: std::cell::RefCell<Option<TeardownProbe>> = const { std::cell::RefCell::new(None) };
    }

    #[test]
    fn destroyed_tls_reports_missing_monitoring_instead_of_panicking() {
        let (sender, receiver) = mpsc::channel();
        std::thread::spawn(move || {
            PROBE.set(Some(TeardownProbe(sender)));
            CURRENT.with(|_| {});
        })
        .join()
        .unwrap();

        assert!(receiver.recv().unwrap());
    }
}
