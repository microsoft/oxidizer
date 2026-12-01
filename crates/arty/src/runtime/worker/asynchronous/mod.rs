// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Asynchronous worker execution and thread lifetime.
//!
//! `worker` runs tasks, timers, I/O drivers, commands, and shutdown on the
//! thread that attached it. `local_worker` stores thread-local worker state.
//! `command` and `signal` define communication with the worker.

mod command;
mod local_worker;
mod signal;
mod worker;

pub(crate) use command::{CommandReceiver, CommandSender, QueuedFactory, QueuedIoAccess, SpawnCommand, SystemCommand, command_channel};
pub(crate) use local_worker::{LocalWorker, execute_spawn_hook_snapshot};
pub(crate) use signal::Signal;
pub(crate) use worker::{RunOutcome, Worker, WorkerSignal};
