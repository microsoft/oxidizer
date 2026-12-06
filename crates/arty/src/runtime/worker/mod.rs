// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Async worker execution and thread lifetime.
//!
//! A thread becomes a worker when it attaches to a runtime. Each worker owns its
//! executor and I/O drivers. `local_worker` stores thread-local worker state,
//! `command` and `signal` define communication with the worker, and
//! `WorkerMarker` identifies worker threads without destructible thread-local
//! state.

mod async_worker;
mod command;
mod local_worker;
mod signal;
mod worker_marker;

pub(crate) use async_worker::{RunOutcome, Worker, WorkerSignal};
pub(crate) use command::{CommandReceiver, CommandSender, QueuedFactory, QueuedIoAccess, SpawnCommand, SystemCommand, command_channel};
pub(crate) use local_worker::LocalWorker;
pub(crate) use signal::Signal;
pub(crate) use worker_marker::WorkerMarker;
