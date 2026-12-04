// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Blocking worker admission and pool execution.
//!
//! `worker` accepts and runs blocking callbacks. `local_worker` stores
//! thread-local worker state. A pool that the application registered lives in
//! `runtime::threads::SharedPool`.

mod local_worker;
mod queue;
mod worker;

pub(crate) use local_worker::LocalWorker;
pub(crate) use worker::{Pool, Worker};

pub(crate) type PoolIdentity = performables::arc::Arc<()>;
