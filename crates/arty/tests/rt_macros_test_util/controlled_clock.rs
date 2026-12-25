// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Controlled-clock runtime compatibility contracts.

#![cfg(not(miri))]

use std::future::pending;
use std::time::Duration;

use arty::task::Context;
use tick::{ClockControl, FutureExt};

#[arty::test]
async fn controlled_clock_auto_advance_does_not_require_io(cx: Context, control: ClockControl) {
    let _control = control.auto_advance_timers(true);
    let watch = cx.clock().stopwatch();
    cx.clock().delay(Duration::from_secs(5)).await;
    assert!(watch.elapsed() >= Duration::from_secs(5));
    assert!(pending::<()>().timeout(cx.clock(), Duration::from_secs(1)).await.is_err());
}
