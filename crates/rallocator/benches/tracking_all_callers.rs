// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Allocation benchmark with active caller tracking.

mod workloads;

rallocator::rallocator!();

fn main() {
    seismograph::recorder(seismograph::recorder::Configuration::default().allocations(seismograph::recorder::Policy::enabled().capture_backtraces(true)));
    workloads::run("tracking_all_callers");
}
