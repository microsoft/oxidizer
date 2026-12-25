// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering};

use super::LateWorkers;
use crate::task::preparation::BlockingJob;

/// Source of identities that tell the monitoring of different application pools apart.
static NEXT_POOL: AtomicU64 = AtomicU64::new(1);

thread_local! {
    /// The monitoring workers of this thread, one for each application pool whose functions it ran.
    ///
    /// Thread exit drops them, which marks the workers stopped.
    static POOL_WORKERS: RefCell<Vec<Rc<PoolWorker>>> = const { RefCell::new(Vec::new()) };
}

/// Monitoring for a blocking pool that the application supplies.
///
/// Arty does not know the threads of such a pool. A thread registers as a blocking worker when it
/// first runs a function of the pool, and stays registered until it exits. This also applies while
/// task recording is off. A function counts as queued from its submission until a thread starts it.
///
/// Running a blocking pool function inline on an attached Arty async worker thread is an
/// anti-pattern and is not supported for worker lifecycle monitoring.
#[derive(Debug)]
pub(crate) struct PoolMonitoring {
    id: u64,
    workers: OnceLock<LateWorkers>,
}

impl Default for PoolMonitoring {
    fn default() -> Self {
        Self {
            // The identity only needs to be unique, not ordered with other memory.
            // #[gamma::skip(literal.int_increment, reason = "Pool identities only need to differ, so a step of two works as well.")]
            id: NEXT_POOL.fetch_add(1, Ordering::Relaxed),
            workers: OnceLock::new(),
        }
    }
}

impl PoolMonitoring {
    /// Lets the threads of the pool register through `workers`.
    pub(crate) fn enable(&self, workers: LateWorkers) {
        // The runtime enables monitoring once, before a thread can start a function.
        _ = self.workers.set(workers);
    }

    /// Returns whether the runtime monitors the threads of the pool.
    // #[gamma::skip(fn_value.bool_true, tag = "equivalent", reason = "The jobs of an unmonitored pool then carry the pool context, but find no gate to register through, so only a clone differs.")]
    pub(crate) fn is_enabled(&self) -> bool {
        self.workers.get().is_some()
    }

    /// Runs `body` on the calling thread, and records it on the monitoring worker of the thread.
    pub(crate) fn run(&self, body: BlockingJob) -> std::thread::Result<()> {
        let Some(worker) = self.current_worker() else {
            return std::panic::catch_unwind(std::panic::AssertUnwindSafe(body));
        };
        let _running = Running::enter(&worker);
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(body))
    }

    /// Returns the monitoring worker of the calling thread, and registers it on first use.
    fn current_worker(&self) -> Option<Rc<PoolWorker>> {
        let gate = self.workers.get()?;
        POOL_WORKERS
            .try_with(|workers| {
                // No borrow lasts while a function runs, so a nested function finds the list free.
                // #[gamma::skip(try.propagate_to_unwrap, reason = "No borrow of the list lasts while a function runs, so the borrow never fails.")]
                let mut workers = workers.try_borrow_mut().ok()?;
                if let Some(worker) = workers.iter().find(|worker| worker.pool == self.id) {
                    return Some(Rc::clone(worker));
                }
                // Forget the workers of runtimes that stopped.
                // #[gamma::skip(stmt.delete_call, reason = "The entries of stopped runtimes have other pool identities, so keeping them only costs memory.")]
                workers.retain(|worker| worker.gate.is_open());
                // #[gamma::skip(try.propagate_to_unwrap, reason = "Registration fails only when the runtime stops between the shutdown check of a function and its start.")]
                let worker = Rc::new(PoolWorker {
                    pool: self.id,
                    gate: gate.clone(),
                    monitoring: gate.register_blocking()?,
                    depth: Cell::new(0),
                });
                workers.push(Rc::clone(&worker));
                Some(worker)
            })
            .ok()
            .flatten()
    }
}

/// The monitoring worker of one thread for one application pool.
#[derive(Debug)]
struct PoolWorker {
    pool: u64,
    gate: LateWorkers,
    monitoring: seismograph_runtime::Runtime,
    /// The number of functions that run on the thread. A function can run inside another one.
    depth: Cell<usize>,
}

/// Marks the worker running while a function runs, also during a panic.
struct Running<'a>(&'a PoolWorker);

impl<'a> Running<'a> {
    fn enter(worker: &'a PoolWorker) -> Self {
        let depth = worker.depth.get();
        // A new registration is running, so only a parked worker needs the transition.
        if depth == 0 {
            worker.monitoring.thread_unparked();
        }
        worker.depth.set(depth.saturating_add(1));
        Self(worker)
    }
}

impl Drop for Running<'_> {
    fn drop(&mut self) {
        let depth = self.0.depth.get().saturating_sub(1);
        self.0.depth.set(depth);
        if depth == 0 {
            self.0.monitoring.thread_parked();
        }
    }
}

impl Drop for PoolWorker {
    fn drop(&mut self) {
        self.monitoring.thread_stopped();
    }
}

#[cfg(test)]
mod tests {
    use seismograph::recorder::{Configuration, Policy};
    use seismograph_runtime::{Runtime, TaskIdentity};

    use super::{POOL_WORKERS, PoolMonitoring};
    use crate::runtime::monitoring::Monitoring;
    use crate::runtime::shutdown::Shutdown;
    use crate::task::handle::JoinHandlePool;
    use crate::task::preparation::prepare_blocking;

    #[test]
    fn a_thread_forgets_its_workers_of_stopped_runtimes_when_it_registers_again() {
        let _monitoring = crate::runtime::monitoring::TEST_LOCK.lock().unwrap();
        seismograph::recorder(Configuration::default());
        std::thread::spawn(|| {
            let runtimes =
                ["stale-first", "stale-second", "stale-third"].map(|name| Monitoring::from_runtime(Runtime::builder(name).build()));
            let pools = [(); 3].map(|()| PoolMonitoring::default());
            for (pool, runtime) in pools.iter().zip(&runtimes) {
                pool.enable(runtime.late_workers().clone());
            }
            let run = |index: usize| {
                let identity = TaskIdentity::from_location(std::panic::Location::caller());
                let monitoring = runtimes[index].runtime().blocking_task(identity);
                let (job, handle) = prepare_blocking(&JoinHandlePool::new(Shutdown::default()), || (), monitoring, None);
                pools[index].run(job).unwrap();
                futures::executor::block_on(handle).unwrap();
                POOL_WORKERS.with_borrow(Vec::len)
            };

            // The worker of a runtime that still runs stays.
            assert_eq!((run(0), run(1)), (1, 2));
            runtimes[0].finish();
            assert_eq!(run(2), 2);
        })
        .join()
        .unwrap();

        seismograph::recorder(Configuration::default());
    }

    #[test]
    fn finishing_a_job_and_exiting_an_application_pool_thread_record_worker_lifecycle() {
        use seismograph::recorder::event::EventKind;

        let _monitoring = crate::runtime::monitoring::TEST_LOCK.lock().unwrap();
        seismograph::recorder(Configuration::default().runtime_tasks(Policy::enabled()));
        seismograph::recorder::clear_buffers().unwrap();
        let monitoring = Monitoring::from_runtime(Runtime::builder("pool-worker-stop").build());
        let runtime_id = monitoring.runtime().id();
        let pool = std::sync::Arc::new(PoolMonitoring::default());
        pool.enable(monitoring.late_workers().clone());

        let worker_thread = std::thread::spawn({
            let pool = std::sync::Arc::clone(&pool);
            let runtime = monitoring.runtime().clone();
            move || {
                // Initialize this thread's recorder before POOL_WORKERS so
                // PoolWorker::drop runs while the recorder is still active.
                let thread_id = seismograph::recorder::thread_id();
                let identity = TaskIdentity::from_location(std::panic::Location::caller());
                let task = runtime.blocking_task(identity);
                let (job, handle) = prepare_blocking(&JoinHandlePool::new(Shutdown::default()), || (), task, None);
                pool.run(job).unwrap();
                futures::executor::block_on(handle).unwrap();
                thread_id
            }
        })
        .join()
        .unwrap();

        let encoded = seismograph::snapshot(seismograph::snapshot::SnapshotOptions::new()).unwrap();
        monitoring.finish();
        seismograph::recorder(Configuration::default());
        seismograph::recorder::clear_buffers().unwrap();
        let decoded = seismograph::snapshot::decode(encoded.as_bytes()).unwrap();
        let lifecycle: Vec<_> = decoded
            .events
            .events
            .iter()
            .filter(|event| event.thread_id == worker_thread && event.runtime().is_some_and(|payload| payload.runtime_id == runtime_id))
            .filter_map(|event| matches!(event.kind, EventKind::WorkerParked | EventKind::WorkerStopped).then_some(event.kind))
            .collect();
        assert_eq!(lifecycle, [EventKind::WorkerParked, EventKind::WorkerStopped]);
    }

    #[test]
    fn monitored_jobs_run_both_monitored_and_unmonitored_bodies() {
        let _monitoring = crate::runtime::monitoring::TEST_LOCK.lock().unwrap();
        seismograph::recorder(Configuration::default().runtime_tasks(Policy::enabled()));
        let runtime = Runtime::builder("blocking-job-transitions").build();
        let monitoring = runtime.blocking_task(TaskIdentity::from_location(std::panic::Location::caller()));
        let pool = JoinHandlePool::new(Shutdown::default());
        let (job, handle) = prepare_blocking(&pool, || 1, monitoring, None);
        job();
        assert_eq!(futures::executor::block_on(handle).unwrap(), 1);
        let (job, handle) = prepare_blocking(&pool, || 2, None, None);
        job();
        assert_eq!(futures::executor::block_on(handle).unwrap(), 2);

        seismograph::recorder(Configuration::default());
    }

    #[test]
    fn a_function_runs_also_when_its_thread_has_no_monitoring_worker() {
        // Monitoring that the runtime did not enable has no worker for the thread to record on.
        let pool = JoinHandlePool::new(Shutdown::default());
        let (job, handle) = prepare_blocking(&pool, || 7, None, None);

        PoolMonitoring::default().run(job).unwrap();

        assert_eq!(futures::executor::block_on(handle).unwrap(), 7);
    }

    #[test]
    fn dropping_a_monitored_job_records_cancellation() {
        let _monitoring = crate::runtime::monitoring::TEST_LOCK.lock().unwrap();
        seismograph::recorder({
            let mut updated = Configuration::default();
            updated.policies.runtime_tasks = Policy::enabled();
            updated
        });
        let runtime = Runtime::builder("blocking-job-cancellation").build();
        let identity = TaskIdentity::from_location(std::panic::Location::caller());
        let mut monitoring = runtime.blocking_task(identity);
        if let Some(task) = &mut monitoring {
            task.spawned(seismograph_runtime::TaskProperties::default);
        }
        let pool = JoinHandlePool::new(Shutdown::default());
        let (job, _handle) = prepare_blocking(&pool, || 1, monitoring, None);

        drop(job);

        let encoded = seismograph::snapshot(seismograph::snapshot::SnapshotOptions::new()).unwrap();
        let decoded = seismograph::snapshot::decode(encoded.as_bytes()).unwrap();
        assert!(
            decoded
                .events
                .events
                .into_iter()
                .any(|event| event.kind == seismograph::recorder::event::EventKind::BlockingTaskCanceled
                    && event.runtime().is_some_and(|payload| payload.subject_id == identity.id().get()))
        );
        seismograph::recorder(Configuration::default());
    }
}
