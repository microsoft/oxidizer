// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use std::any::type_name;
use std::error::Error as _;
use std::{fmt, io};

use ohno::ErrorExt as _;

/// A failure to register an owned Mio source.
///
/// The error preserves the original registration cause. Callers can handle the
/// error through [`std::error::Error`] or report it through its display text.
/// Unwind safety depends on the retained cause, so this type does not promise
/// [`UnwindSafe`](std::panic::UnwindSafe) or
/// [`RefUnwindSafe`](std::panic::RefUnwindSafe).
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

/// The Mio driver closed before it reported more readiness.
///
/// Fresh source access returns this error after driver shutdown closes a
/// registration. Readiness polling first consumes a previously recorded hint
/// and returns this error when no hint remains for that direction.
#[ohno::error]
#[display("the Arty Mio registration is closed")]
pub struct RegistrationClosed;

// Registration closure has no retained source that can expose mutated state
// after unwinding.
impl std::panic::UnwindSafe for RegistrationClosed {}
impl std::panic::RefUnwindSafe for RegistrationClosed {}

/// Reports that a context has no driver worker for registration.
#[ohno::error]
#[display("the Arty Mio context is not attached to a worker driver")]
pub(crate) struct ContextNotAttached;

/// Reports that the worker has no unused registration token values left.
///
/// Deregistration does not make an issued token value available again.
#[ohno::error]
#[display("the Arty Mio token space is exhausted")]
pub(crate) struct TokenSpaceExhausted;

/// Reports that shutdown closed the worker before a registry operation.
#[ohno::error]
#[display("the Arty Mio driver is closed")]
pub(crate) struct DriverClosed;

/// Reports that shutdown won while native source registration was in progress.
#[ohno::error]
#[display("the Arty Mio driver closed while it registered the source")]
pub(crate) struct DriverClosedDuringRegistration;

/// Reports an attempt to install a second driver on the same worker.
#[ohno::error]
#[display("the current thread already has an Arty Mio driver")]
pub(crate) struct DuplicateWorkerDriver;

/// Reports that driver construction ran on a worker other than the selected one.
#[ohno::error]
#[display("the caller must create the Arty Mio driver on the worker specified in its options")]
pub(crate) struct WrongDriverThread;

/// Reports that secondary setup lost its receiver.
#[ohno::error]
#[display("the Arty worker stopped secondary driver creation")]
pub(crate) struct SecondaryCreationStopped;

/// Reports that the helper ended before it sent its startup result.
#[ohno::error]
#[display("the secondary Arty Mio poll thread stopped during creation")]
pub(crate) struct SecondaryThreadStoppedDuringCreation;

/// Reports that a secondary helper has no worker during shutdown.
#[ohno::error]
#[display("the secondary Arty Mio driver is closed")]
pub(crate) struct SecondaryDriverClosed;

/// Reports that native Mio poll creation failed.
#[ohno::error]
#[from(io::Error)]
#[display("the Arty Mio driver could not create its native poll")]
pub(crate) struct PollCreationFailed;

/// Reports that native Mio waker creation failed.
#[ohno::error]
#[from(io::Error)]
#[display("the Arty Mio driver could not create its native waker")]
pub(crate) struct WakerCreationFailed;

/// Reports that cloning the native Mio registry failed.
#[ohno::error]
#[from(io::Error)]
#[display("the Arty Mio driver could not clone its native registry")]
pub(crate) struct RegistryCloneFailed;

/// Reports that spawning the secondary helper thread failed.
#[ohno::error]
#[from(io::Error)]
#[display("the Arty Mio driver could not spawn its secondary helper thread")]
pub(crate) struct SecondaryThreadSpawnFailed;

/// Reports that Mio rejected a native source registration.
#[ohno::error]
#[from(io::Error)]
pub(crate) struct SourceRegistrationFailed;

/// Reports that a native Mio poll operation failed.
#[ohno::error]
#[from(io::Error)]
#[display("the Arty Mio driver could not poll for native events")]
pub(crate) struct NativePollFailed;

/// Reports that Mio rejected native source deregistration.
#[ohno::error]
#[from(io::Error)]
#[display("the Arty Mio driver could not deregister a native source")]
pub(crate) struct SourceDeregistrationFailed;

/// Contains a failure from one secondary helper startup.
#[ohno::error]
#[from(PollCreationFailed)]
#[from(WakerCreationFailed)]
#[from(RegistryCloneFailed)]
#[from(SecondaryThreadSpawnFailed)]
#[from(SecondaryCreationStopped)]
#[from(SecondaryThreadStoppedDuringCreation)]
#[derive(Clone)]
pub(crate) struct SecondaryCreationError;

/// Contains the first retained failure from one worker driver.
#[ohno::error]
#[from(NativePollFailed)]
#[from(SourceDeregistrationFailed)]
#[from(SecondaryDriverClosed)]
#[derive(Clone)]
pub(crate) struct WorkerFailure;
