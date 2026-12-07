// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! How an actor started and ended.

use std::fmt;

/// How an actor ended.
///
/// Get it from [`SpawnedActor::exit`](crate::SpawnedActor::exit),
/// or receive it in a supervisor through
/// [`ActorSystem::monitor`](crate::ActorSystem::monitor) or
/// [`ActorEvent::Ended`]. New variants can
/// be added later, so a `match` needs a wildcard arm.
///
/// # Examples
///
/// ```
/// use enactor::ActorExit;
///
/// // Restart only actors that failed.
/// fn should_restart(exit: ActorExit) -> bool {
///     matches!(exit, ActorExit::Panicked | ActorExit::Aborted)
/// }
/// ```
#[non_exhaustive]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ActorExit {
    /// The actor stopped after [`ActorRef::stop`](crate::ActorRef::stop) or
    /// [`Context::stop`](crate::Context::stop).
    ///
    /// A receive-loop body that returns while no drain is in progress also
    /// ends with this exit.
    Stopped,
    /// A drain finished. The actor handled every message in its mailbox, then
    /// stopped.
    Drained,
    /// The actor panicked: in a message handler, in
    /// [`Actor::on_start`](crate::Actor::on_start), in the closure of
    /// [`ActorSystem::spawn_from`](crate::ActorSystem::spawn_from), or in its
    /// receive-loop body.
    ///
    /// The Arty `TaskPanic` policy decides whether the Arty runtime also shuts down.
    Panicked,
    /// The Arty runtime canceled the actor task at shutdown, or rejected the task.
    ///
    /// For example, Arty rejects a task that is placed on a worker of another
    /// Arty runtime.
    Aborted,
}

impl fmt::Display for ActorExit {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Stopped => "actor stopped",
            Self::Drained => "actor drained its mailbox and stopped",
            Self::Panicked => "actor panicked",
            Self::Aborted => "runtime aborted the actor task",
        })
    }
}

/// An event in the life of an actor, sent to its supervisor.
///
/// [`ActorBuilder::supervisor`](crate::ActorBuilder::supervisor) sets the
/// supervisor that gets these events. For one actor, `Started` always arrives
/// before `Ended`. An actor that ends before it starts, for example after a
/// panic in [`Actor::on_start`](crate::Actor::on_start), sends only `Ended`.
/// New variants can be added later, so a `match` needs a wildcard arm.
///
/// # Examples
///
/// ```
/// use enactor::{ActorEvent, ActorExit};
///
/// // Restart only actors that failed.
/// fn should_restart(event: ActorEvent) -> bool {
///     matches!(
///         event,
///         ActorEvent::Ended(ActorExit::Panicked | ActorExit::Aborted)
///     )
/// }
/// ```
#[non_exhaustive]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ActorEvent {
    /// The actor started and gets its first message next.
    ///
    /// An [`Actor`](crate::Actor) sends this event after
    /// [`Actor::on_start`](crate::Actor::on_start) returns. A receive loop
    /// sends it before its body runs.
    Started,
    /// The actor ended. The value is the exit that
    /// [`SpawnedActor::exit`](crate::SpawnedActor::exit) reports.
    Ended(ActorExit),
}

/// How an actor loop returned.
///
/// The loop itself can only stop or drain. A panic or an abort happens outside
/// the loop, so this type cannot express one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum LoopExit {
    Stopped,
    Drained,
}

impl From<LoopExit> for ActorExit {
    fn from(exit: LoopExit) -> Self {
        match exit {
            LoopExit::Stopped => Self::Stopped,
            LoopExit::Drained => Self::Drained,
        }
    }
}
