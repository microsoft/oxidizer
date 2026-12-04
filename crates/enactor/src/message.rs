// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Actor message marker trait.

/// Marks a value that an actor mailbox can carry.
///
/// Every `Send + 'static` type implements `Message`, so you never implement it
/// yourself. The bound exists because the mailbox can move a message to the
/// worker thread of the actor.
pub trait Message: Send + 'static {}

impl<T: Send + 'static> Message for T {}
