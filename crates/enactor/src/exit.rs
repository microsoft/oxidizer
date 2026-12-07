// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! How an actor ended.

use std::fmt;

/// How an actor ended.
///
/// Get it from [`SpawnedActor::exit`](crate::SpawnedActor::exit),
/// or receive it in a supervisor through
/// [`ActorSystem::monitor`](crate::ActorSystem::monitor). New variants can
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
