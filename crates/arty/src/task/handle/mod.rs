// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Receiving task results through `JoinHandle`.

mod channel;
mod error;
mod join_handle;

pub(crate) use channel::{Sender, join_channel, relocating_join_channel, worker_detached};
pub use error::JoinError;
pub use join_handle::JoinHandle;
