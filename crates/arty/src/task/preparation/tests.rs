// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use std::error::Error as _;
use std::panic::{AssertUnwindSafe, catch_unwind, panic_any};
use std::pin::pin;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::task::{Context as PollContext, Poll, Wake, Waker};

use arty_executor::{CycleOutcome, Executor};
use futures::executor::block_on;

use super::*;
use crate::runtime::{Runtime, Shutdown, ThreadPool};
use crate::task::JoinHandle;
use crate::task::handle::JoinHandlePool;

fn test_context() -> (Runtime, Context) {
    let runtime = Runtime::builder().thread_pool(ThreadPool::new().async_workers(1)).build().unwrap();
    let cx = runtime.scheduler().block_on(async |cx| cx).unwrap();
    (runtime, cx)
}

fn prepare_remote_for_test<FF, F>(result_pool: &JoinHandlePool, future_factory: FF) -> (RemoteFutureFactory, JoinHandle<F::Output>)
where
    FF: FnOnce(&Context) -> F + Send + 'static,
    F: Future + 'static,
    F::Output: Send + 'static,
{
    let identity = seismograph_runtime::TaskIdentity::from_location(std::panic::Location::caller());
    let (handle, result_tx) = result_pool.handle();
    let factory = RemoteFutureFactory::new(move |cx, tasks| {
        register_factory(tasks, cx, identity, None, None, (future_factory, result_tx));
    });
    (factory, handle)
}

#[test]
fn remote_factory_defers_future_creation_until_registration() {
    let future = || async {
        // Retain an Rc across await so the factory-produced future remains non-Send.
        let value = Rc::new(42);
        std::future::ready(()).await;
        *value
    };

    let invoked = Arc::new(AtomicBool::new(false));
    let factory_invoked = Arc::clone(&invoked);
    let result_pool = JoinHandlePool::new(Shutdown::default());
    let (factory, handle) = prepare_remote_for_test(&result_pool, move |_| {
        // This test polls and observes the factory on one thread; no synchronization is needed.
        factory_invoked.store(true, Ordering::Relaxed);
        future()
    });

    let mut executor = Executor::builder().owner_waker(Waker::noop().clone()).build();
    let (_runtime, cx) = test_context();
    let before_registration = invoked.load(Ordering::Relaxed);
    factory.register(&cx, &executor.tasks());
    let after_registration = invoked.load(Ordering::Relaxed);
    run_to_completion(&mut executor);
    let result = block_on(handle).unwrap();

    assert_eq!((before_registration, after_registration, result), (false, true, 42),);
}

/// Drives the executor until it reports that no further progress can be made.
fn run_to_completion(executor: &mut Executor) {
    while matches!(executor.execute_cycle(), CycleOutcome::Continue) {}
}

#[derive(Default)]
struct PanicWake(AtomicBool);

impl Wake for PanicWake {
    fn wake(self: Arc<Self>) {
        self.0.store(true, Ordering::Release);
        panic!("join receiver notification");
    }
}

#[test]
fn blocking_task_delivers_its_result() {
    let result_pool = JoinHandlePool::new(Shutdown::default());
    let (task, handle) = prepare_blocking(&result_pool, || 42, None);
    task();

    assert_eq!(block_on(handle).unwrap(), 42);
    assert!(result_pool.shutdown().cause().is_none());
}

#[test]
fn blocking_panic_is_delivered_to_joiner() {
    let result_pool = JoinHandlePool::new(Shutdown::default());
    let (task, handle) = prepare_blocking(&result_pool, || panic!("blocking task"), None);
    task();

    assert!(block_on(handle).unwrap_err().is_panic());
    assert!(result_pool.shutdown().cause().is_none());
}

#[test]
fn remote_factory_panic_is_delivered_to_joiner() {
    #[derive(Debug, PartialEq)]
    struct Payload(u32);

    let result_pool = JoinHandlePool::new(Shutdown::default());
    let (factory, handle) = prepare_remote_for_test(&result_pool, |_| -> std::future::Ready<()> { panic_any(Payload(42)) });
    let mut executor = Executor::builder().owner_waker(Waker::noop().clone()).build();
    let (_runtime, cx) = test_context();
    factory.register(&cx, &executor.tasks());
    run_to_completion(&mut executor);
    assert!(cx.dispatcher().shutdown().cause().is_some());
    assert!(result_pool.shutdown().cause().is_some());
    assert!(block_on(handle).unwrap_err().is_panic());
}

#[test]
fn register_factory_runs_attached_task_observers() {
    use std::sync::atomic::AtomicUsize;

    use thread_aware::{Thread, ThreadAware};

    use crate::runtime::hook::{TaskObserver, TaskSpawn};

    struct CountingObserver(Arc<AtomicUsize>);

    impl ThreadAware for CountingObserver {
        fn relocate(&mut self, _source: Option<&Thread>, _destination: &Thread) {}
    }

    impl TaskObserver for CountingObserver {
        fn poll_start(&mut self) {
            self.0.fetch_add(1, Ordering::Relaxed);
        }

        fn poll_end(&mut self, _outcome: Poll<()>) {
            self.0.fetch_add(1, Ordering::Relaxed);
        }
    }

    let calls = Arc::new(AtomicUsize::new(0));
    let identity = seismograph_runtime::TaskIdentity::from_location(std::panic::Location::caller());
    let mut event = TaskSpawn::new(None, identity);
    event.observe(CountingObserver(Arc::clone(&calls)));
    let observers = event.into_observers();

    let result_pool = JoinHandlePool::new(Shutdown::default());
    let (handle, result_tx) = result_pool.handle();
    let mut executor = Executor::builder().owner_waker(Waker::noop().clone()).build();
    let (_runtime, cx) = test_context();
    register_factory(
        &executor.tasks(),
        &cx,
        identity,
        None,
        observers,
        (|_: &Context| std::future::ready(7_u8), result_tx),
    );
    run_to_completion(&mut executor);

    assert_eq!(block_on(handle).unwrap(), 7);
    assert_eq!(calls.load(Ordering::Relaxed), 2);
}

#[test]
fn discarded_preparation_reports_the_shutdown_cause() {
    let shutdown = Shutdown::default();
    shutdown.begin(arty_executor::ShutdownError::new(std::io::Error::other("blocking shutdown")).into());
    let result_pool = JoinHandlePool::new(shutdown);
    let (task, handle) = prepare_blocking(&result_pool, || 42, None);
    drop(task);
    let mut handle = pin!(handle);
    let mut context = PollContext::from_waker(Waker::noop());

    let Poll::Ready(Err(error)) = handle.as_mut().poll(&mut context) else {
        panic!("discarded work must report shutdown");
    };
    assert!(error.is_shutdown());
    assert!(error.source().is_some());
}

#[test]
fn discarded_remote_factory_reports_the_shutdown_cause() {
    let shutdown = Shutdown::default();
    shutdown.begin(arty_executor::ShutdownError::new(std::io::Error::other("queued shutdown")).into());
    let result_pool = JoinHandlePool::new(shutdown);
    let (factory, handle) = prepare_remote_for_test(&result_pool, |_| async { 42 });

    drop(factory);

    let error = block_on(handle).unwrap_err();
    assert!(error.is_shutdown());
    assert!(error.source().is_some());
}

#[test]
fn discarded_blocking_task_contains_body_destructor_panic() {
    struct PanicOnDrop;

    impl Drop for PanicOnDrop {
        fn drop(&mut self) {
            panic!("discarded blocking capture");
        }
    }

    let capture = PanicOnDrop;
    let result_pool = JoinHandlePool::new(Shutdown::default());
    let (task, handle) = prepare_blocking(&result_pool, move || drop(capture), None);
    catch_unwind(AssertUnwindSafe(|| drop(task))).unwrap();
    assert!(block_on(handle).unwrap_err().is_cancelled());
}

#[test]
fn discarded_blocking_task_contains_join_waker_panic() {
    let result_pool = JoinHandlePool::new(Shutdown::default());
    let (task, handle) = prepare_blocking(&result_pool, || 42, None);
    let mut handle = pin!(handle);
    let wake = Arc::new(PanicWake::default());
    let waker = Waker::from(Arc::clone(&wake));
    assert!(handle.as_mut().poll(&mut PollContext::from_waker(&waker)).is_pending());

    catch_unwind(AssertUnwindSafe(|| drop(task))).unwrap();

    let Poll::Ready(Err(error)) = handle.as_mut().poll(&mut PollContext::from_waker(Waker::noop())) else {
        panic!("discarded blocking work must report cancellation");
    };
    assert!(error.is_cancelled());
    assert!(wake.0.load(Ordering::Acquire));
}

#[test]
fn discarded_remote_factory_contains_join_waker_panic() {
    let result_pool = JoinHandlePool::new(Shutdown::default());
    let (factory, handle) = prepare_remote_for_test(&result_pool, |_| async { 42 });
    let mut handle = pin!(handle);
    let wake = Arc::new(PanicWake::default());
    let waker = Waker::from(Arc::clone(&wake));
    assert!(handle.as_mut().poll(&mut PollContext::from_waker(&waker)).is_pending());

    catch_unwind(AssertUnwindSafe(|| drop(factory))).unwrap();

    let Poll::Ready(Err(error)) = handle.as_mut().poll(&mut PollContext::from_waker(Waker::noop())) else {
        panic!("a discarded remote factory must report cancellation");
    };
    assert!(error.is_cancelled());
    assert!(wake.0.load(Ordering::Acquire));
}
