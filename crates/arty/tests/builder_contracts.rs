// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Builder configuration through running workers.

#![cfg(feature = "rt")]

mod support;

use std::time::Duration;

use arty::runtime::hook::TaskPanic;
use arty::runtime::{Runtime, ThreadPool};
use support::JoinHandleExt as _;
use tick::ClockControl;

#[test]
fn validation_checks_the_base_name() {
    Runtime::builder().name("requests").build().unwrap().stop().unwrap();
    assert_eq!(
        Runtime::builder().name("invalid\0name").build().unwrap_err().to_string(),
        "runtime name must not contain a null character"
    );
}

#[test]
fn custom_clock_ok() {
    let clock_control = ClockControl::new();
    let runtime = Runtime::builder().clock(clock_control.clone()).build().unwrap();
    let clock = runtime.scheduler().block_on(async |cx| cx.clock().clone()).unwrap();
    let now = clock.system_time();

    clock_control.advance(Duration::from_secs(1));

    assert_eq!(clock.system_time().duration_since(now).unwrap(), Duration::from_secs(1));
    runtime.stop().unwrap();
}

#[test]
fn a_later_worker_count_replaces_an_earlier_one() {
    let runtime = Runtime::builder()
        .thread_pool(ThreadPool::new().async_workers(2))
        .thread_pool(ThreadPool::new().async_workers(1))
        .build()
        .unwrap();

    assert_eq!(runtime.scheduler().block_on(async |cx| cx.control().workers().len()).unwrap(), 1);
    runtime.stop().unwrap();
}

#[test]
fn default_policy_starts_shutdown() {
    let runtime = Runtime::builder().build().unwrap();
    let scheduler = runtime.scheduler().block_on(async |cx| cx.scheduler().clone()).unwrap();

    assert!(scheduler.spawn(async |_| panic!("default policy")).join().unwrap_err().is_panic());
    assert!(scheduler.spawn(async |_| ()).join().unwrap_err().is_shutdown());
    assert!(runtime.stop().is_err());
}

#[test]
fn ignore_policy_keeps_the_runtime_running() {
    let runtime = Runtime::builder().on(TaskPanic::ignore()).build().unwrap();
    let scheduler = runtime.scheduler().block_on(async |cx| cx.scheduler().clone()).unwrap();

    assert!(scheduler.spawn(async |_| panic!("ignore policy")).join().unwrap_err().is_panic());
    assert_eq!(scheduler.spawn(async |_| 42).join().unwrap(), 42);
    runtime.stop().unwrap();
}

#[test]
fn panic_hook_replaces_the_default() {
    let runtime = Runtime::builder()
        .on(TaskPanic::shutdown())
        .on(TaskPanic::ignore())
        .build()
        .unwrap();
    let scheduler = runtime.scheduler().block_on(async |cx| cx.scheduler().clone()).unwrap();

    assert!(
        scheduler
            .spawn(async |_| panic!("replacement policy"))
            .join()
            .unwrap_err()
            .is_panic()
    );
    assert_eq!(scheduler.spawn(async |_| 42).join().unwrap(), 42);
    runtime.stop().unwrap();
}

#[test]
fn build_and_stop_inside_futures_executor() {
    futures::executor::block_on(async {
        let runtime = Runtime::builder().thread_pool(ThreadPool::new().async_workers(1)).build().unwrap();

        let (value, scheduler) = runtime
            .scheduler()
            .spawn_anywhere((), |cx, ()| async move { (42, cx.scheduler().clone()) })
            .await
            .unwrap();
        assert_eq!(value, 42);

        runtime.stop().unwrap();
        assert!(scheduler.spawn(async |_| ()).await.unwrap_err().is_shutdown());
    });
}
