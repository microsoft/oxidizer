// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

/// Terminal outcome shared by asynchronous and blocking tasks.
///
/// Pass this value to [`crate::asynchronous::Task::complete`] or
/// [`crate::blocking::Task::complete`].
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub enum TaskOutcome {
    /// The task returned normally.
    Completed,
    /// The runtime canceled the task.
    Cancelled,
    /// The task panicked.
    Panicked,
}
