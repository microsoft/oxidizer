// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Implements the Arty [`Driver`](https://docs.rs/arty_io_core/latest/arty_io_core/trait.Driver.html) integration for Mio.
//!
//! The `lifecycle` module owns the role-neutral [`MioDriver`] orchestration,
//! telemetry, and unwind-safe shutdown cleanup. The `primary` module polls
//! directly on the worker thread for [`DriverRole::Primary`](https://docs.rs/arty_io_core/latest/arty_io_core/enum.DriverRole.html#variant.Primary).
//! The `secondary` module uses a helper thread and explicit backpressure for
//! [`DriverRole::Secondary`](https://docs.rs/arty_io_core/latest/arty_io_core/enum.DriverRole.html#variant.Secondary). The
//! `poll_wake` module adapts [`std::task::Wake`] to a [`mio::Waker`](https://docs.rs/mio/latest/mio/struct.Waker.html).
//!
//! This module exposes `MioDriver` to the crate. All items remain crate- or
//! module-internal.
//!
//! Ref: `docs/implementation.md`, "Driver roles, bounded dispatch, and
//! backpressure".

mod lifecycle;
mod poll_wake;
mod primary;
mod secondary;
#[cfg(test)]
mod tests;

pub(crate) use lifecycle::MioDriver;

/// Limits the readiness events dispatched in one driver cycle.
///
/// The driver returns control to the Arty executor at this bound. The value is
/// an unmeasured balance between dispatch throughput and executor
/// responsiveness. It also sizes the primary driver's [`mio::Events`](https://docs.rs/mio/latest/mio/event/struct.Events.html) buffer:
/// one successful [`mio::Poll::poll`](https://docs.rs/mio/latest/mio/struct.Poll.html#method.poll) then fits in one dispatch pass. On
/// Windows, Mio clears the entire `Events` buffer on each poll, so matching the
/// buffer to the dispatch limit avoids clearing unused slots after a sparse
/// wake.
///
/// Ref: `docs/implementation.md`, "Driver roles, bounded dispatch, and
/// backpressure".
const EVENT_DISPATCH_BUDGET: usize = 256;

/// Sizes the secondary helper's native poll buffer and shared event queue.
///
/// The value is an unmeasured throughput choice. It lets the helper amortize
/// OS poll calls and cross-thread queue transfers across larger readiness
/// bursts. The Arty worker drains the queue in [`EVENT_DISPATCH_BUDGET`]
/// batches.
///
/// Ref: `docs/implementation.md`, "Driver roles, bounded dispatch, and
/// backpressure".
///
/// See also [`mio::Events`](https://docs.rs/mio/latest/mio/event/struct.Events.html).
const EVENT_CAPACITY: usize = 1_024;
