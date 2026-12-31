// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Controlled-clock runtime behavior contracts.

#![cfg(not(miri))]

use std::time::Duration;

use arty::runtime::{Runtime, ThreadPool};
use arty::time::ClockControl;

#[test]
fn configured_clock_control_remains_the_worker_time_source() {
    let control = ClockControl::new();
    let runtime = Runtime::builder()
        .thread_pool(ThreadPool::new().async_workers(1))
        .clock(control.clone())
        .build()
        .unwrap();
    let before = runtime.scheduler().block_on(async |cx| cx.clock().system_time()).unwrap();
    control.advance(Duration::from_secs(1));
    let after = runtime.scheduler().block_on(async |cx| cx.clock().system_time()).unwrap();
    assert_eq!(after.duration_since(before).unwrap(), Duration::from_secs(1));
    runtime.stop().unwrap();
}
