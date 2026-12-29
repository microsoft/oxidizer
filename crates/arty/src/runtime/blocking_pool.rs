// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use std::cell::OnceCell;
use std::num::NonZeroUsize;
use std::panic::AssertUnwindSafe;
use std::rc::Rc;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::thread::JoinHandle;

use many_cpus::SystemHardware;
use performables::sync::mutex::Mutex;
use tick::{SimpleClock, Stopwatch};
use vicinal::worker_policy::{BindContext, BindError, BoundPolicy, WorkerGroup, WorkerGroupId, WorkerGroups, WorkerPolicy};

use crate::runtime::config::RuntimeName;
use crate::runtime::thread::BlockingTask;
use crate::runtime::thread_pool::spawn_thread;

/// How long, in milliseconds, tasks must stay queued before the pool adds a blocking thread.
const GROWTH_INTERVAL_MS: u64 = 100;

/// A `vicinal` pool that starts without blocking threads and adds them on demand, up to a limit.
#[derive(Debug)]
pub(crate) struct BlockingPool {
    scheduler: vicinal::Scheduler,
    // Fields drop in order: `_pool` stops the workers before `scaling` joins their threads.
    _pool: vicinal::Pool,
    scaling: Scaling,
}

impl BlockingPool {
    pub(crate) fn new(
        name: RuntimeName,
        stack_size: usize,
        max_threads: Option<NonZeroUsize>,
        hardware: SystemHardware,
        clock: &SimpleClock,
    ) -> Self {
        let max_threads = max_threads.map_or_else(|| hardware.processors().len(), NonZeroUsize::get);
        let group = Rc::new(OnceCell::new());
        let pool = vicinal::Pool::builder()
            .name(name.as_str())
            .hardware(hardware)
            .worker_policy(OneGroup(Rc::clone(&group)))
            .build()
            .expect("binding one worker group without workers cannot fail");
        let mut uptime = Stopwatch::new_coarse(clock);
        uptime.start();
        Self {
            scheduler: pool.scheduler(),
            _pool: pool,
            scaling: Scaling {
                group: Rc::into_inner(group)
                    .and_then(OnceCell::into_inner)
                    .expect("binding stores the group and drops the policy"),
                name,
                stack_size,
                max_threads,
                uptime,
                spawned: AtomicUsize::default(),
                queued_since_ms: AtomicU64::default(),
                threads: AssertUnwindSafe(Mutex::default()),
            },
        }
    }

    /// Queues `f`, then adds a blocking thread if the pool has none or tasks stayed queued too long.
    pub(crate) fn execute(&self, f: impl FnOnce() + Send + 'static) {
        self.scheduler.spawn_and_forget(f);
        // After admission, this thread reads queue state that it has just written.
        let scaling = &self.scaling;
        let spawned = scaling.spawned.load(Ordering::Relaxed);
        // #[gamma::skip(cond.always_false, cond.negate, relational.eq_to_ne, literal.int_increment, tag = "timeout", reason = "Skipping first-worker startup leaves zero blocking workers running, so tests waiting on blocking tasks hang.")]
        if spawned == 0 {
            // #[gamma::skip(stmt.delete_call, literal.int_decrement, tag = "timeout", reason = "Skipping first-worker startup leaves zero blocking workers running, so tests waiting on blocking tasks hang.")]
            // #[gamma::skip(literal.int_increment, reason = "Only a concurrent race between two first submissions reaches grow(1) with one thread already started, which a test cannot order without timing.")]
            scaling.grow(1);
        } else if spawned < scaling.max_threads && scaling.backlog_lasted() {
            scaling.grow(scaling.max_threads);
        }
    }
}

/// Creates the one worker group of the pool and sends every task to it.
#[derive(Debug)]
struct OneGroup(Rc<OnceCell<WorkerGroup>>);

impl WorkerPolicy for OneGroup {
    fn bind(self, context: BindContext<'_>) -> Result<impl BoundPolicy, BindError> {
        let group = context.groups().add(context.pool_name().to_owned());
        // Blocking threads share processors with pinned async workers, so they do not spin while idle.
        // #[gamma::skip(stmt.delete_call, literal.bool_flip, reason = "Idle spinning is a performance-only hint in vicinal with no observable API or behavioral contract.")]
        group.set_idle_spinning(false);
        let id = group.id();
        _ = self.0.set(group);
        Ok(BoundGroup(id))
    }
}

#[derive(Debug)]
struct BoundGroup(WorkerGroupId);

impl BoundPolicy for BoundGroup {
    fn select_group(&self, _groups: &WorkerGroups) -> WorkerGroupId {
        self.0
    }
}

/// Starts the blocking threads of a [`BlockingPool`] and joins them on drop.
#[derive(Debug)]
struct Scaling {
    group: WorkerGroup,
    name: RuntimeName,
    stack_size: usize,
    max_threads: usize,
    uptime: Stopwatch,
    spawned: AtomicUsize,
    /// One more than the `uptime` milliseconds when tasks started to stay queued, or `0` without a backlog.
    queued_since_ms: AtomicU64,
    // Only started threads are pushed, so an unwind cannot leave the list inconsistent.
    threads: AssertUnwindSafe<Mutex<Vec<JoinHandle<()>>>>,
}

impl Scaling {
    /// Returns whether tasks stayed queued for [`GROWTH_INTERVAL_MS`], and restarts the interval if so.
    #[inline] // Callgrind showed that without the hint this function stays a call on the submission path.
    fn backlog_lasted(&self) -> bool {
        let since = self.queued_since_ms.load(Ordering::Relaxed);
        // The length includes the task that the caller has just queued, unless a worker took it.
        if self.group.queue_len() < 2 {
            // #[gamma::skip(cond.always_true, tag = "equivalent", reason = "Storing zero over zero changes nothing; the check only avoids writing the cache line.")]
            if since != 0 {
                self.queued_since_ms.store(0, Ordering::Relaxed);
            }
            return false;
        }
        let now = u64::try_from(self.uptime.elapsed().as_millis())
            // #[gamma::skip(expr.decrement, tag = "equivalent", reason = "The following saturating_add(1) maps both u64::MAX and u64::MAX - 1 to u64::MAX.")]
            .unwrap_or(u64::MAX)
            .saturating_add(1);
        if since == 0 {
            self.queued_since_ms.store(now, Ordering::Relaxed);
            return false;
        }
        now.saturating_sub(since) >= GROWTH_INTERVAL_MS
            && self
                .queued_since_ms
                .compare_exchange(since, now, Ordering::Relaxed, Ordering::Relaxed)
                .is_ok()
    }

    /// Starts one blocking thread unless the pool already has `limit` threads.
    #[cold]
    // #[gamma::skip(fn_value.unit, parameter.default_shadow, tag = "timeout", reason = "Without spawning a blocking worker, submitted blocking tasks never run and tests hang.")]
    fn grow(&self, limit: usize) {
        let mut threads = self.threads.lock_result().unwrap_or_else(performables::Error::into_inner);
        // #[gamma::skip(cond.always_true, cond.negate, relational.ge_to_le, tag = "timeout", reason = "Returning early when threads is empty prevents the first blocking worker from starting, so tests hang.")]
        if threads.len() >= limit {
            return;
        }
        let worker = self.group.add_worker();
        let thread = spawn_thread(&self.name.blocking_worker(threads.len()), self.stack_size, move || {
            #[cfg(all(target_os = "linux", not(miri)))]
            reset_affinity();
            BlockingTask::enter_blocking_thread();
            // #[gamma::skip(stmt.delete_call, tag = "timeout", reason = "Without worker.run(), the blocking thread exits immediately and blocking tasks never run, so tests hang.")]
            worker.run();
        })
        .expect("the OS must be able to spawn a blocking worker thread");
        threads.push(thread);
        self.spawned.store(threads.len(), Ordering::Relaxed);
    }
}

impl Drop for Scaling {
    fn drop(&mut self) {
        // `BlockingPool` dropped its `vicinal::Pool` first, which stopped the workers. Joining their
        // threads lets thread-local destructors finish before `Runtime::stop` returns.
        for thread in self.threads.get_mut().drain(..) {
            _ = thread.join();
        }
    }
}

/// Lets a new blocking thread run on every processor that the process can use.
///
/// On Linux, a new thread copies the affinity mask of the thread that creates it. Blocking pools
/// often grow on a pinned async worker, so without this reset every new blocking thread would
/// share that worker's processor.
#[cfg(all(target_os = "linux", not(miri)))]
#[cold]
fn reset_affinity() {
    many_cpus::SystemHardware::current().all_processors().pin_current_thread_to();
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))] // Test scaffolding is not runtime behavior.
// Public runtime construction cannot control the clock that times a backlog.
mod tests {
    use std::sync::mpsc;
    use std::time::Duration;

    use ::testing::recv_with_watchdog;
    use many_cpus::fake::HardwareBuilder;
    use tick::ClockControl;

    use super::*;

    #[test]
    fn a_pool_starts_without_threads_and_grows_after_a_lasting_backlog() {
        let control = ClockControl::new();
        let hardware = SystemHardware::fake(HardwareBuilder::from_counts(NonZeroUsize::new(3).unwrap(), NonZeroUsize::MIN));
        let pool = BlockingPool::new(
            RuntimeName::default(),
            1 << 21,
            NonZeroUsize::new(2),
            hardware,
            &control.to_simple_clock(),
        );
        let scaling = &pool.scaling;
        let state = || {
            (
                scaling.spawned.load(Ordering::Relaxed),
                scaling.queued_since_ms.load(Ordering::Relaxed),
            )
        };
        assert_eq!(state(), (0, 0));

        // The first task starts the first thread and blocks it until the test ends.
        let (started_tx, started) = mpsc::channel();
        let (release, released) = mpsc::channel::<()>();
        pool.execute(move || {
            started_tx.send(()).unwrap();
            _ = recv_with_watchdog(&released);
        });
        assert_eq!(state(), (1, 0));
        recv_with_watchdog(&started).unwrap();

        let (done_tx, done) = mpsc::channel();
        let submit = || {
            let done_tx = done_tx.clone();
            pool.execute(move || done_tx.send(()).unwrap());
            state()
        };
        // One queued task is no backlog, so it clears an earlier backlog.
        scaling.queued_since_ms.store(1, Ordering::Relaxed);
        assert_eq!(submit(), (1, 0));
        // A second queued task starts a backlog at 0 ms, which the pool stores as 1.
        assert_eq!(submit(), (1, 1));
        control.advance(Duration::from_millis(GROWTH_INTERVAL_MS - 1));
        assert_eq!(submit(), (1, 1));
        control.advance(Duration::from_millis(1));
        assert_eq!(submit(), (2, GROWTH_INTERVAL_MS + 1));

        // The second thread runs the queued tasks. At its limit, the pool tracks no backlog.
        for _ in 0..4 {
            recv_with_watchdog(&done).unwrap();
        }
        scaling.queued_since_ms.store(1, Ordering::Relaxed);
        assert_eq!(submit(), (2, 1));
        recv_with_watchdog(&done).unwrap();
        scaling.grow(2);
        assert_eq!(state().0, 2);
        release.send(()).unwrap();
    }
}
