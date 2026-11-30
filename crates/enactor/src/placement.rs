// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Worker placement for spawned actors and their tasks.

use arty::core::Thread;

/// Identifies the Arty worker thread that runs an actor.
///
/// Get a token from [`ActorWithPlacement::placement`](crate::ActorWithPlacement::placement),
/// or convert an Arty [`Thread`] with `From`. Pass it to
/// [`Placement::SameThreadAs`] to put related actors on the same worker.
/// [`ActorRuntime::spawn_anywhere`](crate::ActorRuntime::spawn_anywhere) has
/// an example.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlacementToken(Thread);

impl PlacementToken {
    /// Returns the Arty worker thread of this token.
    #[must_use]
    pub const fn thread(&self) -> &Thread {
        &self.0
    }
}

impl From<Thread> for PlacementToken {
    fn from(thread: Thread) -> Self {
        Self(thread)
    }
}

impl From<&Thread> for PlacementToken {
    fn from(thread: &Thread) -> Self {
        Self(thread.clone())
    }
}

/// Selects the worker thread for a spawned actor.
///
/// Pass it to [`ActorSpawner::placement`](crate::ActorSpawner::placement).
/// Actors on the same worker trade messages without a cross-thread wake-up.
/// Actors on different workers run at the same time.
///
/// # Examples
///
/// ```
/// use enactor::{ActorWithPlacement, Placement};
///
/// // Put a cache next to the actor that reads it most.
/// fn next_to(reader: &ActorWithPlacement<String>) -> Placement {
///     Placement::SameThreadAs(reader.placement().clone())
/// }
/// ```
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Placement {
    /// A worker selected by the actor runtime. Successive spawns rotate through
    /// the workers of the Arty runtime.
    Any,
    /// The worker of the given token. The worker must belong to the same Arty
    /// runtime. Otherwise Arty rejects the task, and messages to the actor fail.
    SameThreadAs(PlacementToken),
}
