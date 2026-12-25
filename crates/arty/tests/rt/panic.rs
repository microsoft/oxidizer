// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Runtime panic policies and shutdown scenarios.

#![cfg(test)]

#[cfg(not(miri))]
// high-level panic policy/diagnostic suites are covered natively and under cargo careful; core waker/storage/race panic modules remain under Miri.
mod abandoned;
mod abandoned_panics;
#[cfg(not(miri))]
mod abandoned_payload_drop;
#[cfg(not(miri))]
mod blocking_shutdown;
mod borrowed_wakers;
mod cancellation;
#[cfg(not(miri))]
mod completion;
#[cfg(not(miri))]
mod factory_disposal;
#[cfg(not(miri))]
mod join_notifications;
#[cfg(not(miri))]
mod owner_drop;
#[cfg(not(miri))]
mod payload_chain;
#[cfg(not(miri))]
mod policy;
mod rejected_borrowing;
#[cfg(not(miri))]
mod relocation;
mod scoped;
mod self_wake;
#[cfg(not(miri))]
mod shutdown_timer;
mod stop_race;
mod waker_lifetimes;
