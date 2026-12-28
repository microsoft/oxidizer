// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Runtime submission and control capabilities.

use std::any::type_name;
use std::fmt;
use std::thread::ThreadId;

use arty_executor::ShutdownCause;
use performables::arc::Arc;
use seismograph_runtime::TaskIdentity;
use thread_aware::ThreadAware;

use crate::runtime::dispatch::{DispatcherCore, WorkerRef};
use crate::runtime::hook::HookRegistration;
use crate::runtime::shutdown::Shutdown;
use crate::runtime::worker::blocking::Worker;
use crate::runtime::{Error, Workers};
use crate::task::Context;
use crate::task::handle::JoinHandle;

/// Cheap shared access to one runtime's routing and shutdown state.
#[derive(Clone)]
pub(crate) struct DispatcherClient {
    core: Arc<DispatcherCore>,
}

impl DispatcherClient {
    pub(crate) fn monitoring(&self) -> &seismograph_runtime::Runtime {
        self.core.monitoring()
    }

    pub(crate) fn finish_monitoring(&self) {
        self.core.finish_monitoring();
    }

    pub(crate) const fn new(core: Arc<DispatcherCore>) -> Self {
        Self { core }
    }

    pub(crate) fn core(&self) -> &Arc<DispatcherCore> {
        &self.core
    }

    pub(crate) fn worker(&self, thread_id: ThreadId) -> Option<WorkerRef> {
        self.core.worker(thread_id)
    }

    pub(crate) fn with_worker<R>(&self, thread: &thread_aware::Thread, f: impl FnOnce(Option<&WorkerRef>) -> R) -> R {
        self.core.with_worker(thread, f)
    }

    pub(crate) fn workers(&self) -> Workers {
        self.core.workers()
    }

    pub(crate) fn runtime_blocking_worker(&self) -> Arc<Worker> {
        self.core.runtime_blocking_worker()
    }

    pub(crate) fn owns(&self, thread: &thread_aware::Thread) -> bool {
        self.core.owns(thread)
    }

    pub(crate) fn shutdown(&self) -> &Shutdown {
        self.core.shutdown()
    }

    /// Submits to a previously resolved worker without discarding destination affinity.
    pub(crate) fn spawn_on_worker<FF, F>(&self, worker: &WorkerRef, future_factory: FF, identity: TaskIdentity) -> JoinHandle<F::Output>
    where
        FF: FnOnce(Context) -> F + Send + 'static,
        F: Future + 'static,
        F::Output: Send + 'static,
    {
        self.core.spawn_on_worker(worker, future_factory, identity)
    }

    /// Gives a task to the thread pool.
    pub(crate) fn place<FF, F>(&self, future_factory: FF, options: crate::task::preparation::SpawnOptions) -> JoinHandle<F::Output>
    where
        FF: FnOnce(Context) -> F + Send + 'static,
        F: Future + 'static,
        F::Output: Send + 'static,
    {
        self.core.place(future_factory, options)
    }

    /// Gives a task to the thread pool, and relocates its result.
    pub(crate) fn place_relocating<FF, F>(&self, future_factory: FF, identity: TaskIdentity) -> JoinHandle<F::Output>
    where
        FF: FnOnce(Context) -> F + Send + 'static,
        F: Future + 'static,
        F::Output: ThreadAware + 'static,
    {
        self.core.place_relocating(future_factory, identity)
    }

    pub(crate) fn spawn_at_worker_relocating<FF, F>(
        &self,
        worker: &WorkerRef,
        future_factory: FF,
        identity: TaskIdentity,
    ) -> JoinHandle<F::Output>
    where
        FF: FnOnce(Context) -> F + Send + 'static,
        F: Future + 'static,
        F::Output: ThreadAware + 'static,
    {
        self.core.spawn_at_worker_relocating(worker, future_factory, identity)
    }

    pub(crate) fn access_io(&self, worker: &WorkerRef, access: Box<dyn FnOnce(&Context) + Send>) -> Result<(), Error> {
        self.core.access_io(worker, access)
    }

    pub(crate) fn register_hook(&self, hook: HookRegistration) {
        self.core.register_hook(hook);
    }

    pub(crate) fn stop(&self, cause: impl Into<ShutdownCause>) -> ShutdownCause {
        self.core.stop_inner(cause.into())
    }

    pub(crate) fn release_retained_hooks(&self) {
        self.core.release_retained_hooks();
    }
}

impl fmt::Debug for DispatcherClient {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct(type_name::<Self>())
            .field("worker_count", &self.workers().len())
            .finish_non_exhaustive()
    }
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))] // Test scaffolding is not runtime behavior.
// Public schedulers cannot fabricate endpoints or expose command queues and pool identity.
mod tests {
    use std::panic::{AssertUnwindSafe, catch_unwind};
    use std::sync::Arc as StdArc;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::task::Waker;

    use arty_executor::Executor;
    use arty_io_core::{Cycle, Driver, DriverError, DriverOptions, IoContext};
    use observed::Sink;
    use thread_aware::{Thread, ThreadBuilder};
    use tick::runtime::InactiveClock;

    use super::*;
    use crate::io::RuntimeDriverHost;
    use crate::runtime::dispatch::test_threads;
    use crate::runtime::testing::{blocking_worker, worker_endpoint};
    use crate::runtime::worker::asynchronous::{LocalWorker, SystemCommand, command_channel};
    use crate::task::scheduler::Scheduler;

    #[test]
    fn private_io_closed_response_returns_error_and_preserves_thread_debug() {
        use arty_io_host::IoRuntime;

        use crate::io::Io;

        let thread = test_threads(1).remove(0);
        let (tx, rx) = command_channel();
        let endpoint = worker_endpoint(tx, Waker::noop().clone(), thread.clone(), blocking_worker(Shutdown::default()));
        let shutdown = Shutdown::default();
        let dispatcher = DispatcherClient::new(DispatcherCore::new(
            nonempty::NonEmpty::new(endpoint),
            shutdown.clone(),
            Vec::new(),
            None,
        ));
        let runtime = IoRuntime::new(Sink::noop());
        let expected = format!("Io {{ runtime: {runtime:?}, dispatcher: {dispatcher:?}, thread: {thread:?} }}");
        let io = Io::new(runtime, dispatcher, thread);
        assert_eq!(format!("{io:?}"), expected);
        let worker_shutdown = shutdown;
        let worker = std::thread::spawn(move || {
            let SystemCommand::AccessIo { access } = rx.system_receiver().recv().unwrap() else {
                panic!("the external context request must enqueue an I/O command");
            };
            worker_shutdown.begin(ShutdownCause::default());
            drop(access);
        });
        let result = io.context::<TestIo>(|| Ok(()));
        assert_eq!(result.err().unwrap().to_string(), Error::runtime_shutting_down().to_string());
        worker.join().unwrap();
        let provider_calls = StdArc::new(AtomicUsize::new(0));
        assert!(
            io.context::<TestIo>({
                let provider_calls = StdArc::clone(&provider_calls);
                move || {
                    provider_calls.fetch_add(1, Ordering::Relaxed);
                    Ok(())
                }
            })
            .is_err()
        );
        // The rejected call returns before any worker can run the provider.
        assert_eq!(provider_calls.load(Ordering::Relaxed), 0);
    }

    #[test]
    fn private_io_panics_are_reported_by_the_access_closure_before_channel_disconnect() {
        use arty_io_host::IoRuntime;

        use crate::io::Io;

        let thread = ThreadBuilder::default().build(std::thread::current().id());
        let (commands, command_rx) = command_channel();
        let shutdown = Shutdown::default();
        let endpoint = worker_endpoint(commands, Waker::noop().clone(), thread.clone(), blocking_worker(shutdown.clone()));
        let dispatcher = DispatcherClient::new(DispatcherCore::new(nonempty::NonEmpty::new(endpoint), shutdown, Vec::new(), None));
        let runtime = IoRuntime::new(Sink::noop());
        let io = Io::new(runtime.clone(), dispatcher.clone(), thread.clone());
        let (clock, _clock_driver) = InactiveClock::new_isolated().activate(Waker::noop().clone());
        let context = Context::new(dispatcher.clone(), clock, io.clone(), thread.clone());
        let worker_context = context.clone();
        let executor = Executor::builder().thread(thread.clone()).build();
        let (driver_host, _driver_waker) = RuntimeDriverHost::new(&runtime, dispatcher.clone(), &thread, Waker::noop().clone());
        LocalWorker::install(
            dispatcher.monitoring().clone(),
            context,
            executor.tasks(),
            executor.shutdown(),
            driver_host,
            Vec::new(),
        );
        let _worker = scopeguard::guard(executor, |executor| {
            LocalWorker::clear_scheduler();
            executor.shutdown().trigger(ShutdownCause::default());
            drop(executor);
            drop(RuntimeDriverHost::uninstall());
        });

        let caller = std::thread::spawn(move || match io.context::<TestIo>(|| panic!("external options provider failed")) {
            Ok(_) => panic!("the panicking provider must not produce a context"),
            Err(error) => error,
        });
        let SystemCommand::AccessIo { access } = command_rx.system_receiver().recv().unwrap() else {
            panic!("the external context request must enqueue an I/O command");
        };
        let panic = catch_unwind(AssertUnwindSafe(|| access.into_inner()(&worker_context)));

        assert!(panic.is_err());
        assert_eq!(caller.join().unwrap().to_string(), "a runtime worker panicked");
    }

    #[test]
    fn clients_observe_the_shared_shutdown_state() {
        let (commands, _command_rx) = crate::runtime::worker::asynchronous::command_channel();
        let worker = worker_endpoint(
            commands,
            Waker::noop().clone(),
            test_threads(1).pop().unwrap(),
            blocking_worker(Shutdown::default()),
        );
        let client = DispatcherClient::new(DispatcherCore::new(
            nonempty::NonEmpty::new(worker),
            Shutdown::default(),
            Vec::new(),
            None,
        ));
        let clone = client.clone();
        assert_eq!(client.shutdown().state(), crate::runtime::ShutdownState::Running);
        assert_eq!(clone.shutdown().state(), crate::runtime::ShutdownState::Running);
        client.stop(ShutdownCause::default());
        assert_eq!(client.shutdown().state(), crate::runtime::ShutdownState::Started);
        assert_eq!(clone.shutdown().state(), crate::runtime::ShutdownState::Started);
    }

    #[test]
    fn private_context_and_scheduler_relocation_preserve_clone_and_worker_bindings() {
        use crate::io::Io;
        use crate::runtime::worker::asynchronous::{SpawnCommand, command_channel};

        let threads = test_threads(2);
        let (first_tx, first_rx) = command_channel();
        let (second_tx, second_rx) = command_channel();
        let endpoints = nonempty::NonEmpty::from_vec(vec![
            worker_endpoint(
                first_tx,
                Waker::noop().clone(),
                threads[0].clone(),
                blocking_worker(Shutdown::default()),
            ),
            worker_endpoint(
                second_tx,
                Waker::noop().clone(),
                threads[1].clone(),
                blocking_worker(Shutdown::default()),
            ),
        ])
        .unwrap();
        let dispatcher = DispatcherClient::new(DispatcherCore::new(endpoints, Shutdown::default(), Vec::new(), None));
        let io = Io::new(arty_io_host::IoRuntime::new(Sink::noop()), dispatcher.clone(), threads[0].clone());
        let mut context = Context::new(dispatcher, tick::Clock::new_frozen(), io, threads[0].clone());
        let source = context.clone();
        assert!(std::ptr::eq(context.thread(), source.thread()));
        context.relocate(None, &threads[0]);
        assert!(std::ptr::eq(context.thread(), source.thread()));
        context.relocate(Some(&threads[0]), &threads[1]);
        assert_eq!(context.thread(), &threads[1]);
        assert_eq!(source.thread(), &threads[0]);
        assert!(!std::ptr::eq(context.thread(), source.thread()));
        assert!(format!("{:?}", context.io()).contains(&format!("thread: {:?}", threads[1])));

        let foreign = test_threads(1).remove(0);
        context.relocate(Some(&threads[1]), &foreign);
        assert_eq!(context.thread(), &threads[1]);
        drop(context.scheduler().spawn(async |_| 17));
        assert!(matches!(second_rx.spawn_receiver().try_recv().unwrap(), SpawnCommand { .. }));
        first_rx.spawn_receiver().try_recv().unwrap_err();
        drop(source.scheduler().spawn(async |_| 19));
        assert!(matches!(first_rx.spawn_receiver().try_recv().unwrap(), SpawnCommand { .. }));
        second_rx.spawn_receiver().try_recv().unwrap_err();

        let mut scheduler = source.scheduler().clone();
        scheduler.relocate(None, &threads[1]);
        scheduler.relocate(Some(&threads[1]), &foreign);
        drop(scheduler.spawn(async |_| 23));
        assert!(matches!(second_rx.spawn_receiver().try_recv().unwrap(), SpawnCommand { .. }));
        first_rx.spawn_receiver().try_recv().unwrap_err();
    }

    #[test]
    fn relocate_updates_task_placement() {
        // Create two workers and observe which one receives each task.
        let (worker0_tx, worker0_rx) = crate::runtime::worker::asynchronous::command_channel();
        let (worker1_tx, worker1_rx) = crate::runtime::worker::asynchronous::command_channel();
        let threads = test_threads(2);
        let blocking_worker = blocking_worker(Shutdown::default());

        let dispatcher = DispatcherCore::new(
            nonempty::NonEmpty::from_vec(vec![
                worker_endpoint(worker0_tx, Waker::noop().clone(), threads[0].clone(), Arc::clone(&blocking_worker)),
                worker_endpoint(worker1_tx, Waker::noop().clone(), threads[1].clone(), Arc::clone(&blocking_worker)),
            ])
            .unwrap(),
            Shutdown::default(),
            Vec::new(),
            None,
        );

        let mut scheduler = Scheduler::new(DispatcherClient::new(dispatcher), threads[0].clone());

        // Relocate to worker 1.
        scheduler.relocate(Some(&threads[0]), &threads[1]);

        // Spawn a task on worker 1, not worker 0.
        scheduler.spawn(async |_| {});

        // Worker 0 receives no task.
        assert!(
            worker0_rx.spawn_receiver().try_recv().is_err(),
            "task must not dispatch to the original worker after relocation"
        );
        // Worker 1 receives the task.
        assert!(
            worker1_rx.spawn_receiver().try_recv().is_ok(),
            "task must dispatch to the relocated worker"
        );
    }

    #[test]
    fn relocate_switches_blocking_worker() {
        let threads = test_threads(2);

        let source_worker = blocking_worker(Shutdown::default());
        let destination_shutdown = Shutdown::default();
        let destination_worker = blocking_worker(destination_shutdown.clone());
        destination_shutdown.begin(ShutdownCause::default());
        let (source_commands, _source_rx) = crate::runtime::worker::asynchronous::command_channel();
        let (destination_commands, _destination_rx) = crate::runtime::worker::asynchronous::command_channel();

        let dispatcher = DispatcherCore::new(
            nonempty::NonEmpty::from_vec(vec![
                worker_endpoint(
                    source_commands,
                    Waker::noop().clone(),
                    threads[0].clone(),
                    Arc::clone(&source_worker),
                ),
                worker_endpoint(
                    destination_commands,
                    Waker::noop().clone(),
                    threads[1].clone(),
                    Arc::clone(&destination_worker),
                ),
            ])
            .unwrap(),
            Shutdown::default(),
            Vec::new(),
            None,
        );

        let mut scheduler = Scheduler::new(DispatcherClient::new(dispatcher), threads[0].clone());

        let before = (
            Arc::ptr_eq(scheduler.blocking_worker(), &source_worker),
            Arc::ptr_eq(scheduler.blocking_worker(), &destination_worker),
        );

        scheduler.relocate(Some(&threads[0]), &threads[1]);

        let after = (
            Arc::ptr_eq(scheduler.blocking_worker(), &source_worker),
            Arc::ptr_eq(scheduler.blocking_worker(), &destination_worker),
        );

        assert_eq!((before, after), ((true, false), (false, true)));
    }

    #[test]
    fn relocating_client_methods_forward_to_the_selected_workers() {
        use crate::runtime::worker::asynchronous::command_channel;

        let _monitoring = crate::runtime::monitoring::TEST_LOCK.lock().unwrap();
        seismograph::recorder(seismograph::recorder::Configuration::default().runtime_tasks(seismograph::recorder::Policy::enabled()));
        let runtime = seismograph_runtime::Runtime::builder("relocating-client").build();
        let threads = test_threads(2);
        let (first_tx, first_rx) = command_channel();
        let (second_tx, second_rx) = command_channel();
        let blocking_worker = blocking_worker(Shutdown::default());
        let client = DispatcherClient::new(DispatcherCore::new(
            nonempty::NonEmpty::from_vec(vec![
                worker_endpoint(first_tx, Waker::noop().clone(), threads[0].clone(), Arc::clone(&blocking_worker)),
                worker_endpoint(second_tx, Waker::noop().clone(), threads[1].clone(), blocking_worker),
            ])
            .unwrap(),
            Shutdown::default(),
            Vec::new(),
            Some(crate::runtime::monitoring::Monitoring::from_runtime(runtime)),
        ));
        let identity = TaskIdentity::from_location(std::panic::Location::caller());

        let first = client.worker(threads[0].id()).unwrap();
        drop(client.spawn_at_worker_relocating(&first, |_| async {}, identity));
        first_rx.spawn_receiver().try_recv().unwrap();

        let second = client.worker(threads[1].id()).unwrap();
        drop(client.spawn_at_worker_relocating(&second, |_| async {}, identity));
        second_rx.spawn_receiver().try_recv().unwrap();
        seismograph::recorder(seismograph::recorder::Configuration::default());
    }

    #[derive(Clone)]
    struct TestIo;

    impl ThreadAware for TestIo {
        fn relocate(&mut self, _source: Option<&Thread>, _destination: &Thread) {}
    }

    impl IoContext for TestIo {
        type ContextOptions = ();
        type Driver = TestDriver;

        fn new((): Self::ContextOptions) -> Self {
            Self
        }

        fn driver(&mut self, _options: DriverOptions) -> Result<Self::Driver, DriverError> {
            Ok(TestDriver)
        }
    }

    struct TestDriver;

    impl Driver for TestDriver {
        fn waker(&self) -> Waker {
            Waker::noop().clone()
        }

        fn execute_cycle(&mut self, _cycle: &mut Cycle) -> Result<(), DriverError> {
            Ok(())
        }

        fn shutdown(self) -> Result<(), DriverError> {
            Ok(())
        }
    }

    fn io(registered: bool) -> crate::io::Io {
        let threads = test_threads(2);
        let (commands, command_rx) = crate::runtime::worker::asynchronous::command_channel();
        drop(command_rx);
        let worker = worker_endpoint(
            commands,
            Waker::noop().clone(),
            threads[0].clone(),
            blocking_worker(Shutdown::default()),
        );
        let dispatcher = DispatcherClient::new(DispatcherCore::new(
            nonempty::NonEmpty::new(worker),
            Shutdown::default(),
            Vec::new(),
            None,
        ));
        let thread = if registered { threads[0].clone() } else { threads[1].clone() };
        crate::io::Io::new(arty_io_host::IoRuntime::new(Sink::noop()), dispatcher, thread)
    }

    #[test]
    fn context_access_rejects_an_unregistered_worker() {
        assert!(io(false).context::<TestIo>(|| Ok(())).is_err());
    }

    #[test]
    fn context_access_rejects_a_closed_worker_channel() {
        assert!(io(true).context::<TestIo>(|| Ok(())).is_err());
    }
}
