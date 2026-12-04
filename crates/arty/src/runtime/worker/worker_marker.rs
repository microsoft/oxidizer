// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use std::cell::Cell;

thread_local! {
    static ATTACHED: Cell<bool> = const { Cell::new(false) };
}

/// Marks the current thread as owned by an Arty worker.
///
/// A thread can attach again after it detached.
#[derive(Clone, Copy, Debug)]
pub(crate) struct WorkerMarker;

impl WorkerMarker {
    pub(crate) fn attach() {
        assert!(!ATTACHED.replace(true), "a local worker is already attached to this thread");
    }

    pub(crate) fn detach() {
        // Thread-local teardown can run after this cell is gone; nothing remains to clear then.
        _ = ATTACHED.try_with(|attached| attached.set(false));
    }

    pub(crate) fn is_current() -> bool {
        ATTACHED.get()
    }
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))] // Test scaffolding is not runtime behavior.
// Public APIs cannot attach or inspect the worker-classification TLS marker.
mod tests {
    use performables::arc::Arc;

    use super::*;
    use crate::runtime::worker::blocking;

    thread_local! {
        static OWNER: Owner = const { Owner };
    }

    struct Owner;

    impl Drop for Owner {
        fn drop(&mut self) {
            assert!(WorkerMarker::is_current());
        }
    }

    #[test]
    fn worker_marker_attaches_to_the_current_thread() {
        WorkerMarker::attach();
        assert!(WorkerMarker::is_current());
    }

    #[test]
    fn marker_remains_accessible_after_destructible_worker_state() {
        std::thread::spawn(|| {
            OWNER.with(|_| {});
            let monitoring = seismograph_runtime::Runtime::builder("")
                .build()
                .blocking_worker(seismograph_runtime::WorkerMetadata::new(seismograph_runtime::WorkerRole::Blocking));
            blocking::LocalWorker::install(Arc::new(()), Some(monitoring));
        })
        .join()
        .unwrap();
    }
}
