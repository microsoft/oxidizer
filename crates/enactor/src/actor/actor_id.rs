// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Identity of a spawned actor.

use std::fmt;
use std::num::NonZeroU64;
use std::sync::atomic::{AtomicU64, Ordering};

// This is the one deliberate static in the crate. Ids must be unique across
// every `ActorSystem`, and code often builds one system per task, so a
// counter per system would repeat ids. `tokio::task::Id` uses the same design.
static NEXT_ACTOR_ID: AtomicU64 = AtomicU64::new(1);

/// Identifies one spawned actor.
///
/// Each spawn gets an id that no other actor in the process has. Every clone
/// of an [`ActorRef`](crate::ActorRef) has the id of its actor. Use the id as
/// a map key or in logs.
///
/// You can compare, hash, sort, and print an id, but you cannot create one.
/// The sort order has no meaning beyond a stable order. [`Display`](fmt::Display)
/// prints an id as `actor-<n>`.
///
/// # Examples
///
/// ```
/// use std::collections::HashMap;
///
/// use enactor::{ActorId, ActorRef};
///
/// // Track the load of each worker by its id.
/// fn record(load: &mut HashMap<ActorId, u32>, worker: &ActorRef<String>) {
///     *load.entry(worker.id()).or_default() += 1;
/// }
/// ```
#[derive(Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Debug)]
pub struct ActorId(NonZeroU64);

impl ActorId {
    /// Allocates an id that no other actor in the process has.
    pub(crate) fn next() -> Self {
        // `Relaxed` is enough, because the counter only has to give each spawn
        // its own value. It does not order or publish any actor state: the
        // spawn passes the channels of the actor to `ActorRef::new` on its own.
        // Do not use the counter to tell another thread that an actor is ready.
        // #[gamma::skip(literal.int_increment, tag = "equivalent", reason = "Any step above zero keeps ids unique and increasing.")]
        let id = NEXT_ACTOR_ID.fetch_add(1, Ordering::Relaxed);
        Self(NonZeroU64::new(id).expect("ids start at 1, and the counter reaches 0 again only after 2^64 spawns"))
    }
}

impl fmt::Display for ActorId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "actor-{}", self.0)
    }
}

#[cfg(test)]
mod tests {
    use std::num::NonZeroU64;

    use super::ActorId;

    #[test]
    fn display_prints_the_actor_prefix_and_number() {
        let id = ActorId(NonZeroU64::new(42).unwrap());

        assert_eq!(id.to_string(), "actor-42");
    }
}
