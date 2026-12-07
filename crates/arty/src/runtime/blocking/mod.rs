// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Blocking task execution and default `vicinal`-backed blocking pool.

mod policy;
mod pool;
mod task;

pub(crate) use pool::BlockingPool;
pub use task::BlockingTask;
pub(crate) use task::as_blocking_task;
