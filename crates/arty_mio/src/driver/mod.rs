// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Integrates Mio readiness polling with Arty's
//! [`Driver`](https://docs.rs/arty_io_core/latest/arty_io_core/trait.Driver.html) interface.
//!
//! Primary workers poll on the Arty thread. Secondary workers poll on a helper
//! thread and transfer bounded readiness batches to the Arty worker.

mod lifecycle;
mod poll_wake;
mod primary;
mod secondary;
#[cfg(test)]
mod tests;

pub(crate) use lifecycle::MioDriver;

/// Limits readiness events handled by one driver cycle.
///
/// This value balances event throughput against Arty executor responsiveness.
/// It is intentionally not part of the public contract.
const EVENT_DISPATCH_BUDGET: usize = 256;

/// Sizes the secondary helper's poll buffer and event queue.
const EVENT_CAPACITY: usize = 1_024;
