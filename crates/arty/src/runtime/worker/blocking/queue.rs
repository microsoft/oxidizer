// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Native storage for queued blocking functions and active worker slots.

use std::collections::VecDeque;
#[cfg(not(all(test, feature = "test-util")))]
use std::sync::Condvar;
use std::sync::{Arc, Mutex, MutexGuard};

#[cfg(all(test, feature = "test-util"))]
use tests::ScriptedCondvar as Condvar;

use crate::runtime::monitoring::BlockingJob;
use crate::runtime::threads::PoolContext;
use crate::runtime::worker::blocking::LocalWorker;

pub(super) struct QueuedJob {
    pub(super) body: BlockingJob,
    pub(super) shutdown: Option<crate::runtime::shutdown::Shutdown>,
    /// The application pool that forwarded the task. Its monitoring applies while the task runs.
    pub(super) forwarded: Option<Arc<PoolContext>>,
}

#[derive(Default)]
struct State {
    jobs: VecDeque<QueuedJob>,
    stopped: bool,
}

pub(super) struct Queue {
    state: Mutex<State>,
    ready: Condvar,
}

impl Queue {
    pub(super) fn new() -> Self {
        Self {
            state: Mutex::new(State::default()),
            ready: Condvar::default(),
        }
    }

    #[inline]
    pub(super) fn push(&self, mut job: QueuedJob) -> bool {
        let mut state = self
            .state
            .lock()
            .expect("a blocking queue operation must not panic while holding its lock");
        if state.stopped {
            drop(state);
            drop(job);
            return false;
        }
        job.body
            .enqueue(u64::try_from(state.jobs.len()).expect("blocking queue length fits u64"));
        state.jobs.push_back(job);
        drop(state);
        self.ready.notify_one();
        true
    }

    #[inline]
    pub(super) fn pop(&self) -> Option<QueuedJob> {
        let mut state = self
            .state
            .lock()
            .expect("a blocking queue operation must not panic while holding its lock");
        loop {
            #[cfg(all(test, feature = "test-util"))]
            self.ready.check_progress();
            if let Some(job) = state.jobs.pop_front() {
                return Some(job);
            }
            if state.stopped {
                return None;
            }
            // #[gamma::skip(stmt.delete_assign, tag = "timeout", reason = "The December 1 Gamma 0.8 campaign timed out because discarding the reacquired guard prevents the queue wait loop from making progress.")]
            state = self.wait(state);
        }
    }

    // #[gamma::skip(stmt.delete_call, tag = "timing", reason = "Deterministic parked and unparked assertions require an intrusive worker-start hook; cross-thread snapshot timing is not a stable test oracle.")]
    fn wait<'a>(&self, state: MutexGuard<'a, State>) -> MutexGuard<'a, State> {
        LocalWorker::with_monitoring(|worker| worker.map(seismograph_runtime::blocking::Worker::parked));
        let state = self
            .ready
            .wait(state)
            .expect("a blocking queue operation must not panic while holding its lock");
        LocalWorker::with_monitoring(|worker| worker.map(seismograph_runtime::blocking::Worker::unparked));
        state
    }

    pub(super) fn stop(&self) {
        self.state
            .lock()
            .expect("a blocking queue operation must not panic while holding its lock")
            .stopped = true;
        self.ready.notify_all();
    }
}

impl Default for Queue {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
#[cfg(feature = "test-util")]
#[cfg_attr(coverage_nightly, coverage(off))]
mod tests {
    use std::sync::LockResult;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::*;

    #[derive(Default)]
    pub(super) struct ScriptedCondvar {
        native: std::sync::Condvar,
        script: Mutex<Option<WaitScript>>,
        waiting: AtomicUsize,
    }

    struct WaitScript {
        remaining_steps: usize,
        on_wait: Box<dyn FnMut(&mut State) + Send>,
    }

    impl ScriptedCondvar {
        fn script(&self, steps: usize, on_wait: impl FnMut(&mut State) + Send + 'static) {
            *self.script.lock().unwrap() = Some(WaitScript {
                remaining_steps: steps,
                on_wait: Box::new(on_wait),
            });
        }

        pub(super) fn check_progress(&self) {
            if let Some(script) = self.script.lock().unwrap().as_mut() {
                assert!(script.remaining_steps > 0, "an empty queue must wait instead of spinning");
                script.remaining_steps -= 1;
            }
        }

        pub(super) fn wait<'a>(&self, mut state: MutexGuard<'a, State>) -> LockResult<MutexGuard<'a, State>> {
            if let Some(script) = self.script.lock().unwrap().as_mut() {
                (script.on_wait)(&mut state);
                return Ok(state);
            }
            self.native.wait(state)
        }

        pub(super) fn notify_one(&self) {
            self.waiting
                .fetch_update(Ordering::SeqCst, Ordering::SeqCst, |waiting| Some(waiting.saturating_sub(1)))
                .unwrap();
            self.native.notify_one();
        }

        pub(super) fn notify_all(&self) {
            self.waiting.store(0, Ordering::SeqCst);
            self.native.notify_all();
        }
    }

    #[test]
    fn a_stopped_queue_rejects_work_and_releases_the_rejected_callback() {
        let queue = Arc::new(Queue::default());
        queue.ready.script(1, |_| panic!("a stopped queue must not wait for more work"));
        let capture = Arc::new(());
        let lifetime = Arc::downgrade(&capture);
        queue.stop();

        assert!(!queue.push(QueuedJob {
            body: BlockingJob::Plain(Box::new(move || drop(capture))),
            shutdown: None,
            forwarded: None,
        }));

        assert!(lifetime.upgrade().is_none());
        assert!(queue.pop().is_none());
    }

    #[test]
    fn stopping_the_queue_wakes_every_waiting_worker() {
        let queue = Queue::default();
        queue.ready.waiting.store(2, Ordering::SeqCst);

        queue.stop();

        assert_eq!(queue.ready.waiting.load(Ordering::SeqCst), 0);
    }
}
