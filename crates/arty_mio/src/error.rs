// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Defines public registration errors and internal driver failure types.
//!
//! The aggregate errors in this module retain the first relevant cause while
//! their wrapper types carry worker-lifecycle, secondary-startup, and
//! deregistration failures through the driver. See `docs/design.md`, "Shutdown
//! and closure" and "Driver failures and telemetry", and
//! `docs/implementation.md`, "First-cause failure retention and telemetry
//! deduplication".

use std::any::type_name;
use std::error::Error as _;
use std::{fmt, io};

use ohno::ErrorExt as _;

/// An opaque error returned when Mio source registration fails.
///
/// [`MioContext::register`](crate::MioContext::register) returns this error for
/// an unattached context, a closed driver, exhausted token space, or a native
/// Mio registration failure. It implements [`std::error::Error`], exposes its
/// retained cause through [`std::error::Error::source`], and supports
/// human-readable text through [`std::fmt::Display`].
///
/// This type does not promise [`UnwindSafe`](std::panic::UnwindSafe) or
/// [`RefUnwindSafe`](std::panic::RefUnwindSafe), because that property depends on
/// the retained cause.
#[ohno::error]
#[no_debug]
#[from(ContextNotAttached)]
#[from(TokenSpaceExhausted)]
#[from(DriverClosed)]
#[from(DriverClosedDuringRegistration)]
#[from(SourceRegistrationFailed)]
pub struct RegisterError;

impl fmt::Debug for RegisterError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct(type_name::<Self>())
            .field("has_source", &self.source().is_some())
            .field("has_backtrace", &self.has_backtrace())
            .finish()
    }
}

/// Indicates that driver shutdown has closed a registration.
///
/// Fresh [`Registered::source`](crate::Registered::source) and
/// [`Registered::source_mut`](crate::Registered::source_mut) calls return this
/// error once the registration is closed. A borrow acquired earlier remains
/// valid for its Rust lifetime.
///
/// [`Registered::poll_read_ready`](crate::Registered::poll_read_ready) and
/// [`Registered::poll_write_ready`](crate::Registered::poll_write_ready) return
/// this error when no pre-closure readiness hint remains. At most one hint per
/// direction can be consumed before closure.
///
/// This type implements [`UnwindSafe`](std::panic::UnwindSafe) and
/// [`RefUnwindSafe`](std::panic::RefUnwindSafe).
#[ohno::error]
#[display("the Arty Mio registration is closed")]
pub struct RegistrationClosed;

// Closure retains no source whose state could become visible to an unwind
// boundary.
impl std::panic::UnwindSafe for RegistrationClosed {}
impl std::panic::RefUnwindSafe for RegistrationClosed {}

/// Marks an unattached context failure before conversion to `RegisterError`.
///
/// See `docs/implementation.md`, "Worker lookup and attachment".
#[ohno::error]
#[display("the Arty Mio context is not attached to a worker driver")]
pub(crate) struct ContextNotAttached;

/// Marks exhaustion of the monotonic worker token space.
///
/// Deregistration never recycles an issued token. See
/// `docs/implementation.md`, "Monotonic tokens and decoupled ownership".
#[ohno::error]
#[display("the Arty Mio token space is exhausted")]
pub(crate) struct TokenSpaceExhausted;

/// Marks registration rejection after driver admission has closed.
///
/// See `docs/implementation.md`, "Registration transaction and rollback".
#[ohno::error]
#[display("the Arty Mio driver is closed")]
pub(crate) struct DriverClosed;

/// Marks a shutdown race during native source registration.
///
/// This cause selects rollback deregistration. See
/// `docs/implementation.md`, "Registration transaction and rollback".
#[ohno::error]
#[display("the Arty Mio driver closed while it registered the source")]
pub(crate) struct DriverClosedDuringRegistration;

/// Marks a duplicate driver installation for one worker thread.
///
/// See `docs/implementation.md`, "Secondary startup and shutdown
/// choreography".
#[ohno::error]
#[display("the current thread already has an Arty Mio driver")]
pub(crate) struct DuplicateWorkerDriver;

/// Marks driver construction on a thread other than its configured worker.
///
/// `MioDriver::new` wraps this cause in `DriverError`.
#[ohno::error]
#[display("the caller must create the Arty Mio driver on the worker specified in its options")]
pub(crate) struct WrongDriverThread;

/// Marks loss of the secondary startup receiver before result delivery.
///
/// See `docs/implementation.md`, "Secondary startup and shutdown
/// choreography".
#[ohno::error]
#[display("the Arty worker stopped secondary driver creation")]
pub(crate) struct SecondaryCreationStopped;

/// Marks helper termination before secondary startup result delivery.
///
/// This is the fallback when no earlier cause is available. See
/// `docs/implementation.md`, "Secondary startup and shutdown choreography".
#[ohno::error]
#[display("the secondary Arty Mio poll thread stopped during creation")]
pub(crate) struct SecondaryThreadStoppedDuringCreation;

/// Marks secondary shutdown without an attached worker state.
///
/// `WorkerFailure` retains this cause when shutdown observes the missing state.
#[ohno::error]
#[display("the secondary Arty Mio driver is closed")]
pub(crate) struct SecondaryDriverClosed;

/// Wraps native `mio::Poll::new` failure during driver creation.
///
/// Primary and secondary startup promote this cause into `DriverError` and
/// `SecondaryCreationError`, respectively.
#[ohno::error]
#[from(io::Error)]
#[display("the Arty Mio driver could not create its native poll")]
pub(crate) struct PollCreationFailed;

/// Wraps native `mio::Waker::new` failure during driver creation.
///
/// Primary and secondary startup promote this cause into `DriverError` and
/// `SecondaryCreationError`, respectively.
#[ohno::error]
#[from(io::Error)]
#[display("the Arty Mio driver could not create its native waker")]
pub(crate) struct WakerCreationFailed;

/// Wraps native registry cloning failure during driver creation.
///
/// Primary and secondary startup promote this cause into `DriverError` and
/// `SecondaryCreationError`, respectively.
#[ohno::error]
#[from(io::Error)]
#[display("the Arty Mio driver could not clone its native registry")]
pub(crate) struct RegistryCloneFailed;

/// Wraps failure to spawn the `arty-mio-secondary` helper thread.
///
/// Secondary startup stores this cause in `SecondaryCreationError`.
#[ohno::error]
#[from(io::Error)]
#[display("the Arty Mio driver could not spawn its secondary helper thread")]
pub(crate) struct SecondaryThreadSpawnFailed;

/// Wraps a native Mio registration rejection before conversion to `RegisterError`.
#[ohno::error]
#[from(io::Error)]
pub(crate) struct SourceRegistrationFailed;

/// Wraps a non-interrupted native `Poll::poll` failure.
///
/// Worker processing retains it in `WorkerFailure` and later promotes it into
/// `DriverError`.
#[ohno::error]
#[from(io::Error)]
#[display("the Arty Mio driver could not poll for native events")]
pub(crate) struct NativePollFailed;

/// Wraps native source deregistration failure during rollback or drop.
///
/// The worker retains this cause in `WorkerFailure`.
/// See `docs/implementation.md`, "First-cause failure retention and telemetry
/// deduplication".
#[ohno::error]
#[from(io::Error)]
#[display("the Arty Mio driver could not deregister a native source")]
pub(crate) struct SourceDeregistrationFailed;

/// Clones and aggregates a failure produced by secondary driver startup.
///
/// The helper stores this value in shared state and sends it through the
/// startup channel. See `docs/implementation.md`, "Secondary startup and
/// shutdown choreography".
#[ohno::error]
#[from(PollCreationFailed)]
#[from(WakerCreationFailed)]
#[from(RegistryCloneFailed)]
#[from(SecondaryThreadSpawnFailed)]
#[from(SecondaryCreationStopped)]
#[from(SecondaryThreadStoppedDuringCreation)]
#[derive(Clone)]
pub(crate) struct SecondaryCreationError;

/// Clones and aggregates the worker's first retained post-creation failure.
///
/// `WorkerState` preserves the first writer so cycle and shutdown processing
/// observe the same original cause. See `docs/implementation.md`, "First-cause
/// failure retention and telemetry deduplication".
#[ohno::error]
#[from(NativePollFailed)]
#[from(SourceDeregistrationFailed)]
#[from(SecondaryDriverClosed)]
#[derive(Clone)]
pub(crate) struct WorkerFailure;
