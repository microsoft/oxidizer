// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Allocation benchmark sampling one in 20 objects without backtraces.

mod workloads;

rallocator::rallocator!();

fn main() {
    seismograph::recorder(seismograph::recorder::Configuration::default().allocations(seismograph::recorder::Policy::enabled().event_sampling(seismograph::recorder::EventSampling::one_in(20).expect("20 is within the supported nonzero sampling range"))));
    workloads::run("rallocator_tracking_events_1_in_20");
}
