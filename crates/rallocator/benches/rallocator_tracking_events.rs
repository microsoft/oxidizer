// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Allocation benchmark with event recording but without backtraces.

mod workloads;

rallocator::rallocator!();

fn main() {
    seismograph::recorder(seismograph::recorder::Configuration::default().allocations(seismograph::recorder::Policy::enabled()));
    workloads::run("rallocator_tracking_events");
}
