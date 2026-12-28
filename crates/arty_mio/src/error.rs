// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Defines public registration errors and private driver failure causes.

use std::any::type_name;
use std::error::Error as _;
use std::{fmt, io};

use ohno::ErrorExt as _;
use recoverable::{Recovery, RecoveryInfo};

/// Reports a failure to register a Mio source.
///
/// The error can contain an unavailable or closed driver, exhausted
/// registration space, or a native Mio registration failure. The retained
/// cause is available through [`std::error::Error::source`].
///
/// Registration failures are classified as non-recoverable. The
/// [`Recovery`](https://docs.rs/recoverable/latest/recoverable/trait.Recovery.html)
/// implementation returns
/// [`RecoveryInfo::never()`](https://docs.rs/recoverable/latest/recoverable/struct.RecoveryInfo.html#method.never).
#[ohno::error]
#[no_debug]
#[from(ContextNotAttached)]
#[from(TokenSpaceExhausted)]
#[from(DriverClosed)]
#[from(DriverClosedDuringRegistration)]
#[from(SourceRegistrationFailed)]
pub struct RegisterError;

impl Recovery for RegisterError {
    fn recovery(&self) -> RecoveryInfo {
        // If an I/O primitive cannot be created or registered, retrying the
        // registration cannot recover regardless of the underlying cause.
        RecoveryInfo::never()
    }
}

impl fmt::Debug for RegisterError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct(type_name::<Self>())
            .field("has_source", &self.source().is_some())
            .field("has_backtrace", &self.has_backtrace())
            .finish()
    }
}

/// Reports that driver shutdown closed a registration.
///
/// New source borrows and readiness waits fail after closure. A borrow
/// acquired earlier remains valid for its Rust lifetime.
///
/// Shutdown is eventually consistent. Readiness polls may still complete with
/// `Ok(())` during or shortly after shutdown.
#[ohno::error]
#[display("the Arty Mio registration is closed")]
pub struct RegistrationClosed;

// Closure retains no source whose state could become visible to an unwind
// boundary.
impl std::panic::UnwindSafe for RegistrationClosed {}
impl std::panic::RefUnwindSafe for RegistrationClosed {}

/// Marks a registration attempt without a worker driver.
#[ohno::error]
#[display("the Arty Mio context is not attached to a worker driver")]
pub(crate) struct ContextNotAttached;

/// Marks exhaustion of the worker's registration token space.
#[ohno::error]
#[display("the Arty Mio token space is exhausted")]
pub(crate) struct TokenSpaceExhausted;

/// Marks a registration attempt after driver admission closed.
#[ohno::error]
#[display("the Arty Mio driver is closed")]
pub(crate) struct DriverClosed;

/// Marks shutdown during native source registration.
#[ohno::error]
#[display("the Arty Mio driver closed while it registered the source")]
pub(crate) struct DriverClosedDuringRegistration;

/// Marks a second driver installation on one [`MioContext`](crate::MioContext).
#[ohno::error]
#[display("this Arty Mio context already has a worker driver")]
pub(crate) struct DuplicateWorkerDriver;

/// Marks driver construction on a thread other than its worker.
#[ohno::error]
#[display("the caller must create the Arty Mio driver on the worker specified in its options")]
pub(crate) struct WrongDriverThread;

/// Marks loss of the secondary startup receiver.
#[ohno::error]
#[display("the Arty worker stopped secondary driver creation")]
pub(crate) struct SecondaryCreationStopped;

/// Marks helper termination before secondary startup completes.
#[ohno::error]
#[display("the secondary Arty Mio poll thread stopped during creation")]
pub(crate) struct SecondaryThreadStoppedDuringCreation;

/// Marks secondary shutdown without an attached worker.
#[ohno::error]
#[display("the secondary Arty Mio driver is closed")]
pub(crate) struct SecondaryDriverClosed;

/// Wraps native poll creation failure.
#[ohno::error]
#[from(io::Error)]
#[display("the Arty Mio driver could not create its native poll")]
pub(crate) struct PollCreationFailed;

/// Wraps native waker creation failure.
#[ohno::error]
#[from(io::Error)]
#[display("the Arty Mio driver could not create its native waker")]
pub(crate) struct WakerCreationFailed;

/// Wraps native registry clone failure.
#[ohno::error]
#[from(io::Error)]
#[display("the Arty Mio driver could not clone its native registry")]
pub(crate) struct RegistryCloneFailed;

/// Wraps failure to spawn the secondary helper thread.
#[ohno::error]
#[from(io::Error)]
#[display("the Arty Mio driver could not spawn its secondary helper thread")]
pub(crate) struct SecondaryThreadSpawnFailed;

/// Wraps a native Mio registration rejection.
#[ohno::error]
#[from(io::Error)]
pub(crate) struct SourceRegistrationFailed;

/// Wraps a native polling failure other than an interruption.
#[ohno::error]
#[from(io::Error)]
#[display("the Arty Mio driver could not poll for native events")]
pub(crate) struct NativePollFailed;

/// Wraps native source deregistration failure.
#[ohno::error]
#[from(io::Error)]
#[display("the Arty Mio driver could not deregister a native source")]
pub(crate) struct SourceDeregistrationFailed;

/// Retains a failure from secondary driver startup.
#[ohno::error]
#[from(PollCreationFailed)]
#[from(WakerCreationFailed)]
#[from(RegistryCloneFailed)]
#[from(SecondaryThreadSpawnFailed)]
#[from(SecondaryCreationStopped)]
#[from(SecondaryThreadStoppedDuringCreation)]
#[derive(Clone)]
pub(crate) struct SecondaryCreationError;

/// Retains the worker's first failure after driver creation.
#[ohno::error]
#[from(NativePollFailed)]
#[from(SourceDeregistrationFailed)]
#[from(SecondaryDriverClosed)]
#[derive(Clone)]
pub(crate) struct WorkerFailure;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn register_error_is_never_recoverable() {
        let error = RegisterError::from(ContextNotAttached::new());

        assert_eq!(error.recovery(), RecoveryInfo::never());
    }
}
