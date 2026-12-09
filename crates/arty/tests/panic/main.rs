// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Root-task panics propagate through the runtime test entry point.

#![cfg(feature = "rt")]
#![cfg(test)]

#[path = "../panic_support/mod.rs"]
mod runtime_support;
#[path = "../support/mod.rs"]
mod support;

#[cfg(not(miri))]
// high-level panic policy/diagnostic suites are covered natively and under cargo careful; core waker/storage/race panic modules remain under Miri.
mod abandoned;
mod abandoned_panics;
#[cfg(not(miri))]
mod abandoned_payload_drop;
#[cfg(not(miri))]
mod blocking_shutdown;
mod borrowed_wakers;
#[cfg(not(miri))]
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
#[cfg(not(miri))]
mod rejected_borrowing;
#[cfg(not(miri))]
mod relocation;
#[cfg(not(miri))]
mod scoped;
mod self_wake;
#[cfg(not(miri))]
mod shutdown_timer;
mod stop_race;
mod waker_lifetimes;

#[cfg(feature = "macros")]
use arty::task::Context;
#[cfg(feature = "macros")]
use arty::test;

// The macro boundary preserves root-task panic payloads, unlike ordinary task joins.
#[cfg(feature = "macros")]
#[test]
#[should_panic(expected = "this is a panic and we expect it to be visible in the test output")]
async fn main(cx: Context) {
    assert_eq!(cx.scheduler().spawn(async |_| 42).await.unwrap(), 42);
    panic!("this is a panic and we expect it to be visible in the test output");
}
