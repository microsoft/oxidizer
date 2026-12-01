// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Async and blocking worker execution.
//!
//! A thread becomes an asynchronous worker when it attaches to a runtime.
//! Each asynchronous worker owns its executor, I/O drivers, and blocking
//! worker binding. Each blocking worker owns or shares its thread pool.
//! `ThreadContext` consolidates per-thread worker, executor, and factory state,
//! paired with destructor-free flags for teardown-safe checks.

pub(crate) mod asynchronous;
pub(crate) mod blocking;
mod thread_context;

pub(crate) use thread_context::{AttachedWorker, ThreadContext, WorkerExecutor};
