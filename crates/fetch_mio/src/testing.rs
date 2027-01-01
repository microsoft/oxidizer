// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use std::task::Waker;
use std::thread::current;

use arty_io_core::{DriverOptions, DriverRole, IoContext};
use arty_mio::{MioContext, MioOptions};
use thread_aware::ThreadBuilder;

/// Creates a Mio context and its manually controlled primary driver.
#[must_use]
pub(crate) fn manual_driver() -> (MioContext, <MioContext as IoContext>::Driver) {
    let mut context = MioContext::new(MioOptions::default());
    let worker = ThreadBuilder::default().build(current().id());
    let driver = context
        .driver(DriverOptions::new(worker, Waker::noop().clone(), DriverRole::Primary))
        .expect("the new Mio context can create its first primary driver");
    (context, driver)
}
