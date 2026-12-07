// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use std::marker::PhantomData;
use std::panic::{AssertUnwindSafe, catch_unwind, resume_unwind};
use std::sync::Arc as StdArc;
use std::task::Waker;

use arty_executor::discard_task_panic_payload;
use arty_io_host::IoRuntime;
use performables::arc::Arc;
use thread_aware::{Thread, ThreadAware};
use tick::runtime::InactiveClock;

use crate::io::{Io, RuntimeDriverHost};
use crate::runtime::config::RuntimeName;
use crate::runtime::dispatch::{DispatcherClient, WorkerEndpoint, WorkerRef};
use crate::runtime::error::Error;
use crate::runtime::monitoring::LateWorkers;
use crate::runtime::shutdown::Shutdown;
use crate::runtime::threads::{BlockingTask, SharedPool};
use crate::runtime::worker::asynchronous::{self, RunOutcome, Signal, WorkerSignal, command_channel};
use crate::runtime::worker::{WorkerMarker, blocking};
use crate::task::Context;

/// The async worker of the calling thread.
///
/// [`ThreadRegistry::attach_worker`](crate::runtime::threads::ThreadRegistry::attach_worker) returns
/// it, and [`run`](Self::run) runs its tasks on this thread until runtime shutdown. The tasks stay on
/// this thread, so the value cannot move to another thread. See
/// [`Pool`](crate::runtime::threads::Pool) for an example.
///
/// # Drop
///
/// Dropping the worker without calling `run` cancels the tasks that it already received. Their join
/// handles report [`JoinError::is_cancelled`](crate::task::JoinError::is_cancelled), or shutdown if
/// runtime shutdown started before. The thread can then attach again.
///
/// Drop the worker before its thread exits, and do not keep it in thread-local storage. Rust can
/// destroy the thread-local state of Arty first, and the I/O drivers of the worker can then be gone
/// when its remaining tasks drop.
#[derive(Debug)]
pub struct Worker {
    inner: asynchronous::Worker,
    context: Context,
    endpoint: WorkerRef,
    dispatcher: DispatcherClient,
    _not_send: PhantomData<*const ()>,
}

impl Worker {
    /// Returns the context of this worker: its scheduler, clock, I/O, and `Thread`.
    ///
    /// Use it to start tasks on this worker before or while it runs. The context and its clones stay
    /// bound to this worker. After the worker drops, the tasks that they start are cancelled, also if
    /// the same thread attaches again. Use the context of the new `Worker` then.
    #[must_use]
    pub fn context(&self) -> &Context {
        &self.context
    }

    /// Returns the waker of this worker.
    ///
    /// A woken worker asks its pool for tasks. Wake it after
    /// [`Pool::submit_remote`](crate::runtime::threads::Pool::submit_remote) received a task for it.
    /// A wake that arrives before the worker sleeps is not lost.
    #[must_use]
    pub fn waker(&self) -> &Waker {
        &self.endpoint.waker
    }

    /// Runs this worker on the calling thread until runtime shutdown reaches it.
    ///
    /// The worker runs its tasks, timers, and I/O drivers, and sleeps while nothing is ready. When
    /// runtime shutdown reaches it, the worker cancels its remaining tasks and returns. A pool cannot
    /// end the worker earlier. If a [`WorkerRun`](crate::runtime::hook::WorkerRun) callback returns
    /// an error, the runtime stops with that error, and this method returns.
    ///
    /// # Panics
    ///
    /// If the runtime itself panics on this thread, the runtime stops, and the panic continues here.
    pub fn run(mut self) {
        let core = self.dispatcher.core();
        core.enter_driving();
        let _exit = scopeguard::guard((), |()| core.exit_driving());
        loop {
            // A failure inside the worker returns through the `WorkerRun` callbacks
            // before it continues here, so that their scopes end in order.
            let mut outcome = None;
            let wrapped = asynchronous::LocalWorker::run_wrapped(self.context.thread(), &mut || {
                outcome = Some(catch_unwind(AssertUnwindSafe(|| self.inner.drive())));
            });
            if let Some(Err(panic)) = outcome {
                // A failure inside the worker. Stop the runtime and this worker, then
                // continue the original panic.
                _ = core.fail(Error::worker_panicked());
                // #[gamma::skip(call_result.default, reason = "stop_after_failure returns unit; default_after preserves its side effects and unit result.")]
                stop_after_failure(&mut self.inner);
                resume_unwind(panic)
            }
            if let Err(error) = wrapped {
                // A callback failed. Stop the runtime with its error. The drop of this worker
                // then cancels its tasks.
                _ = core.fail(error.into_runtime_error());
                return;
            }
            // A new `WorkerRun` hook makes the worker run again inside the hooks.
            if !matches!(outcome, Some(Ok(RunOutcome::Rewrap))) {
                return;
            }
        }
    }
}

/// Stops `worker` after a failure inside it. A second panic during this shutdown is discarded,
/// so that the caller continues the first one.
#[cfg_attr(coverage_nightly, coverage(off))] // No test can make the worker panic a second time while it stops after a failure.
fn stop_after_failure(worker: &mut asynchronous::Worker) {
    if let Err(secondary) = catch_unwind(AssertUnwindSafe(|| worker.shutdown_after_failure())) {
        // #[gamma::skip(stmt.delete_call, reason = "No test can make the worker panic a second time while it stops after a failure.")]
        discard_task_panic_payload(secondary);
    }
}

impl Drop for Worker {
    fn drop(&mut self) {
        self.dispatcher.core().unregister(&self.endpoint);
        self.inner.detach();
        asynchronous::LocalWorker::with_monitoring(|runtime| runtime.map(seismograph_runtime::Runtime::thread_stopped));
        asynchronous::LocalWorker::detach();
    }
}

/// The blocking pool of a runtime, as the builder configured it.
#[derive(Clone, Debug)]
pub(crate) enum BlockingSetup {
    /// The pool of a [`ThreadPool`](crate::runtime::ThreadPool).
    Builtin(blocking::Pool),
    /// A pool that the application supplied.
    Custom(StdArc<SharedPool>),
}

impl BlockingSetup {
    /// Returns a blocking worker, which submits the blocking tasks of the async worker
    /// `worker` to the pool. `None` submits the blocking tasks of the runtime itself.
    pub(crate) fn worker(
        &self,
        shutdown: &Shutdown,
        worker: Option<&Thread>,
        monitoring: &seismograph_runtime::Runtime,
    ) -> Arc<blocking::Worker> {
        match self {
            Self::Builtin(pool) => blocking::Worker::new(pool.clone(), shutdown.clone(), monitoring.clone()),
            Self::Custom(pool) => blocking::Worker::custom(StdArc::clone(pool), shutdown.clone(), worker.cloned(), monitoring.clone()),
        }
    }

    /// Releases the pool after shutdown started: joins the threads of a built-in
    /// pool, or drops a third-party pool.
    pub(crate) fn release(&self) {
        match self {
            Self::Builtin(pool) => pool.join(),
            Self::Custom(pool) => pool.release(),
        }
    }

    /// Lets the threads of an application pool register in runtime monitoring.
    ///
    /// The threads of a built-in pool register through the gate that the pool received when it was created.
    pub(crate) fn enable_monitoring(&self, late_workers: &LateWorkers) {
        if let Self::Custom(pool) = self {
            pool.enable_monitoring(late_workers.clone());
        }
    }
}

/// Runtime services that each attaching thread needs.
#[derive(Debug)]
pub(crate) struct WorkerServices {
    pub(crate) name: RuntimeName,
    pub(crate) clock: InactiveClock,
    pub(crate) io_runtime: IoRuntime,
    pub(crate) blocking: BlockingSetup,
}

/// Makes the calling thread an async worker of `dispatcher`'s runtime.
pub(crate) fn attach(dispatcher: &DispatcherClient) -> Result<Worker, Error> {
    if WorkerMarker::is_current() || BlockingTask::is_running_here() {
        return Err(Error::thread_already_attached());
    }
    let core = dispatcher.core();
    // `Runtime::stop` waits for an attach in progress as for a driving thread. So a
    // worker cannot register with monitoring after the runtime closed monitoring.
    core.enter_driving();
    let _attaching = scopeguard::guard((), |()| core.exit_driving());
    // #[gamma::skip(call.replace_with_default, call_result.default, reason = "With one memory region, the region is 0 either way, and test machines have one region.")]
    let current = core
        .thread_builder()
        .clone()
        .with_numa_node(current_numa_node())
        .build(std::thread::current().id());
    let (clock, io_runtime, blocking_worker) = core.with_services(|services| {
        (
            services.clock.clone(),
            services.io_runtime.clone(),
            services
                .blocking
                .worker(dispatcher.shutdown(), Some(&current), dispatcher.monitoring()),
        )
    });

    asynchronous::LocalWorker::attach();
    let clock = prepare_worker_clock(clock, &current);
    let signal = Arc::new(Signal::default());
    let (commands, command_rx) = command_channel();
    let endpoint = Arc::new(WorkerEndpoint::new(
        commands,
        Signal::waker(&signal),
        current.clone(),
        blocking_worker,
    ));
    // If registration fails, or application code below panics while it clones or
    // relocates hook data, remove the partial worker. The runtime then does not
    // place tasks on it, and the thread can attach again.
    let partial = scopeguard::guard((), |()| {
        core.unregister(&endpoint);
        // #[gamma::skip(stmt.delete_call, tag = "timeout", reason = "Windows CI: without the abandon, the thread stays marked as a worker, so the retried attach fails and the test hangs while it unwinds.")]
        asynchronous::LocalWorker::abandon();
    });
    let hooks = core.register(&endpoint)?;
    // `Runtime::stop` waits for this attach before it stops monitoring.
    let monitoring = dispatcher.monitoring().clone();

    let io = Io::new(io_runtime.clone(), dispatcher.clone(), current.clone());
    let (driver_host, driver_waker) = RuntimeDriverHost::new(&io_runtime, dispatcher.clone(), &current, Signal::waker(&signal));
    // #[gamma::skip(stmt.delete_call, tag = "timeout", reason = "December 1 campaign: this mutation exceeded the test timeout")]
    signal.set_driver_waker(driver_waker);
    let worker = asynchronous::Worker::new(
        command_rx,
        dispatcher.clone(),
        current,
        io,
        clock,
        WorkerSignal(signal),
        monitoring.clone(),
        driver_host,
        hooks,
    );
    scopeguard::ScopeGuard::into_inner(partial);
    let context = worker.context().clone();
    monitoring.thread_started();
    Ok(Worker {
        inner: worker,
        context,
        endpoint,
        dispatcher: dispatcher.clone(),
        _not_send: PhantomData,
    })
}

fn prepare_worker_clock(mut clock: InactiveClock, current: &Thread) -> InactiveClock {
    // #[gamma::skip(stmt.delete_call, reason = "Without relocation, workers share the timers of the template clock; the timers still fire, so only contention changes.")]
    clock.relocate(None, current);
    clock
}

/// Returns the memory region that the calling thread is pinned to, or region 0.
// #[gamma::skip(fn_value.zero, reason = "With one memory region, every thread is in region 0, and test machines have one region.")]
fn current_numa_node() -> u32 {
    #[cfg(not(miri))]
    {
        let hardware = many_cpus::SystemHardware::current();
        // #[gamma::skip(cond.always_false, cond.always_true, cond.negate, reason = "With one memory region, both branches return region 0, and test machines have one region.")]
        if hardware.is_thread_memory_region_pinned() {
            // #[gamma::skip(return_value.default, reason = "With one memory region, the region of every thread is 0, and test machines have one region.")]
            return hardware.current_memory_region_id();
        }
    }
    0
}
