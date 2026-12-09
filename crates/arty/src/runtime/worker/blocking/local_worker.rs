// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use performables::arc::Arc;

use crate::runtime::worker::blocking::PoolIdentity;
use crate::runtime::worker::{AttachedWorker, ThreadContext};

/// Blocking pool identity attached to each pool thread.
#[derive(Debug)]
pub(crate) struct LocalWorker {
    pool: PoolIdentity,
    /// `None` if the thread started after runtime monitoring stopped.
    monitoring: Option<seismograph_runtime::Runtime>,
}

impl LocalWorker {
    pub(crate) fn install(pool: PoolIdentity, monitoring: Option<seismograph_runtime::Runtime>) {
        ThreadContext::attach_worker(AttachedWorker::Blocking(Self { pool, monitoring }));
    }

    pub(crate) fn with_monitoring<R>(run: impl FnOnce(Option<&seismograph_runtime::Runtime>) -> R) -> R {
        if !ThreadContext::is_blocking_worker() {
            return run(None);
        }
        let mut run = Some(run);
        ThreadContext::try_with(|ctx| {
            let worker = ctx.worker().borrow();
            let monitoring = match worker.as_ref() {
                Some(AttachedWorker::Blocking(current)) => current.monitoring.as_ref(),
                Some(AttachedWorker::Async(_)) | None => None,
            };
            run.take().expect("the local-worker callback is invoked exactly once")(monitoring)
        })
        .unwrap_or_else(|_| run.take().expect("the local-worker callback is invoked exactly once")(None))
    }

    fn owns_pool(&self, pool: &PoolIdentity) -> bool {
        Arc::ptr_eq(&self.pool, pool)
    }

    pub(crate) fn is_current_pool(pool: &PoolIdentity) -> bool {
        if !ThreadContext::is_blocking_worker() {
            return false;
        }
        ThreadContext::try_with(
            |ctx| matches!(ctx.worker().borrow().as_ref(), Some(AttachedWorker::Blocking(current)) if current.owns_pool(pool)),
        )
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
            assert!(ThreadContext::try_with(|_| ()).is_err());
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
            LocalWorker::install(Arc::new(()), None);
        })
        .join()
        .unwrap();

        assert!(receiver.recv().unwrap());
    }
}
