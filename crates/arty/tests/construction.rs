// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Runtime configuration and construction errors.

#![cfg(feature = "rt")]
#![cfg(not(miri))] // runtime builder and thread-naming tests are pure safe code covered natively and under cargo careful; other arty tests cover Miri.

use std::collections::HashSet;
use std::error::Error as StdError;
use std::thread;

use arty::core::Thread;
use arty::runtime::hook::TaskPanic;
use arty::runtime::{Runtime, ThreadPool};

fn worker_names(runtime: &Runtime) -> Vec<(String, String)> {
    runtime
        .scheduler()
        .block_on(async |cx| {
            let mut names = Vec::new();
            for worker in cx.control().workers() {
                let pair = cx
                    .scheduler()
                    .spawn_at(&worker, cx.scheduler().clone(), |scheduler| async move {
                        let async_name = thread::current()
                            .name()
                            .expect("Arty async worker threads always have names")
                            .to_owned();
                        let blocking_name = scheduler
                            .spawn_blocking(|| {
                                thread::current()
                                    .name()
                                    .expect("Arty blocking worker threads always have names")
                                    .to_owned()
                            })
                            .await
                            .expect("the runtime remains active while collecting blocking worker names");
                        (async_name, blocking_name)
                    })
                    .await
                    .expect("the runtime remains active while collecting async worker names");
                names.push(pair);
            }
            names
        })
        .expect("the runtime remains active while collecting worker names")
}

#[test]
fn default_worker_names_use_arty() {
    let runtime = Runtime::builder().thread_pool(ThreadPool::new().async_workers(2)).build().unwrap();

    assert_eq!(
        worker_names(&runtime),
        vec![
            ("arty-async-0".to_owned(), "arty-blocking-0".to_owned()),
            ("arty-async-1".to_owned(), "arty-blocking-0".to_owned()),
        ]
    );
    runtime.stop().unwrap();
}

#[test]
fn default_runtime_shares_blocking_pool() {
    let runtime = Runtime::builder().thread_pool(ThreadPool::new().async_workers(2)).build().unwrap();

    let names = worker_names(&runtime);
    assert_eq!(names[0].1, names[1].1);
    runtime.stop().unwrap();
}

#[test]
fn runtime_name_is_copied_and_replaces_the_previous_name() {
    let name = String::from("requests");
    let builder = Runtime::builder()
        .name("invalid\0name")
        .name(&name)
        .thread_pool(ThreadPool::new().async_workers(2).max_blocking_threads(1));
    drop(name);
    let runtime = builder.build().unwrap();

    assert_eq!(
        worker_names(&runtime),
        vec![
            ("requests-async-0".to_owned(), "requests-blocking-0".to_owned()),
            ("requests-async-1".to_owned(), "requests-blocking-0".to_owned()),
        ]
    );
    runtime.stop().unwrap();
}

#[test]
fn runtime_names_are_independent() {
    let first = Runtime::builder().name(String::from("first")).build().unwrap();
    let second = Runtime::builder().name("second").build().unwrap();

    assert_eq!(
        worker_names(&first),
        vec![("first-async-0".to_owned(), "first-blocking-0".to_owned())]
    );
    assert_eq!(
        worker_names(&second),
        vec![("second-async-0".to_owned(), "second-blocking-0".to_owned())]
    );
    first.stop().unwrap();
    second.stop().unwrap();
}

#[test]
fn empty_runtime_name_is_accepted() {
    let runtime = Runtime::builder().name("").build().unwrap();

    assert_eq!(worker_names(&runtime), vec![("-async-0".to_owned(), "-blocking-0".to_owned())]);
    runtime.stop().unwrap();
}

#[test]
fn null_in_runtime_name_is_rejected_when_built() {
    let error = Runtime::builder().name("invalid\0name").build().unwrap_err();

    assert_eq!(error.to_string(), "runtime name must not contain a null character");
    assert!(error.source().is_some());
}

#[test]
fn default_runtime_construction_uses_one_worker() {
    for runtime in [
        Runtime::builder().build().unwrap(),
        Runtime::builder().thread_pool(ThreadPool::new()).build().unwrap(),
    ] {
        runtime
            .scheduler()
            .block_on(async |cx| {
                assert_eq!(cx.control().workers().len(), 1);
                let workers: Vec<_> = cx.control().workers().collect();
                assert_eq!(workers, vec![cx.thread().clone()]);
            })
            .unwrap();
        runtime.stop().unwrap();
    }
}

#[test]
fn worker_iteration_returns_owned_worker_identities() {
    let runtime = Runtime::builder().thread_pool(ThreadPool::new().async_workers(2)).build().unwrap();
    let workers: [Thread; 2] = runtime
        .scheduler()
        .block_on(async |cx| {
            let mut workers = cx.control().workers();
            assert_eq!(workers.len(), 2);
            assert_eq!(workers.size_hint(), (2, Some(2)));
            let first = workers.next().unwrap();
            assert_eq!(workers.len(), 1);
            assert_eq!(workers.size_hint(), (1, Some(1)));
            assert_eq!(cx.control().workers().len(), 2);
            let last = workers.next().unwrap();
            assert_eq!(workers.len(), 0);
            assert_eq!(workers.size_hint(), (0, Some(0)));
            assert!(workers.next().is_none());
            assert_ne!(first.id(), last.id());
            let repeated: HashSet<_> = cx.control().workers().collect();
            assert_eq!(repeated, [first.clone(), last.clone()].into_iter().collect());
            [first, last]
        })
        .unwrap();

    for worker in &workers {
        let actual = runtime
            .scheduler()
            .block_on(async |cx| {
                cx.scheduler()
                    .spawn_at(worker, (), |()| async { thread::current().id() })
                    .await
                    .unwrap()
            })
            .unwrap();
        assert_eq!(actual, worker.id());
    }
    runtime.stop().unwrap();
}

#[test]
fn worker_snapshot_outlives_control_and_runtime() {
    let runtime = Runtime::builder().thread_pool(ThreadPool::new().async_workers(1)).build().unwrap();
    let (control, expected) = runtime
        .scheduler()
        .block_on(async |cx| (cx.control().clone(), cx.thread().clone()))
        .unwrap();
    let mut workers = control.workers();
    drop(control);
    runtime.stop().unwrap();

    assert_eq!(workers.len(), 1);
    assert_eq!(workers.next(), Some(expected));
    assert_eq!(workers.len(), 0);
    assert!(workers.next().is_none());
    assert_eq!(workers.size_hint(), (0, Some(0)));
}

#[test]
fn explicit_panic_policies_preserve_runtime_construction() {
    for builder in [
        Runtime::builder()
            .thread_pool(ThreadPool::new().async_workers(1))
            .on(TaskPanic::shutdown()),
        Runtime::builder()
            .thread_pool(ThreadPool::new().async_workers(1))
            .on(TaskPanic::ignore()),
    ] {
        let runtime = builder.build().unwrap();

        assert_eq!(runtime.scheduler().block_on(async |_| 42).unwrap(), 42);
        runtime.stop().unwrap();
    }
}

#[test]
fn zero_async_workers_build_a_runtime_that_cancels_placed_tasks() {
    let runtime = Runtime::builder().thread_pool(ThreadPool::new().async_workers(0)).build().unwrap();

    assert_eq!(runtime.control().workers().len(), 0);
    let error = futures::executor::block_on(runtime.scheduler().spawn_anywhere((), |_, ()| async {})).unwrap_err();
    assert!(error.is_cancelled());
    runtime.stop().unwrap();
}
