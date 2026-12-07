// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Async worker execution and thread lifetime.
//!
//! A thread becomes a worker when it attaches to a runtime. Each worker owns its
//! executor and I/O drivers. `local_worker` stores thread-local worker state,
//! and `command` and `signal` define communication with the worker.

mod async_worker;
mod command;
mod local_worker;
mod signal;

pub(crate) use async_worker::{RunOutcome, Worker, WorkerSignal};
pub(crate) use command::{CommandReceiver, CommandSender, QueuedFactory, QueuedIoAccess, SpawnCommand, SystemCommand, command_channel};
pub(crate) use local_worker::LocalWorker;
pub(crate) use signal::Signal;
