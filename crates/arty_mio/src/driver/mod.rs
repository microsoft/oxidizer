// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

mod lifecycle;
mod poll_wake;
mod primary;
mod secondary;
#[cfg(test)]
mod tests;

pub use lifecycle::MioDriver;

/// Limits each driver dispatch pass to keep worker control responsive under load.
///
/// The value is an unmeasured balance between dispatch throughput and executor
/// responsiveness. Primary polling also uses this budget because the Windows
/// implementation of `mio::Poll::poll` clears the full `Events` buffer on each
/// poll. Matching the buffer to the dispatch limit avoids clearing unused slots
/// when a sparse wake interrupts a primary worker.
const EVENT_DISPATCH_BUDGET: usize = 256;

/// Sizes the native poll and event queue used by the secondary helper thread.
///
/// This unmeasured throughput value lets the dedicated helper amortize native
/// poll calls and cross-thread queue transfers across readiness bursts.
const EVENT_CAPACITY: usize = 1_024;
