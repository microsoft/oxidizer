// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Commands and queued work sent to an asynchronous worker.

use performables::sync::channel;
use thread_aware::Thread;

use crate::runtime::hook::HookRegistration;
use crate::task::preparation::RemoteFutureFactory;

/// System work processed before task submissions in each worker cycle.
#[derive(derive_more::Debug)]
pub(crate) enum SystemCommand {
    /// Executes synchronous I/O context access on this worker.
    #[debug("AccessIo")]
    AccessIo { access: Box<dyn FnOnce() + Send> },

    /// Registers or executes one runtime hook on this worker.
    #[debug("RegisterHook")]
    RegisterHook { hook: HookRegistration, source: Option<Thread> },

    /// Starts shutdown on this worker.
    ///
    /// The worker stops accepting new tasks and discards all queued submissions,
    /// including submissions queued before this command. Duplicate commands have
    /// no effect.
    Shutdown,
}

#[derive(Clone, Debug)]
pub(crate) struct CommandSender {
    system: channel::Sender<SystemCommand>,
    spawn: channel::Sender<RemoteFutureFactory>,
}

impl CommandSender {
    pub(crate) fn system_sender(&self) -> &channel::Sender<SystemCommand> {
        &self.system
    }

    pub(crate) fn spawn_sender(&self) -> &channel::Sender<RemoteFutureFactory> {
        &self.spawn
    }
}

#[derive(Debug)]
pub(crate) struct CommandReceiver {
    system: channel::Receiver<SystemCommand>,
    spawn: channel::Receiver<RemoteFutureFactory>,
}

impl CommandReceiver {
    pub(crate) fn system_receiver(&self) -> &channel::Receiver<SystemCommand> {
        &self.system
    }

    /// Receives factories after system commands. Once the worker observes shutdown, it drops queued factories without calling them.
    pub(crate) fn spawn_receiver(&self) -> &channel::Receiver<RemoteFutureFactory> {
        &self.spawn
    }
}

pub(crate) fn command_channel() -> (CommandSender, CommandReceiver) {
    let (system_tx, system_rx) = channel::unbounded();
    let (spawn_tx, spawn_rx) = channel::unbounded();
    (
        CommandSender {
            system: system_tx,
            spawn: spawn_tx,
        },
        CommandReceiver {
            system: system_rx,
            spawn: spawn_rx,
        },
    )
}

#[cfg(test)]
#[cfg_attr(coverage_nightly, coverage(off))] // Test scaffolding is not runtime behavior.
// Public APIs cannot format the private worker commands.
mod tests {
    use super::*;

    #[test]
    fn private_commands_keep_distinct_debug_labels() {
        assert_eq!(format!("{:?}", SystemCommand::Shutdown), "Shutdown");
        assert_eq!(format!("{:?}", SystemCommand::AccessIo { access: Box::new(|| {}) }), "AccessIo");
    }
}
