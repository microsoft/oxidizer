// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use std::io;

/// Reports that a context has no driver worker for registration.
#[ohno::error]
#[display("the Arty Mio context is not attached to a worker driver")]
pub(crate) struct ContextNotAttached;

/// Reports that all available registration tokens are in use.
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
#[display("the caller must create an Arty Mio driver on the worker named by DriverOptions")]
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

/// Reports that the secondary helper exceeded its shutdown deadline.
#[ohno::error]
#[display("the secondary Arty Mio poll thread did not stop within one second")]
pub(crate) struct SecondaryShutdownTimeout;

/// Reports that Mio rejected a native source registration.
#[ohno::error]
#[from(io::Error)]
pub(crate) struct SourceRegistrationFailed;

/// Reports that one registration stopped accepting source operations.
#[ohno::error]
pub(crate) struct ClosedRegistration;

/// Contains a failure from one secondary helper startup.
#[ohno::error]
#[from(io::Error)]
#[from(SecondaryCreationStopped)]
#[from(SecondaryThreadStoppedDuringCreation)]
#[derive(Clone)]
pub(crate) struct SecondaryCreationError;

/// Contains the first retained failure from one worker driver.
#[ohno::error]
#[from(io::Error)]
#[from(SecondaryDriverClosed)]
#[derive(Clone)]
pub(crate) struct WorkerFailure;

/// Contains a failure from stopping one secondary helper.
#[ohno::error]
#[from(io::Error)]
#[from(SecondaryShutdownTimeout)]
#[from(WorkerFailure)]
pub(crate) struct DriverShutdownError;

/// The Mio driver closed before it reported more readiness.
///
/// Source access and readiness methods return this opaque error after driver
/// shutdown closes a registration.
#[ohno::error]
#[display("the Arty Mio registration is closed")]
#[from(ClosedRegistration)]
pub struct RegistrationClosed;

/// A failure to register an owned Mio source.
///
/// The error preserves the original registration cause. Callers can handle the
/// error through [`std::error::Error`] or report it through its display text.
#[ohno::error]
#[from(ContextNotAttached)]
#[from(TokenSpaceExhausted)]
#[from(DriverClosed)]
#[from(DriverClosedDuringRegistration)]
#[from(SourceRegistrationFailed)]
pub struct RegisterError;

// These errors expose only an immutable Ohno error chain. An unwinding caller
// cannot observe a partially updated state in that chain.
impl std::panic::UnwindSafe for RegistrationClosed {}
impl std::panic::RefUnwindSafe for RegistrationClosed {}

// These errors expose only an immutable Ohno error chain. An unwinding caller
// cannot observe a partially updated state in that chain.
impl std::panic::UnwindSafe for RegisterError {}
impl std::panic::RefUnwindSafe for RegisterError {}
