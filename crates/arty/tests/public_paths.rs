// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Public runtime paths, auto traits, and construction signatures.

use std::error::Error as StdError;
use std::fmt::Debug;
use std::io;
use std::panic::{RefUnwindSafe, UnwindSafe};
use std::task::Waker;

use arty::runtime::hook::{self, Hook, HookFn, TaskPanic, TaskSpawn, WorkerRun};
use arty::runtime::policy::MonitorPolicy;
use arty::runtime::thread::{self, BlockingTask, Pool, Registry, RemoteRequest, RemoteTask, Worker};
use arty::runtime::{Error, Runtime, RuntimeBuilder, RuntimeControl, ShutdownCause, ThreadPool, Workers};
use arty::task::{Context, JoinError, JoinHandle, RuntimeScheduler, Scheduler};
use static_assertions::{assert_impl_all, assert_not_impl_any};
use thread_aware::{Thread, ThreadAware};

type StartResult = Result<(), thread::Error>;

assert_impl_all!(Runtime: Send, Sync, Debug);
assert_not_impl_any!(Runtime: ThreadAware);
assert_impl_all!(RuntimeBuilder: Debug);
assert_impl_all!(Context: Send, Sync, Clone, Debug, ThreadAware,
    AsRef<Scheduler>, AsRef<arty::time::Clock>);
assert_impl_all!(Scheduler: Send, Sync, Clone, Debug);
assert_not_impl_any!(Scheduler: UnwindSafe, RefUnwindSafe);
assert_impl_all!(JoinHandle<()>: Future, Send, UnwindSafe, RefUnwindSafe);
assert_impl_all!(JoinError: StdError, Send, Sync, Debug);
assert_impl_all!(ShutdownCause: Send, Sync, Clone, Debug, Eq);
assert_not_impl_any!(ShutdownCause: Copy);
assert_impl_all!(RuntimeControl: Send, Sync, Clone, Debug);
assert_not_impl_any!(RuntimeControl: ThreadAware, From<&'static Context>, From<&'static Runtime>);
assert_impl_all!(Registry: Send, Sync, Clone, Debug);
assert_not_impl_any!(Registry: ThreadAware, From<&'static Context>, From<&'static RuntimeControl>, From<&'static Runtime>);
assert_impl_all!(Workers: Send, Sync, Debug, Iterator, ExactSizeIterator, UnwindSafe, RefUnwindSafe);
assert_not_impl_any!(Workers: Clone);
assert_not_impl_any!(&'static Workers: IntoIterator);
assert_impl_all!(RuntimeScheduler: Send, Sync, Debug);
assert_not_impl_any!(RuntimeScheduler: Clone, ThreadAware);
assert_impl_all!(MonitorPolicy: Clone, Debug, Default);
assert_not_impl_any!(MonitorPolicy: Copy);
assert_impl_all!(TaskPanic: Debug, Hook);
assert_impl_all!(TaskSpawn: Debug, Hook);
assert_impl_all!(WorkerRun<'static>: Debug, Hook);
assert_impl_all!(HookFn<TaskPanic, ()>: Clone, Sync, ThreadAware);
assert_impl_all!(HookFn<TaskSpawn, ()>: Clone, Sync, ThreadAware);
assert_impl_all!(HookFn<WorkerRun<'static>, ()>: Clone, Sync, ThreadAware);
assert_not_impl_any!(TaskPanic: Clone, Copy, Send, Sync);
assert_not_impl_any!(TaskSpawn: Clone, Copy, Send, Sync);
assert_not_impl_any!(WorkerRun<'static>: Clone, Copy, Send, Sync);
assert_not_impl_any!(HookFn<TaskPanic, ()>: Copy);
assert_not_impl_any!(HookFn<TaskSpawn, ()>: Copy);
assert_not_impl_any!(HookFn<WorkerRun<'static>, ()>: Copy);
assert_impl_all!(ThreadPool: Debug, Default, Send, Sync, Pool, UnwindSafe, RefUnwindSafe);
assert_not_impl_any!(ThreadPool: Clone, Copy);
assert_impl_all!(Worker: Debug);
assert_not_impl_any!(Worker: Send, Sync);
assert_impl_all!(BlockingTask: Send, Debug);
assert_impl_all!(RemoteTask: Send, Debug);
assert_not_impl_any!(RemoteTask: Clone, Sync);
assert_impl_all!(RemoteRequest<'static>: Send, Sync, Debug);
assert_not_impl_any!(RemoteRequest<'static>: Clone, Copy);
assert_impl_all!(Error: StdError, Send, Sync, ThreadAware);
assert_not_impl_any!(Error: From<io::Error>, From<Box<dyn StdError + Send + Sync>>);
assert_impl_all!(hook::Error: StdError, Send, Sync, Debug, From<io::Error>, From<Error>);
assert_impl_all!(thread::Error: StdError, Send, Sync, Debug, From<io::Error>, From<Error>);

const _: fn(&'static str) -> hook::Error = hook::Error::new;
const _: fn(&'static str) -> thread::Error = thread::Error::new;
const _: fn() -> ThreadPool = ThreadPool::new;
const _: fn() -> ThreadPool = ThreadPool::per_processor;
const _: fn(ThreadPool, usize) -> ThreadPool = ThreadPool::async_workers;
const _: fn(ThreadPool, usize) -> ThreadPool = ThreadPool::max_blocking_threads;
const _: fn(ThreadPool, usize) -> ThreadPool = ThreadPool::stack_size;
const _: fn(RuntimeBuilder, ThreadPool) -> RuntimeBuilder = RuntimeBuilder::thread_pool;
const _: fn() -> MonitorPolicy = MonitorPolicy::auto;
const _: fn() -> MonitorPolicy = MonitorPolicy::enabled;
const _: fn() -> MonitorPolicy = MonitorPolicy::disabled;
const _: fn(&JoinError) -> Option<ShutdownCause> = JoinError::shutdown_cause;

const _: fn(&Runtime) -> &RuntimeScheduler = Runtime::scheduler;
const _: fn(Runtime) -> Result<(), Error> = Runtime::stop;
const _: fn(&Context) -> &RuntimeControl = Context::control;
const _: fn(&RuntimeControl) = RuntimeControl::shutdown;
const _: fn(&RuntimeControl) -> Workers = RuntimeControl::workers;
const _: fn(&Registry) -> Result<Worker, Error> = Registry::attach_worker;
const _: fn(&Runtime) -> &RuntimeControl = Runtime::control;
const _: fn(&ThreadPool, &Registry) -> StartResult = <ThreadPool as Pool>::start;
const _: fn(&ThreadPool, RemoteTask) = <ThreadPool as Pool>::submit_remote;
const _: fn(&ThreadPool, &RemoteRequest<'_>) -> Option<RemoteTask> = <ThreadPool as Pool>::request_remote;
const _: fn(&ThreadPool, BlockingTask) = <ThreadPool as Pool>::execute_blocking;
const _: fn(&Worker) -> &Context = Worker::context;
const _: fn(&Worker) -> &Waker = Worker::waker;
const _: for<'a> fn(&'a RemoteRequest<'static>) -> &'a Thread = RemoteRequest::thread;
const _: for<'a> fn(&'a RemoteRequest<'static>) -> &'a Waker = RemoteRequest::waker;
const _: fn(BlockingTask) = BlockingTask::run;
const _: fn(&BlockingTask) -> Option<&Thread> = BlockingTask::worker;
const _: fn(&Workers) -> usize = <Workers as ExactSizeIterator>::len;
fn assert_join_output<F: Future<Output = Result<u32, JoinError>>>() {}
const _: fn() = assert_join_output::<JoinHandle<u32>>;

#[test]
fn hook_error_preserves_io_error_as_its_source() {
    for error in [
        hook::Error::new(io::Error::new(io::ErrorKind::PermissionDenied, "hook failed")),
        hook::Error::from(io::Error::new(io::ErrorKind::PermissionDenied, "hook failed")),
    ] {
        // Contractual: Display produces a non-empty diagnostic message.
        assert!(!error.to_string().is_empty());

        let source = StdError::source(&error)
            .and_then(|source| source.downcast_ref::<io::Error>())
            .unwrap();
        assert_eq!(source.kind(), io::ErrorKind::PermissionDenied);
    }
}

#[test]
fn thread_error_preserves_io_error_as_its_source() {
    for error in [
        thread::Error::new(io::Error::new(io::ErrorKind::TimedOut, "thread failed")),
        thread::Error::from(io::Error::new(io::ErrorKind::TimedOut, "thread failed")),
    ] {
        // Contractual: Display produces a non-empty diagnostic message.
        assert!(!error.to_string().is_empty());

        let source = StdError::source(&error)
            .and_then(|source| source.downcast_ref::<io::Error>())
            .unwrap();
        assert_eq!(source.kind(), io::ErrorKind::TimedOut);
    }
}
