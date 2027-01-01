// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Actor message marker trait.

/// Marks a value that an actor mailbox can carry.
///
/// Every `Send + 'static` type implements `Message`, so you never implement it
/// yourself. The bound exists because the mailbox can move a message to the
/// worker thread of the actor.
///
/// # Examples
///
/// Use `Message` as a bound in code that works with any actor.
///
/// ```
/// use enactor::{ActorRef, Message, TellError};
///
/// // Sends the same message to every actor in a group.
/// async fn broadcast<M: Message + Clone>(
///     group: &[ActorRef<M>],
///     message: M,
/// ) -> Result<(), TellError> {
///     for actor in group {
///         actor.tell(message.clone()).await?;
///     }
///     Ok(())
/// }
/// ```
pub trait Message: Send + 'static {}

impl<T: Send + 'static> Message for T {}
