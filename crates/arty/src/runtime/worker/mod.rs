// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Async and blocking worker execution.
//!
//! A thread becomes an asynchronous worker when it attaches to a runtime.
//! Each asynchronous worker owns its executor, I/O drivers, and blocking
//! worker binding. Each blocking worker owns or shares its thread pool.
//! `WorkerMarker` identifies both worker types without destructible thread-local state.

pub(crate) mod asynchronous;
pub(crate) mod blocking;

mod worker_marker;

pub(crate) use worker_marker::WorkerMarker;
