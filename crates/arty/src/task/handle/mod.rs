// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Receiving task results through `JoinHandle`.

mod channel;
mod error;
mod join_handle;

pub(crate) use channel::{JoinHandlePool, Sender, worker_detached};
pub use error::JoinError;
pub use join_handle::JoinHandle;
