// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

#[cfg(test)]
use std::task::Waker;
#[cfg(test)]
use std::thread::current;

#[cfg(test)]
use arty_io_core::{DriverOptions, DriverRole, IoContext};
#[cfg(test)]
use arty_mio::{MioContext, MioOptions};
#[cfg(test)]
use thread_aware::ThreadBuilder;

/// Creates a Mio context and its manually controlled primary driver.
#[must_use]
#[cfg(test)]
pub fn manual_driver() -> (MioContext, <MioContext as IoContext>::Driver) {
    let mut context = MioContext::new(MioOptions::default());
    let worker = ThreadBuilder::default().build(current().id());
    let driver = context
        .driver(DriverOptions::new(worker, Waker::noop().clone(), DriverRole::Primary))
        .expect("the new Mio context can create its first primary driver");
    (context, driver)
}

/// Supplies a private symbol for harness-free benchmark linting.
#[cfg(not(test))]
pub fn manual_driver() {}
