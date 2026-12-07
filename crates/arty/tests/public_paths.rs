// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Public runtime paths, auto traits, and construction signatures.

#![cfg(feature = "rt")]

use std::error::Error as StdError;
use std::fmt::Debug;
use std::io;
use std::panic::{RefUnwindSafe, UnwindSafe};
use std::task::Waker;

use arty::runtime::hook::{Hook, HookFn, TaskPanic, TaskSpawn, WorkerRun};
use arty::runtime::policy::MonitorPolicy;
use arty::runtime::threads::{BlockingTask, Pool, RemoteTask, ThreadError, ThreadRegistry, WorkRequest, Worker};
use arty::runtime::{Error, Runtime, RuntimeBuilder, RuntimeControl, ShutdownCause, ThreadPool, Workers};
use arty::task::{Context, JoinError, JoinHandle, RuntimeScheduler, Scheduler};
use static_assertions::{assert_impl_all, assert_not_impl_any};
use thread_aware::{Thread, ThreadAware};

type StartResult = Result<(), ThreadError>;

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
assert_impl_all!(ThreadRegistry: Send, Sync, Clone, Debug);
assert_not_impl_any!(ThreadRegistry: ThreadAware, From<&'static Context>, From<&'static RuntimeControl>, From<&'static Runtime>);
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
assert_impl_all!(WorkRequest<'static>: Send, Sync, Debug);
assert_not_impl_any!(WorkRequest<'static>: Clone, Copy);
assert_impl_all!(Error: StdError, Send, Sync);
assert_not_impl_any!(Error: From<io::Error>, From<Box<dyn StdError + Send + Sync>>);
assert_impl_all!(ThreadError: StdError, Send, Sync, Debug, From<io::Error>, From<Error>);

const _: fn(&'static str) -> ThreadError = ThreadError::new;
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
const _: fn(&ThreadRegistry) -> Result<Worker, Error> = ThreadRegistry::attach_worker;
const _: fn(&Runtime) -> &RuntimeControl = Runtime::control;
const _: fn(&ThreadPool, &ThreadRegistry) -> StartResult = <ThreadPool as Pool>::start;
const _: fn(&ThreadPool, RemoteTask) = <ThreadPool as Pool>::submit_remote;
const _: fn(&ThreadPool, &WorkRequest<'_>) -> Option<RemoteTask> = <ThreadPool as Pool>::request_remote;
const _: fn(&ThreadPool, BlockingTask) = <ThreadPool as Pool>::execute_blocking;
const _: fn(&Worker) -> &Context = Worker::context;
const _: fn(&Worker) -> &Waker = Worker::waker;
const _: for<'a> fn(&'a WorkRequest<'static>) -> &'a Thread = WorkRequest::thread;
const _: for<'a> fn(&'a WorkRequest<'static>) -> &'a Waker = WorkRequest::waker;
const _: fn(BlockingTask) = BlockingTask::run;
const _: fn(&BlockingTask) -> Option<&Thread> = BlockingTask::worker;
const _: fn(&Workers) -> usize = <Workers as ExactSizeIterator>::len;
fn assert_join_output<F: Future<Output = Result<u32, JoinError>>>() {}
const _: fn() = assert_join_output::<JoinHandle<u32>>;
