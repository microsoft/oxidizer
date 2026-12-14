// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

/// The cause of a runtime shutdown reported by [`JoinError`](crate::task::JoinError).
#[derive(Clone, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub enum ShutdownCause {
    /// Shutdown was requested normally.
    Requested,
    /// A contained async task panic initiated shutdown.
    Panic,
}
